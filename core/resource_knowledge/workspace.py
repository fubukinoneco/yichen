"""The existing Beichen worker owns knowledge runs and projects native Xingshi data."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, field
from hashlib import sha256
import json
from pathlib import Path
import re
from threading import Event, Lock, Thread
from time import monotonic, sleep
from typing import TYPE_CHECKING
from urllib.parse import urlsplit

from .readers import read_video, read_webpage
from .settings import KnowledgeSettings
from .store import HostRequest, checked_page, invoke_conversation_store_tool, invoke_store_tool, knowledge_revision
from .tasks import (
    KnowledgeError, LearningPolicy, Material, Source, SourcePreparation, Task, TaskBook, fault_code,
    knowledge_conversation_workspace, knowledge_event_kind, task_event, task_goal,
)

if TYPE_CHECKING:
    from core.beichen_hub.application import BeichenApplication
    from core.beichen_hub.capabilities.provider import ToolExecutionContext


OPERATION_PREFIX = "beichen.knowledge."
OPERATIONS = frozenset(OPERATION_PREFIX + action for action in (
    "workspace_load", "entries", "learning_start", "internalize_start", "settings_load", "settings_save",
    "settings_framework",
))
FRAMEWORK_READS = frozenset({"xingshi.identity.resolve", "beichen.governance.project"})
_SOURCE_KEYS = ("id", "title", "kind", "package_name", "supported", "unsupported_reason", "has_standard_material")
_SOURCE_KINDS = ("local", "external")
_MAX_SELECTION = 100
_MAX_NATIVE_SOURCE_PAGE_BYTES = 8192
_LOCAL_PREPARATION_WAIT_SECONDS = 570.0  # Leave room for a host round trip within the 620s read tool deadline.
_LOCAL_PREPARATION_POLL_SECONDS = 1.0
_PREPARATION_REF = re.compile(r"[a-f0-9]{32}\Z")


def _available(code: str | None = None) -> dict:
    return {"state": "ready"} if code is None else {"state": "unavailable", "reason": code}


def _identifier(value: object, *, maximum: int = 256) -> bool:
    return (isinstance(value, str) and 0 < len(value) <= maximum
            and not any(ord(char) < 33 or char.isspace() for char in value))


def _canonical_url(value: object) -> str:
    if isinstance(value, str) and 0 < len(value) <= 4096:
        try:
            url = urlsplit(value)
            if (url.scheme in ("https", "http") and url.hostname and url.username is None and url.password is None
                    and not any(ord(char) < 32 for char in value)):
                return value
        except ValueError:
            pass
    raise KnowledgeError("knowledge.external_url_unavailable")


class _NativeSourceReader:
    """Pin one native preparation for this selected Run source, then query without side effects."""

    def __init__(self, host: HostRequest, source_id: str) -> None:
        self._host = host
        self._source_id = source_id
        self._lock = Lock()
        self._preparation_ref: str | None = None
        self._start_error: str | None = None

    @staticmethod
    def _check_live(context: ToolExecutionContext) -> None:
        if context.is_cancelled():
            raise KnowledgeError("knowledge.beichen_interrupted")

    @staticmethod
    def _progress(receipt: dict) -> SourcePreparation:
        stage, done, total = receipt.get("stage"), receipt.get("done"), receipt.get("total")
        if stage == "interrupted":
            raise KnowledgeError("knowledge.source_preparation_interrupted")
        if (stage not in ("queued", "staging", "converting", "preparing_text")
                or not {"done", "total"} <= receipt.keys()
                or any(value is not None and (type(value) is not int or not 0 <= value < 2**53)
                       for value in (done, total)) or (done is not None and total is not None and done > total)):
            raise KnowledgeError("knowledge.material_preparation_invalid")
        return SourcePreparation(stage, done, total)

    @staticmethod
    def _failed(receipt: dict) -> KnowledgeError:
        return KnowledgeError(fault_code(KnowledgeError(receipt.get("code")), "knowledge.source_preparation_failed"))

    def _begin(self, identity: dict, offset: int, context: ToolExecutionContext) -> str:
        with self._lock:
            self._check_live(context)
            if self._preparation_ref is not None:
                return self._preparation_ref
            if self._start_error is not None:
                raise KnowledgeError(self._start_error)
            if offset != 0:
                raise KnowledgeError("knowledge.source_offset_invalid")
            try:
                receipt = self._host("resource.knowledge.prepare", identity)
                if receipt.get("id") != self._source_id:
                    raise KnowledgeError("knowledge.material_preparation_invalid")
                status, ref = receipt.get("status"), receipt.get("preparation_ref")
                if status == "failed":
                    raise self._failed(receipt)
                if status not in ("ready", "preparing") or not isinstance(ref, str) or not _PREPARATION_REF.fullmatch(ref):
                    raise KnowledgeError("knowledge.material_preparation_invalid")
                if status == "preparing":
                    self._progress(receipt)
                self._preparation_ref = ref
                return ref
            except Exception as exc:
                self._start_error = fault_code(exc, "knowledge.source_preparation_failed")
                raise KnowledgeError(self._start_error) from exc

    def __call__(self, context: ToolExecutionContext, offset: int) -> tuple[str, int | None] | SourcePreparation:
        if type(offset) is not int or not 0 <= offset < 2**32:
            raise KnowledgeError("knowledge.source_offset_invalid")
        deadline = monotonic() + _LOCAL_PREPARATION_WAIT_SECONDS
        identity = {"kind": "local", "id": self._source_id}
        ref = self._begin(identity, offset, context)
        payload = identity | {"offset": offset, "preparation_ref": ref}
        delay = _LOCAL_PREPARATION_POLL_SECONDS
        while True:
            self._check_live(context)
            receipt = self._host("resource.knowledge.read", payload)
            self._check_live(context)
            if (receipt.get("id") != self._source_id or type(receipt.get("offset")) is not int
                    or receipt["offset"] != offset or receipt.get("preparation_ref") != ref):
                raise KnowledgeError("knowledge.material_paging_invalid")
            status = receipt.get("status")
            if status == "failed":
                raise self._failed(receipt)
            if status == "ready":
                return self._page(receipt, offset)
            if status != "preparing":
                raise KnowledgeError("knowledge.material_paging_invalid")
            progress = self._progress(receipt)
            remaining = deadline - monotonic()
            if remaining <= 0:
                return progress
            sleep(min(delay, remaining))
            delay = min(delay * 2, 2.0)

    @staticmethod
    def _page(receipt: dict, offset: int) -> tuple[str, int | None]:
        text, following = receipt.get("text"), receipt.get("next_offset")
        if (not isinstance(text, str) or len(text.encode("utf-8")) > _MAX_NATIVE_SOURCE_PAGE_BYTES
                or "next_offset" not in receipt or following is not None and (
                    type(following) is not int or not text or following != offset + len(text))):
            raise KnowledgeError("knowledge.material_paging_invalid")
        if not text:
            raise KnowledgeError("knowledge.source_offset_invalid" if offset else "knowledge.material_has_no_readable_content")
        return text, following


@dataclass(slots=True)
class _Workspace:
    book: TaskBook
    settings: KnowledgeSettings
    scratch: Path
    admission: Lock = field(default_factory=Lock)
    interrupted: list[dict] = field(default_factory=list)


@dataclass(frozen=True, slots=True)
class _RunBinding:
    workspace: _Workspace
    task: Task
    host: HostRequest


class KnowledgeWorkspaceOwner:
    """Accept only native owner-scoped requests, never model-supplied workspace authority."""

    def __init__(self, root: Path, *, person_id: str, application: Callable[[], BeichenApplication],
                 conversation_host: Callable[[ToolExecutionContext, str, dict], dict] | None = None) -> None:
        self.root = root
        self.person_id = person_id
        self._application = application
        self._conversation_host = conversation_host
        self._lock = Lock()
        self._stopping = Event()
        self._workspaces: dict[str, _Workspace] = {}
        self._runs: dict[str, _RunBinding] = {}
        self._startup_failure: str | None = None

    def _workspace(self, workspace_id: str) -> _Workspace:
        with self._lock:
            workspace = self._workspaces.get(workspace_id)
            if workspace is None:
                name = sha256(json.dumps([self.person_id, workspace_id], ensure_ascii=False).encode("utf-8")).hexdigest()
                directory = self.root / name
                settings = KnowledgeSettings(directory / "settings.json")
                workspace = _Workspace(
                    TaskBook(person_id=self.person_id, workspace_id=workspace_id, marks_path=directory / "learned.json",
                             load_policy=lambda: LearningPolicy.from_settings(settings.load()),
                             require_complete_source=True),
                    settings, directory / "scratch",
                )
                self._workspaces[workspace_id] = workspace
            return workspace

    def dispatch(self, operation: str, payload: dict, host: HostRequest, *, cancelled: Callable[[], bool]) -> dict:
        if (operation not in OPERATIONS or set(payload) != {"person_id", "workspace_id", "args"}
                or not isinstance(payload["args"], dict)):
            raise KnowledgeError("knowledge.request_invalid")
        if payload["person_id"] != self.person_id or not _identifier(payload["workspace_id"]):
            raise KnowledgeError("knowledge.owner_mismatch")
        if self._stopping.is_set() or cancelled():
            raise KnowledgeError("knowledge.route_unavailable")
        workspace, args = self._workspace(payload["workspace_id"]), payload["args"]
        action = operation.removeprefix(OPERATION_PREFIX)
        if action == "workspace_load":
            if args.keys() - {"include_entries"} or args.get("include_entries", False) is not False:
                raise KnowledgeError("knowledge.workspace_arguments_invalid")
            sources = self._source_tables(host)
            learned = workspace.book.learned()
            for kind, table in sources.items():
                table["rows"] = [{key: row[key] for key in _SOURCE_KEYS if key in row}
                                 | {"learned": (kind, row["id"]) in learned} for row in table["rows"]]
            return {"sources": sources, "route": _available(self._route_failure()) | {"kind": "beichen"},
                    "temporary": self._entry_summary(host, "temporary"), "formal": self._entry_summary(host, "formal"),
                    "tasks": self._recent(workspace)}
        if action == "entries":
            return self._entries(host, args)
        if action == "settings_save" and set(args) == {"settings"}:
            return workspace.settings.save(args["settings"])
        if action == "settings_load" and not args:
            return workspace.settings.load()
        if action == "settings_framework" and not args:
            return {"sections": [{"id": kind, "text": task_goal(kind)} for kind in ("learn", "internalize")]}
        if action == "learning_start" and set(args) == {"sources"}:
            return self._submit(workspace, "learn", host, args["sources"], cancelled)
        if action == "internalize_start" and not args:
            return self._submit(workspace, "internalize", host, None, cancelled)
        raise KnowledgeError("knowledge.request_invalid")

    def _route_failure(self) -> str | None:
        from core.beichen_hub.contracts import HubLifecycleStatus

        if self._startup_failure is not None:
            return self._startup_failure
        try:
            application = self._application()
            if self._stopping.is_set() or application.runtime.lifecycle_status != HubLifecycleStatus.RUNNING:
                return "knowledge.beichen_runtime_unavailable"
            if application.model_role_settings.runnable_binding("primary_chat") is None:
                return "knowledge.beichen_model_unavailable"
        except Exception as exc:
            return fault_code(exc, "knowledge.beichen_runtime_unavailable")
        return None

    @staticmethod
    def _source_tables(host: HostRequest) -> dict:
        try:
            response = host("resource.knowledge.sources", {})
        except Exception as exc:
            code = fault_code(exc, "knowledge.source_catalog_unavailable")
            return {kind: _available(code) | {"rows": []} for kind in _SOURCE_KINDS}
        tables = {}
        for kind in _SOURCE_KINDS:
            try:
                table = response[kind]
                if table["state"] == "unavailable":
                    code = table.get("reason") or "knowledge.source_catalog_unavailable"
                    tables[kind] = _available(fault_code(KnowledgeError(code), "knowledge.source_catalog_unavailable")) | {"rows": []}
                    continue
                rows = table["rows"]
                if table["state"] != "ready" or not isinstance(rows, list):
                    raise ValueError
                seen, projected = set(), []
                for row in rows:
                    if not isinstance(row, dict):
                        raise ValueError
                    standard = row.get("has_standard_material")
                    if (not _identifier(row["id"], maximum=160) or row["id"] in seen
                            or not isinstance(row["title"], str) or not isinstance(row["kind"], str)
                            or type(row["supported"]) is not bool or (standard is not None and type(standard) is not bool)):
                        raise ValueError
                    seen.add(row["id"])
                    if kind == "external" and row["supported"]:
                        if row["kind"] == "webpage":
                            row = {**row, "kind": "web"}
                        if row["kind"] not in ("web", "video"):
                            row = {**row, "supported": False, "unsupported_reason": "knowledge.external_format_unsupported"}
                    projected.append(row)
                tables[kind] = _available() | {"rows": projected}
            except (KeyError, TypeError, ValueError):
                tables[kind] = _available("knowledge.source_catalog_invalid") | {"rows": []}
        return tables

    def _selected_sources(self, workspace: _Workspace, host: HostRequest, requested: object) -> tuple[Source, ...]:
        if not isinstance(requested, list) or not requested:
            raise KnowledgeError("knowledge.no_sources_selected")
        if len(requested) > _MAX_SELECTION:
            raise KnowledgeError("knowledge.source_selection_too_large")
        tables = self._source_tables(host)
        rows = {(kind, row["id"]): row for kind, table in tables.items() for row in table["rows"]}
        resolved: dict[tuple[str, str], Source] = {}
        for selection in requested:
            if (not isinstance(selection, dict) or set(selection) != {"kind", "id"}
                    or selection["kind"] not in _SOURCE_KINDS or not _identifier(selection["id"], maximum=160)):
                raise KnowledgeError("knowledge.source_selection_invalid")
            origin, source_id = selection["kind"], selection["id"]
            if tables[origin]["state"] != "ready":
                raise KnowledgeError(tables[origin]["reason"])
            row = rows.get((origin, source_id))
            if row is None or not row["supported"]:
                raise KnowledgeError("knowledge.source_unavailable_or_unsupported")
            title, kind = row["title"], row["kind"]
            if origin == "local":
                package = row.get("package_name")
                location = f"{package}/{title}" if package and package != title else title
                material = Material(location, row.get("has_standard_material"),
                                    read_page=_NativeSourceReader(host, source_id))
            else:
                url = _canonical_url(row.get("canonical_url"))
                material = Material(url, False, lambda context, material_url=url, media_kind=kind:
                                    self._read_external(workspace, material_url, media_kind, context))
            resolved[(origin, source_id)] = Source(source_id, origin, title, kind, lambda bound=material: bound)
        if len({item.id for item in resolved.values()}) != len(resolved):
            raise KnowledgeError("knowledge.source_identity_ambiguous")
        return tuple(resolved.values())

    def _read_external(self, workspace: _Workspace, url: str, kind: str, context: ToolExecutionContext) -> str:
        if kind == "web":
            workspace.scratch.mkdir(parents=True, exist_ok=True)
            return read_webpage(url, workspace.scratch, context)
        if kind == "video":
            return read_video(url, self._application().multimedia_service, context)
        raise KnowledgeError("knowledge.external_format_unsupported")

    @staticmethod
    def _entry_summary(host: HostRequest, scope: str) -> dict:
        def count(kind: str) -> int:
            return checked_page(host("xingshi.knowledge.list", {"scope": kind, "limit": 1}), 0, 1)["total"]

        try:
            total = count(scope)
            result = _available() | {"total": total}
            if scope == "temporary":
                pending = count("pending")
                if pending > total:
                    raise KnowledgeError("knowledge.store_state_changed")
                result["pending_count"] = pending
            return result
        except Exception as exc:
            return _available(fault_code(exc, "knowledge.store_unavailable"))

    @staticmethod
    def _entries(host: HostRequest, args: dict) -> dict:
        scope, query, offset, limit = args.get("scope"), args.get("query", ""), args.get("offset", 0), args.get("limit", 20)
        if (args.keys() - {"scope", "query", "offset", "limit"} or scope not in ("temporary", "formal")
                or not isinstance(query, str) or len(query) > 2048 or "\0" in query or type(offset) is not int
                or not 0 <= offset < 2**32 or type(limit) is not int or not 1 <= limit <= 50):
            raise KnowledgeError("knowledge.entries_arguments_invalid")
        try:
            page = checked_page(host("resource.knowledge.list_full", {"scope": scope, "query": query,
                                                                      "offset": offset, "limit": limit}), offset, limit, full=True)
            return _available() | {"entries": page["records"], "total": page["total"], "offset": offset,
                                  "next_offset": page["next_offset"]}
        except Exception as exc:
            return _available(fault_code(exc, "knowledge.store_unavailable"))

    @staticmethod
    def _pending(host: HostRequest, cancelled: Callable[[], bool]) -> frozenset[tuple[str, int]]:
        pending: set[tuple[str, int]] = set()
        total, offset = None, 0
        while not cancelled():
            page = checked_page(host("xingshi.knowledge.list", {"scope": "pending", "offset": offset, "limit": 50}), offset, 50)
            pairs = {knowledge_revision(row) for row in page["records"]}
            if total is not None and page["total"] != total or pending & pairs:
                raise KnowledgeError("knowledge.pending_snapshot_changed")
            total = page["total"]
            pending.update(pairs)
            if page["next_offset"] is None:
                if not pending:
                    raise KnowledgeError("knowledge.no_pending_entries")
                return frozenset(pending)
            offset = page["next_offset"]
        raise KnowledgeError("knowledge.beichen_interrupted")

    def _submit(self, workspace: _Workspace, kind: str, host: HostRequest, requested: object,
                cancelled: Callable[[], bool]) -> dict:
        if (failure := self._route_failure()) is not None:
            raise KnowledgeError(failure)
        with workspace.admission:
            if any(row["phase"] in ("running", "queued") for row in workspace.book.recent()):
                raise KnowledgeError("knowledge.workspace_run_in_progress")
            arguments = ({"sources": self._selected_sources(workspace, host, requested)} if kind == "learn"
                         else {"pending": self._pending(host, cancelled)})
            task = workspace.book.create(kind, **arguments)
            binding = _RunBinding(workspace, task, host)
            native_run_id, registered = None, False

            def admitted(receipt) -> None:
                nonlocal native_run_id, registered
                if not receipt.accepted or not receipt.scheduled or receipt.duplicate:
                    raise KnowledgeError("knowledge.beichen_not_scheduled")
                if self._stopping.is_set() or cancelled():
                    raise KnowledgeError("knowledge.beichen_interrupted")
                run_id = str(receipt.run_id)
                answer = host("resource.knowledge.bind_run", {"beichen_run_id": run_id})
                if answer.get("beichen_run_id") != run_id:
                    raise KnowledgeError("knowledge.native_run_binding_invalid")
                native_run_id = run_id
                with self._lock:
                    if self._stopping.is_set() or cancelled():
                        raise KnowledgeError("knowledge.beichen_interrupted")
                    workspace.book.admitted(task, run_id)
                    self._runs[run_id] = binding
                    registered = True

            try:
                workspace.book.prepare(task)
                event = task_event(task, workspace_id=workspace.book.workspace_id, person_id=self.person_id)
                result = self._application().runtime.submit_event_with_acceptance(event, on_accepted=admitted)
                if not result.scheduled or task.run_id != str(result.run_id):
                    raise KnowledgeError("knowledge.beichen_not_scheduled")
                return {"task_id": task.id, "beichen_run_id": task.run_id}
            except Exception as exc:
                if native_run_id is not None:
                    with self._lock:
                        removed = self._runs.pop(native_run_id, None)
                    if removed is not None or not registered:
                        self._release_async(native_run_id, host)
                code = fault_code(exc, "knowledge.beichen_admission_failed")
                workspace.book.finish(task, completed=False, error=code)
                raise KnowledgeError(code) from exc

    def _recent(self, workspace: _Workspace) -> list[dict]:
        from core.beichen_hub.contracts import HubRunStatus

        by_id = {}
        for row in workspace.book.recent() + workspace.interrupted:
            by_id.setdefault(row["id"], row)
        rows = list(by_id.values())[:30]
        for row in rows:
            if row["phase"] not in ("running", "queued") or not row.get("beichen_run_id"):
                continue
            try:
                state = self._application().runtime_state.run_repository.get(row["beichen_run_id"]).state
                row["beichen_phase"] = state.status.value
                if state.status == HubRunStatus.QUEUED:
                    row["phase"] = "queued"
                elif state.status in (HubRunStatus.WAITING_FOR_CONFIRMATION, HubRunStatus.WAITING_FOR_INPUT):
                    row["error"] = "knowledge.beichen_needs_interaction"
            except Exception:
                row["error"] = "knowledge.beichen_state_unavailable"
        return rows

    def retire_previous_worker_runs(self) -> None:
        from core.beichen_hub.contracts import HubRunStatus

        application = self._application()
        try:
            for record in application.runtime_state.run_repository.list_activity_records():
                event = record.root_event
                kind = knowledge_event_kind(event)
                workspace_id = event.source.metadata.get("workspace_id")
                if kind is None or event.actor.external_id != self.person_id or not _identifier(workspace_id):
                    continue
                with self._lock:
                    if str(record.state.run_id) in self._runs:
                        continue
                # A new worker has no authenticated native callback for this Run.
                state = application.runtime.cancel_run(record.state.run_id, reason="knowledge.beichen_interrupted")
                if state.status == HubRunStatus.CANCELLED:
                    workspace = self._workspace(workspace_id)
                    workspace.interrupted.insert(0, {
                        "id": event.source.external_event_id, "kind": kind, "phase": "interrupted",
                        "error": "knowledge.beichen_interrupted", "beichen_run_id": str(state.run_id),
                        "beichen_phase": state.status.value,
                    })
        except Exception:
            self._startup_failure = "knowledge.beichen_recovery_unavailable"

    def execution_ready(self, event: InboundEvent, run_id: str) -> bool:
        kind = knowledge_event_kind(event)
        with self._lock:
            binding = self._runs.get(str(run_id))
        return (not self._stopping.is_set() and binding is not None and binding.task.kind == kind
                and binding.task.id == event.source.external_event_id
                and binding.workspace.book.workspace_id == event.source.metadata.get("workspace_id")
                and event.actor.external_id == self.person_id)

    def _binding(self, context: ToolExecutionContext) -> _RunBinding:
        with self._lock:
            binding = self._runs.get(str(context.run_id))
        if self._stopping.is_set() or binding is None:
            raise KnowledgeError("knowledge.task_scope_unavailable")
        binding.workspace.book.for_tools(context)
        return binding

    def book_for_tools(self, context: ToolExecutionContext) -> TaskBook:
        return self._binding(context).workspace.book

    def framework_request(self, run_id: str, operation: str, payload: dict) -> dict | None:
        with self._lock:
            binding = self._runs.get(str(run_id))
        if binding is None:
            return None
        if self._stopping.is_set() or operation not in FRAMEWORK_READS:
            raise KnowledgeError("knowledge.task_scope_unavailable")
        return binding.host(operation, payload)

    def store_tool(self, operation: str, arguments: dict, context: ToolExecutionContext) -> dict:
        workspace_id = knowledge_conversation_workspace(getattr(context, "root_event", None), person_id=self.person_id)
        if _identifier(workspace_id) and self._conversation_host is not None:
            if (self._stopping.is_set() or context.is_cancelled()
                    or context.execution_caller_binding().origin_kind != "model"
                    or getattr(context.trigger_event, "metadata", {}).get("beichen_agent_task_feedback") is True):
                return {"status": "error", "code": "knowledge.task_scope_unavailable"}
            load_policy = None
            if operation == "write" and "custom_fields" in arguments:
                load_policy = lambda: LearningPolicy.from_settings(self._workspace(workspace_id).settings.load())
            return invoke_conversation_store_tool(
                lambda name, payload: self._conversation_host(context, name, payload),
                operation, arguments, budget=context.read_payload_budget_bytes(), load_policy=load_policy,
            )
        try:
            binding = self._binding(context)
        except Exception as exc:
            return {"status": "error", "code": fault_code(exc, "knowledge.store_unavailable")}
        return invoke_store_tool(binding.workspace.book, binding.task, binding.host, operation, arguments,
                                 budget=context.read_payload_budget_bytes(), cancelled=context.is_cancelled)

    def observe_terminal(self, run_id: str) -> None:
        from core.beichen_hub.contracts import HubRunStatus

        with self._lock:
            binding = self._runs.pop(run_id, None)
        if binding is None:
            return
        try:
            state = self._application().runtime_state.run_repository.get(run_id).state
            ok = state.status == HubRunStatus.COMPLETED
            error = None if ok else state.failure_code or f"knowledge.beichen_{state.status.value}"
        except Exception:
            ok, error = False, "knowledge.beichen_state_unavailable"
        binding.workspace.book.finish(binding.task, completed=ok, error=error)
        self._release_async(run_id, binding.host)

    def _release_async(self, run_id: str, host: HostRequest) -> None:
        Thread(target=self._release, args=(run_id, host), name="beichen-knowledge-authority-release", daemon=True).start()

    @staticmethod
    def _release(run_id: str, host: HostRequest) -> None:
        try:
            host("resource.knowledge.release", {"beichen_run_id": run_id})
        except Exception:
            # The native owner also retires all retained callbacks on worker replacement.
            pass

    def close(self) -> None:
        self._stopping.set()
        with self._lock:
            bindings, self._runs = self._runs, {}
        for binding in bindings.values():
            binding.workspace.book.finish(binding.task, completed=False, error="knowledge.beichen_interrupted")
