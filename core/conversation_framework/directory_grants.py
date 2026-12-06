"""Host-issued project directories; renderer paths never create grants."""

from __future__ import annotations

from collections import OrderedDict
from collections.abc import Callable
from contextlib import contextmanager
from dataclasses import dataclass, replace
import json
import os
from pathlib import Path
from threading import Lock, RLock
from time import monotonic
from uuid import uuid4

from core.yichen_llm_workbench.v2.conversations.history import _load_json, _own_writer, _regular, require_id
from core.yichen_llm_workbench.v2.store.store import (
    _PinnedDirectoryAuthority, _atomic_write_bytes, _read_pinned_regular_file,
)
from .contracts import DirectoryGrant, FrameworkActor, FrameworkError
from .storage import STORAGE_FAILURES, canonical


@dataclass(frozen=True, slots=True)
class _Selection:
    actor: FrameworkActor
    path: Path
    device: int
    inode: int
    deadline: float
    project_id: str | None
    bound_ref: str | None = None


class ProjectDirectoryAuthority:
    """A local host adapter owns selection receipts and immutable directory grants.

    Resolve grants only after the conversation owner authorizes the live project.
    This does not grant arbitrary process execution or turn a cwd into a sandbox.
    """

    def __init__(self, root: Path, *, native_select, managed_workspace_parent: Path | None = None):
        self.root = Path(os.path.abspath(root))
        self.root.mkdir(parents=True, exist_ok=True)
        self._writer = _own_writer(self.root / ".directories.lock")
        self._native_select = native_select
        self._managed_workspace_parent = managed_workspace_parent
        self._guard = RLock()
        self._selector = Lock()
        self._selections: OrderedDict[str, _Selection] = OrderedDict()
        self._requests: OrderedDict[tuple[FrameworkActor, str], tuple[str | None, dict]] = OrderedDict()
        try:
            for name in ("grants", "workspaces"):
                (self.root / name).mkdir(exist_ok=True)
                _regular(self.root / name, directory=True)
        except BaseException:
            self.close()
            raise

    def close(self):
        with self._guard:
            self._writer.close()

    def _open(self):
        self._writer.verify_live_epoch_hold()

    @staticmethod
    def inspect_directory(path: Path) -> tuple[Path, int, int]:
        path = Path(os.path.abspath(path))
        with _PinnedDirectoryAuthority((path,), create=False):
            info = _regular(path, directory=True)
            return path, info.st_dev, info.st_ino

    def select(self, actor: FrameworkActor, request_id: str, *, project_id: str | None = None) -> dict:
        require_id(request_id)
        if project_id is not None:
            require_id(project_id)
        # Local filesystem selection is never inherited from a remote admin role.
        if type(actor) is not FrameworkActor or not actor.core_admin:
            raise FrameworkError("directory_selection_denied")
        key = (actor, request_id)
        with self._guard:
            self._open()
            previous = self._requests.get(key)
            if previous is not None:
                if previous[0] != project_id:
                    raise FrameworkError("directory_selection_invalid")
                if previous[1]["status"] == "pending":
                    raise FrameworkError("directory_selection_pending")
                return dict(previous[1])
        if not self._selector.acquire(blocking=False):
            raise FrameworkError("directory_selection_busy")
        try:
            with self._guard:
                self._open()
                previous = self._requests.get(key)
                if previous is not None:
                    if previous[0] != project_id:
                        raise FrameworkError("directory_selection_invalid")
                    return dict(previous[1])
                self._requests[key] = (project_id, {"status": "pending"})
            path = self._native_select()
            result = {"request_id": request_id, "status": "cancelled",
                      "directory_selection_ref": None, "display_path": None}
            if path is not None:
                path, device, inode = self.inspect_directory(Path(path))
                selection_id = uuid4().hex
                with self._guard:
                    self._selections[selection_id] = _Selection(actor, path, device, inode, monotonic() + 600, project_id)
                result.update(status="selected", directory_selection_ref=selection_id, display_path=str(path))
            with self._guard:
                self._open()
                self._requests[key] = (project_id, result)
                while len(self._requests) > 128:
                    self._requests.popitem(last=False)
                while len(self._selections) > 128:
                    self._selections.popitem(last=False)
            return dict(result)
        except BaseException:
            with self._guard:
                if self._requests.get(key) == (project_id, {"status": "pending"}):
                    self._requests[key] = (project_id, {"request_id": request_id, "status": "cancelled",
                                                       "directory_selection_ref": None, "display_path": None})
            raise
        finally:
            self._selector.release()

    def _save(self, actor, grant_ref, path, device, inode):
        target = self.root / "grants" / (require_id(grant_ref) + ".json")
        value = {"version": 1, "subject_id": actor.subject_id, "workspace_id": actor.workspace_id,
                 "path": str(path), "device": device, "inode": inode}
        with _PinnedDirectoryAuthority((target.parent,), create=False) as pinned:
            try:
                old = _load_json(_read_pinned_regular_file(target, max_bytes=16 * 1024))
            except FileNotFoundError:
                _atomic_write_bytes(target, canonical(value), stage="conversation.directory_grant")
            else:
                if old != value:
                    raise FrameworkError("directory_grant_conflict")
            pinned.verify()
        self._open()
        return DirectoryGrant(grant_ref, str(path))

    def resolve_selection(self, actor: FrameworkActor, selection_id: str, project_id: str | None = None) -> DirectoryGrant:
        require_id(selection_id)
        with self._guard:
            self._open()
            _, (path, device, inode) = self._verified_selection(actor, selection_id, None)
            # Each project receives its own revocable authority, even when the
            # same native selection is deliberately reused for another project.
            return self._save(actor, require_id(project_id) if project_id else uuid4().hex, path, device, inode)

    def _verified_selection(self, actor, selection_id, project_id):
        selected = self._selections.get(require_id(selection_id))
        if (selected is None or selected.actor != actor or selected.project_id != project_id
                or selected.deadline <= monotonic()):
            raise FrameworkError("directory_selection_expired")
        try:
            current = self.inspect_directory(selected.path)
        except STORAGE_FAILURES as error:
            raise FrameworkError("directory_selection_stale") from error
        if current != (selected.path, selected.device, selected.inode):
            raise FrameworkError("directory_selection_changed" if project_id is None else "directory_selection_stale")
        return selected, current

    def resolve_project_selections(
        self, actor: FrameworkActor, project_id: str, selections: tuple[tuple[str, str], ...],
        retained: tuple[DirectoryGrant, ...], before_save: Callable[[], None], *, for_creation: bool = False,
    ) -> tuple[DirectoryGrant, ...]:
        """Bind each project-scoped native pick to one immutable grant reference."""
        if type(actor) is not FrameworkActor or not actor.core_admin:
            raise FrameworkError("directory_selection_denied")
        require_id(project_id)
        with self._guard:
            self._open()
            paths = {Path(item.display_path) for item in retained if item.display_path is not None}
            identities = set()
            for item in retained:
                try:
                    _, device, inode = self.grant_identity(actor, item.grant_ref)
                except FileNotFoundError:
                    continue
                if inode:
                    identities.add((device, inode))
            staged = []
            for selection_id, ref in selections:
                selected, current = self._verified_selection(actor, selection_id, None if for_creation else project_id)
                path, device, inode = current
                if selected.bound_ref not in (None, ref):
                    raise FrameworkError("directory_selection_expired")
                if path in paths or (inode and (device, inode) in identities):
                    raise FrameworkError("project_directory_duplicate_invalid")
                paths.add(path)
                if inode:
                    identities.add((device, inode))
                staged.append((selection_id, ref, selected, current))
            # Bound each project row so a full directory page fits the native frame.
            if len(json.dumps([str(path) for path in paths], ensure_ascii=True)) > 16 * 1024:
                raise FrameworkError("project_directory_capacity_invalid")
            for _, ref, _, _ in staged:
                try:
                    _regular(self.root / "grants" / (require_id(ref) + ".json"))
                except FileNotFoundError:
                    continue
                raise FrameworkError("directory_grant_conflict")
            before_save()
            result = tuple(self._save(actor, ref, *current) for _, ref, _, current in staged)
            for selection_id, ref, selected, _ in staged:
                self._selections[selection_id] = replace(selected, bound_ref=ref)
            return result

    def create_internal(self, actor: FrameworkActor, project_id: str) -> DirectoryGrant:
        with self._guard:
            self._open()
            project_id = require_id(project_id)
            legacy = self.root / "workspaces" / project_id
            path = legacy
            if self._managed_workspace_parent is not None:
                from .storage import digest

                owner = digest(["managed-command-workspace", actor.workspace_id])[:32]
                path = self._managed_workspace_parent / owner / project_id
                try:
                    existing = self.grant_identity(actor, project_id)
                except FileNotFoundError:
                    pass
                else:
                    if existing[0] not in {legacy, path} or self.inspect_directory(existing[0]) != existing:
                        raise FrameworkError("directory_selection_changed")
                    return self._save(actor, project_id, *existing)
                # Create only for an already authorized project/session creation.
                with _PinnedDirectoryAuthority((path.parent,), create=True, borrow_live_epoch=False) as pinned:
                    path.mkdir(exist_ok=True)
                    path, device, inode = self.inspect_directory(path)
                    pinned.verify()
                return self._save(actor, project_id, path, device, inode)
            with _PinnedDirectoryAuthority((path.parent,), create=False) as pinned:
                path.mkdir(exist_ok=True)
                path, device, inode = self.inspect_directory(path)
                pinned.verify()
            return self._save(actor, project_id, path, device, inode)

    def register_directory(self, actor: FrameworkActor, grant_ref: str, path: Path,
                           device: int, inode: int) -> DirectoryGrant:
        """Persist one verified native selection; this method cannot open a picker."""
        if type(actor) is not FrameworkActor or not actor.core_admin:
            raise FrameworkError("directory_selection_denied")
        with self._guard:
            self._open()
            current = self.inspect_directory(path)
            if current != (path, device, inode):
                raise FrameworkError("directory_selection_changed")
            return self._save(actor, grant_ref, *current)

    def grant_identity(self, actor: FrameworkActor, grant_ref: str) -> tuple[Path, int, int]:
        """Return the recorded identity for a live framework-authorized scope."""
        with self._guard:
            self._open()
            value = _load_json(_read_pinned_regular_file(
                self.root / "grants" / (require_id(grant_ref) + ".json"), max_bytes=16 * 1024))
            if (value.get("version") != 1 or value.get("workspace_id") != actor.workspace_id
                    or (not actor.core_admin and value.get("subject_id") != actor.subject_id)):
                raise FrameworkError("directory_grant_denied")
            return Path(value["path"]), value["device"], value["inode"]

    def resolve_grant(self, actor: FrameworkActor, grant_ref: str) -> Path:
        """Host-only resolution after live framework scope/ACL authorization."""
        with self._guard:
            expected = self.grant_identity(actor, grant_ref)
            if self.inspect_directory(expected[0]) != expected:
                raise FrameworkError("directory_selection_changed")
            return expected[0]

    @contextmanager
    def _hold_project_skill_grant(self, actor, grant_ref, expected):
        with self._guard:
            if self.grant_identity(actor, grant_ref) != expected:
                raise FrameworkError("project_plugin_file_denied")
            yield

    def forget(self, grant_ref: str):
        """Forget authority metadata only; never remove the actual directory."""
        with self._guard:
            self._open()
            path = self.root / "grants" / (require_id(grant_ref) + ".json")
            try:
                _regular(path)
            except FileNotFoundError:
                return
            with _PinnedDirectoryAuthority((path.parent,), create=False):
                _regular(path)
                path.unlink()
