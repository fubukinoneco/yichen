"""Host-owned workspace files for an exact plugin installation, not a project grant."""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
from uuid import uuid4

from core.yichen_llm_workbench.v2.conversations.history import _signature
from core.yichen_llm_workbench.v2.plugins.catalog import PluginCatalog, PluginEntry
from core.yichen_llm_workbench.v2.plugins.manifest import PluginPackageError, package_path

from .contracts import FrameworkActor, FrameworkError
from .engineering_files import _open_leaf, _stat_kind, pinned_root, safe_parts
from .engineering_tools import EngineeringUnavailable
from .storage import STORAGE_FAILURES, digest


MAX_PLUGIN_DATA_BYTES = 2 * 1024 * 1024
_TEMP_PREFIX = ".yichen-plugin-write-"


def _relative_parts(relative: str) -> tuple[str, ...]:
    try:
        parts = safe_parts(package_path(relative)).parts
    except (ValueError, EngineeringUnavailable) as error:
        raise FrameworkError("plugin_data_path_invalid") from error
    if (len(parts) > 8 or any(part.casefold().startswith(_TEMP_PREFIX) for part in parts)):
        raise FrameworkError("plugin_data_path_invalid")
    return parts


class PluginDataDirectories:
    """Only authenticated native callers can allocate and use one install's files.

    This is not exposed through plugin manifests, page actions or model tools.
    Catalog mutations and storage operations share the native owner's guard.
    """

    def __init__(self, catalog: PluginCatalog, *, guard, resolve_actor):
        self._catalog = catalog
        self._guard = guard
        self._resolve_actor = resolve_actor

    def _workspace(self, actor: FrameworkActor, entry: PluginEntry, *, pending: bool = False) -> tuple[str, str]:
        if type(actor) is not FrameworkActor or not actor.core_admin or self._resolve_actor() != actor:
            raise FrameworkError("plugin_data_access_denied")
        if type(entry) is not PluginEntry:
            raise FrameworkError("plugin_data_access_denied")
        try:
            state = self._catalog.state
        except PluginPackageError as error:
            raise FrameworkError(error.code) from error
        current = state.entries.get(entry.plugin_id)
        eligible = (current is None and state.workspace_id in {None, actor.workspace_id} if pending
                    else current == entry and state.workspace_id == actor.workspace_id)
        if not eligible:
            raise FrameworkError("plugin_data_access_denied")
        # Older and headless records may not have an installation identity.
        # Neither package ID nor activation ID can identify durable ownership.
        if entry.installation_id is None:
            raise FrameworkError("plugin_data_installation_unavailable")
        return ("workspaces", digest([actor.workspace_id, entry.plugin_id, entry.installation_id,
                                     entry.package_digest])[:32])

    @contextmanager
    def _directory(self, parts: tuple[str, ...], *, create_from: int | None = None):
        try:
            with ExitStack() as stack:
                directory = self._catalog.root
                pinned, descriptor = stack.enter_context(pinned_root(directory))
                volume = pinned.identity_for(directory).volume_or_device
                for index, name in enumerate(parts):
                    child = directory / name
                    if create_from is not None and index >= create_from:
                        pinned.verify_live_epoch_hold()
                        try:
                            if descriptor is None:
                                child.mkdir()
                            else:
                                os.mkdir(name, mode=0o700, dir_fd=descriptor)
                        except FileExistsError:
                            pass
                    # Missing paths are distinct from existing unsafe objects.
                    if descriptor is None:
                        child.lstat()
                    else:
                        expected = os.stat(name, dir_fd=descriptor, follow_symlinks=False)
                    child_pin, child_fd = stack.enter_context(pinned_root(child))
                    held = child_pin.identity_for(child)
                    if held.volume_or_device != volume or (descriptor is not None and
                            (held.volume_or_device, held.file_id) != (expected.st_dev, expected.st_ino)):
                        raise FrameworkError("plugin_data_unavailable")
                    directory, pinned, descriptor = child, child_pin, child_fd
                yield directory, pinned, descriptor
        except FileNotFoundError as error:
            raise FrameworkError("plugin_data_not_found") from error
        except (*STORAGE_FAILURES, EngineeringUnavailable) as error:
            raise FrameworkError("plugin_data_unavailable") from error

    def provision(self, actor: FrameworkActor, entry: PluginEntry) -> None:
        """Explicitly allocate an empty workspace if no workspace has been created."""
        with self._guard, self._directory(self._workspace(actor, entry), create_from=0):
            pass

    def provision_pending(self, actor: FrameworkActor, entry: PluginEntry) -> None:
        """Stage storage for an unpublished install; only catalog commit makes it usable."""
        with self._guard, self._directory(self._workspace(actor, entry, pending=True), create_from=0):
            pass

    def read(self, actor: FrameworkActor, entry: PluginEntry, relative: str) -> bytes:
        parts = _relative_parts(relative)
        with self._guard, self._directory(self._workspace(actor, entry) + parts[:-1]) as (
                directory, pinned, descriptor):
            target = directory / parts[-1]
            _regular_target(target, descriptor)
            with _open_leaf(target, pinned, descriptor) as (handle, opened):
                if opened.st_size > MAX_PLUGIN_DATA_BYTES:
                    raise FrameworkError("plugin_data_size_invalid")
                data = handle.read(MAX_PLUGIN_DATA_BYTES + 1)
                if len(data) != opened.st_size or _signature(os.fstat(handle.fileno())) != _signature(opened):
                    raise FrameworkError("plugin_data_unavailable")
                self._workspace(actor, entry)
                return data

    def write(self, actor: FrameworkActor, entry: PluginEntry, relative: str, data: bytes) -> None:
        parts = _relative_parts(relative)
        if type(data) is not bytes or len(data) > MAX_PLUGIN_DATA_BYTES:
            raise FrameworkError("plugin_data_size_invalid")
        with self._guard:
            workspace = self._workspace(actor, entry)
            with self._directory(workspace + parts[:-1], create_from=len(workspace)) as (directory, pinned, descriptor):
                _replace_file(directory / parts[-1], pinned, descriptor, data, lambda: self._workspace(actor, entry))


def _regular_target(path: Path, descriptor) -> tuple[int, int, int, int]:
    info = path.lstat() if descriptor is None else os.stat(path.name, dir_fd=descriptor, follow_symlinks=False)
    if _stat_kind(info) != "file":
        raise FrameworkError("plugin_data_unavailable")
    return _signature(info)


def _replace_file(target: Path, pinned, descriptor, data: bytes, assert_current) -> None:
    temp = target.with_name(_TEMP_PREFIX + uuid4().hex + ".tmp")
    identity = None
    published = False
    try:
        pinned.verify_live_epoch_hold()
        if descriptor is None:
            handle = temp.open("xb")
        else:
            flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
            handle = os.fdopen(os.open(temp.name, flags, 0o600, dir_fd=descriptor), "wb")
        with handle:
            identity = _signature(os.fstat(handle.fileno()))[:2]
            if handle.write(data) != len(data):
                raise OSError("incomplete plugin data write")
            handle.flush()
            os.fsync(handle.fileno())
            proof = _signature(os.fstat(handle.fileno()))
        assert_current()
        pinned.verify_live_epoch_hold()
        if _regular_target(temp, descriptor) != proof:
            raise FrameworkError("plugin_data_unavailable")
        try:
            _regular_target(target, descriptor)
        except FileNotFoundError:
            pass
        if descriptor is None:
            os.replace(temp, target)
            published = True
        else:
            os.replace(temp.name, target.name, src_dir_fd=descriptor, dst_dir_fd=descriptor)
            published = True
            os.fsync(descriptor)
        pinned.verify_live_epoch_hold()
        if _regular_target(target, descriptor) != proof:
            raise FrameworkError("plugin_data_result_unknown")
    except (*STORAGE_FAILURES, EngineeringUnavailable) as error:
        if published:
            raise FrameworkError("plugin_data_result_unknown") from error
        raise
    finally:
        if identity is not None and not published:
            try:
                if _regular_target(temp, descriptor)[:2] == identity:
                    if descriptor is None:
                        temp.unlink(missing_ok=True)
                    else:
                        os.unlink(temp.name, dir_fd=descriptor)
            except (*STORAGE_FAILURES, FrameworkError):
                pass
