from __future__ import annotations

import os
import secrets
import threading
import time
from collections import OrderedDict
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from pathlib import Path, PureWindowsPath
from typing import Any

from ...contracts import ToolExecutionRequest, ToolExecutionResult, ToolExecutionStatus
from ...errors import HubRuntimeError
from ..approval_review import conversation_binding
from ..provider import ToolExecutionContext


IDLE_SECONDS = 600.0
AuthorityReader = Callable[[ToolExecutionContext], Mapping[str, Any]]


def within(path: Path, root: Path) -> bool:
    try:
        return os.path.commonpath([os.path.normcase(str(path)), os.path.normcase(str(root))]) == os.path.normcase(str(root))
    except ValueError:
        return False


def validate_path_spelling(value: str) -> Path:
    if not isinstance(value, str) or not value.strip() or "\x00" in value:
        raise HubRuntimeError("HUB-ENGINEERING-PATH-INVALID", "An explicit absolute directory/path is required.")
    value = value.strip()
    windows = PureWindowsPath(value)
    path = Path(value)
    if value.startswith(("\\\\", "//")) or ".." in windows.parts or ".." in path.parts:
        raise HubRuntimeError("HUB-ENGINEERING-PATH-INVALID", "Network/device namespaces and parent traversal are not directory grants.")
    if not path.is_absolute() or (windows.drive and not windows.is_absolute()):
        raise HubRuntimeError("HUB-ENGINEERING-PATH-INVALID", "Directory access requires an absolute path, not a drive-relative path.")
    reserved = getattr(os.path, "isreserved", None)
    for part in path.parts[1:]:
        is_reserved = bool(reserved(part)) if callable(reserved) else (os.name == "nt" and PureWindowsPath(part).is_reserved())
        if ":" in part or (os.name == "nt" and (part.endswith((".", " ")) or is_reserved)):
            raise HubRuntimeError("HUB-ENGINEERING-PATH-INVALID", "Alternate streams and ambiguous Windows path names are not permitted.")
    return path


@dataclass
class DirectoryUse:
    context: ToolExecutionContext
    requires_write: bool = False
    used: set[str] = field(default_factory=set)
    authority: Mapping[str, Any] | None = None


@dataclass
class _Lease:
    lease_id: str
    binding: tuple[object, ...]
    approver_person_id: str
    root: Path
    write: bool
    last_use: float
    origin_run_id: str


class EngineeringDirectoryAccess:
    """Host-approved, conversation-bound read/write scopes; never media roots."""

    def __init__(self, authority: AuthorityReader | None = None, *, clock: Callable[[], float] = time.monotonic) -> None:
        self._authority = authority
        self._clock = clock
        self._lock = threading.RLock()
        self._leases: dict[str, _Lease] = {}
        self._pending: dict[str, _Lease] = {}
        self._usage: dict[str, set[str]] = {}
        self._completed: OrderedDict[str, None] = OrderedDict()
        self._native_attachment_reader = None
        self._native_document_presenter = None

    def bind_native_attachment_reader(self, reader) -> None:
        if not callable(reader) or self._native_attachment_reader is not None:
            raise ValueError("native attachment reader must be bound once")
        self._native_attachment_reader = reader

    def bind_native_document_presenter(self, present) -> None:
        if not callable(present) or self._native_document_presenter is not None:
            raise ValueError("native document presenter must be bound once")
        self._native_document_presenter = present

    def has_native_document_presenter(self) -> bool:
        return self._native_document_presenter is not None

    def present_native_document(self, context: ToolExecutionContext, capture):
        presenter = self._native_document_presenter
        if presenter is None or context.is_cancelled():
            return {"status": "unavailable"}
        self.require_authority(context, write=False)
        return presenter(context, capture)

    def read_native_attachment_text(self, use: DirectoryUse, path: str, start_line: int, max_lines: int, max_bytes: int):
        reader = self._native_attachment_reader
        if reader is None or use.requires_write or use.context.is_cancelled():
            return None
        return reader(use.context, path, start_line, max_lines, max_bytes)

    def require_authority(self, context: ToolExecutionContext, *, write: bool) -> Mapping[str, Any]:
        try:
            facts = self._authority(context) if self._authority is not None else {}
        except Exception as exc:
            raise HubRuntimeError("HUB-ENGINEERING-ROOT-APPROVAL-UNAVAILABLE", "The native core-administrator approval authority is unavailable; no directory permission was granted.") from exc
        if not isinstance(facts, Mapping):
            raise HubRuntimeError("HUB-ENGINEERING-ROOT-APPROVAL-UNAVAILABLE", "The native approval authority returned no verifiable facts.")
        revision = facts.get("governance_revision")
        if (type(facts.get("schema_version")) is not int or facts["schema_version"] != 1
                or facts.get("local_core_approver") is not True
                or not isinstance(facts.get("actor_person_id"), str)
                or not facts["actor_person_id"].startswith("PID_")
                or not isinstance(revision, int) or isinstance(revision, bool) or revision < 1
                or facts.get("write_allowed" if write else "read_allowed") is not True):
            raise HubRuntimeError("HUB-ENGINEERING-ROOT-CORE-APPROVAL-REQUIRED", "Only a currently verified local core administrator with the requested hard permission may approve directory access. A same-actor answer or model statement is insufficient.")
        return facts

    def prepare(self, context: ToolExecutionContext, root: Path, *, write: bool) -> dict[str, Any]:
        authority = self.require_authority(context, write=write)
        if context.current_execution_id is None:
            raise HubRuntimeError("HUB-ENGINEERING-ROOT-APPROVAL-UNAVAILABLE", "The directory grant has no trusted execution identity.")
        lease = _Lease("directory-lease-" + secrets.token_hex(16), conversation_binding(context),
                       str(authority["actor_person_id"]),
                       root, write, self._clock(), str(context.run_id))
        with self._lock:
            execution_id = str(context.current_execution_id)
            if execution_id in self._completed:
                raise HubRuntimeError("HUB-ENGINEERING-ROOT-APPROVAL-UNAVAILABLE", "This execution has already finished; no late directory grant may be activated.")
            self._pending[execution_id] = lease
            while len(self._pending) > 512:
                self._pending.pop(next(iter(self._pending)))
        return {"status":"granted", "lease_id":lease.lease_id, "root":str(root),
                "read":True, "write":write, "idle_timeout_seconds":int(IDLE_SECONDS),
                "scope":"current caller/conversation/runtime generation", "run_id":str(context.run_id),
                "restart_revokes":True, "renewal":"only a confirmed successful operation that actually uses this scope"}

    def resolve(self, path: Path, use: DirectoryUse, *, write: bool) -> Path:
        now = self._clock()
        binding = conversation_binding(use.context)
        with self._lock:
            matches = [lease for lease in self._leases.values() if lease.binding == binding and within(path, lease.root)]
            active = [lease for lease in matches if now - lease.last_use < IDLE_SECONDS]
        permitted = [lease for lease in active if not write or lease.write]
        if not permitted:
            code = ("HUB-ENGINEERING-ROOT-READ-ONLY" if active and write else
                    "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED" if matches else "HUB-ENGINEERING-ROOT-ACCESS-REQUIRED")
            raise HubRuntimeError(code, "No current directory lease permits this operation. Call engineering_request_root_access with the exact directory, necessary read/read_write rights, plan and risks, complete self-review and obtain a new native core approval. Do not retry the original call automatically.")
        if use.authority is None:
            use.authority = self.require_authority(use.context, write=write)
        elif use.authority.get("write_allowed" if write else "read_allowed") is not True:
            raise HubRuntimeError("HUB-ENGINEERING-ROOT-CORE-APPROVAL-REQUIRED", "The current native authority does not permit this path effect.")
        permitted = [lease for lease in permitted if lease.approver_person_id == use.authority["actor_person_id"]]
        if not permitted:
            raise HubRuntimeError("HUB-ENGINEERING-ROOT-ACCESS-REQUIRED", "The current native person no longer matches this directory approval. Request and review a new native core approval; no operation was started.")
        lease = max(permitted, key=lambda item: len(item.root.parts))
        use.used.add(lease.lease_id)
        return lease.root

    def finish_use(self, use: DirectoryUse, *, successful: bool) -> None:
        if not successful or not use.used:
            return
        execution_id = use.context.current_execution_id
        if execution_id is None or use.context.is_cancelled():
            return
        with self._lock:
            if str(execution_id) not in self._completed:
                self._usage[str(execution_id)] = set(use.used)
                while len(self._usage) > 512:
                    self._usage.pop(next(iter(self._usage)))

    def observe_result(self, request: ToolExecutionRequest, result: ToolExecutionResult) -> None:
        if result.status == ToolExecutionStatus.CONFIRMATION_REQUIRED:
            return
        execution_id = str(request.execution_id)
        now = self._clock()
        with self._lock:
            self._completed[execution_id] = None
            while len(self._completed) > 1024:
                self._completed.popitem(last=False)
            granted = self._pending.pop(execution_id, None)
            used = self._usage.pop(execution_id, set())
            if result.status != ToolExecutionStatus.SUCCEEDED:
                return
            if granted is not None:
                granted.last_use = now
                self._leases[granted.lease_id] = granted
            for lease_id in used:
                lease = self._leases.get(lease_id)
                # Admission proved the lease active; successful completion ends that activity.
                if lease is not None:
                    lease.last_use = now
            # Expired entries retain their reason for a bounded time only.
            if len(self._leases) > 512:
                for lease_id in sorted(self._leases, key=lambda key:self._leases[key].last_use)[:len(self._leases)-512]:
                    self._leases.pop(lease_id, None)
