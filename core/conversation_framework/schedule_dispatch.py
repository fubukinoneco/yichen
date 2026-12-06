"""Private native poll, ordinary interactive admission, and read-only reconciliation."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from threading import Lock
from time import monotonic_ns, time_ns
from typing import TYPE_CHECKING, Protocol

from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    InteractiveError, SendTurnRequest, StartTurnRequest, valid_object_id,
)
from core.yichen_llm_workbench.v2.contracts import canonical_sha256

from .contracts import FrameworkActor, FrameworkError
from .schedule_contracts import OccurrenceRecord, OwnerKey
from .schedule_owner import ScheduleOwner
from .schedule_models import BeichenScheduleSource, WorkbenchScheduleSource
from .storage import STORAGE_FAILURES, digest
from .wire import MUTATION_RECEIPT

if TYPE_CHECKING:
    from .native_host import NativeConversationHost


SCHEDULE_POLL = "host.conversation.schedule_poll"
SCHEDULE_AUTHORIZE = "conversation.framework.schedule.authorize"
SCHEDULE_EFFECT_ROUTE = "conversation-framework-schedule-effect"
SCHEDULE_EFFECT_CURRENT = "conversation.framework.schedule.effect.current"
_START = "llm.interactive.turn.start"
_QUEUE = "llm.interactive.turn.queue"
_CREATE = "conversation.framework.session.create"
_LIMIT = 1
_RECONCILE_LIMIT = 4
_MAX_GAP_MS = 3000
_MAX_CLOCK_OFFSET_DELTA_MS = 1000
_TERMINALS = {"completed": "completed", "failed": "failed", "interrupted": "cancelled"}
_PRE_EFFECT_DENIALS = frozenset({
    "conversation.framework.project_denied",
    "conversation.framework.session_denied",
    "conversation.framework.schedule_model_denied",
    "conversation.framework.schedule_claim_denied",
    "conversation.framework.schedule_source_denied",
    "llm.interactive.input_invalid",
    "llm.interactive.model_denied",
    "llm.interactive.model_unavailable",
    "llm.interactive.queue_full",
    "llm.interactive.scope_denied",
    "llm.interactive.turn_busy",
})
_OBSERVATION_GAPS = frozenset({
    "conversation.framework.history_unavailable",
    "conversation.framework.mutation_conflict",
    "conversation.framework.session_denied",
})
_RECEIPT_IDS = ("project_id", "conversation_id", "mutation_id", "request_id", "turn_id", "turn_epoch")
_RECEIPT_CODES = _PRE_EFFECT_DENIALS | {"start_committed", "queue_committed", "start_unconfirmed", "dispatch_unconfirmed", "terminal_committed"}


def project_schedule_occurrence(item: OccurrenceRecord) -> dict:
    receipt = {name: item.receipt[name] for name in _RECEIPT_IDS if valid_object_id(item.receipt.get(name))}
    code = item.receipt.get("code")
    if type(code) is str and code in _RECEIPT_CODES:
        receipt["code"] = code
    return {"occurrence_id": item.occurrence_id, "schedule_revision": item.schedule.revision,
            "due_unix_ms": item.due_unix_ms, "updated_at_unix_ms": item.updated_at_unix_ms,
            "outcome": item.outcome, "receipt": receipt}


class _PollStopped(FrameworkError):
    def __init__(self) -> None:
        super().__init__("schedule_poll_unavailable")


class _InteractiveHost(Protocol):
    def dispatch_interactive(self, *, binding, operation: str, request: SendTurnRequest): ...


class _HostSelector(Protocol):
    def __call__(self, *, activate: bool) -> _InteractiveHost | None: ...


@dataclass(frozen=True, slots=True)
class _Window:
    boundary_ms: int
    wall_ms: int
    monotonic_ns: int

    def start(self, wall_ms: int, steady_ns: int) -> int | None:
        wall_elapsed = wall_ms - self.wall_ms
        elapsed = (steady_ns - self.monotonic_ns) // 1_000_000
        if (0 <= wall_elapsed <= _MAX_GAP_MS and 0 <= elapsed <= _MAX_GAP_MS
                and abs(wall_elapsed - elapsed) < _MAX_CLOCK_OFFSET_DELTA_MS):
            return self.boundary_ms
        return None


def _now_ms() -> int:
    return time_ns() // 1_000_000


def _identity(item: OccurrenceRecord, purpose: str) -> str:
    return digest(["conversation.schedule.v1", item.occurrence_id, purpose])[:32]


def _create_input(item: OccurrenceRecord) -> dict:
    definition = item.schedule.definition
    return {"mutation_id": _identity(item, "create"), "project_id": definition.target.project_id,
            "title": definition.title}


def _start_input(item: OccurrenceRecord, project: str, conversation: str) -> StartTurnRequest:
    definition = item.schedule.definition
    return StartTurnRequest(project_id=project, conversation_id=conversation,
        request_id=_identity(item, "start"), text=definition.prompt, model_option_ref=definition.model_option_ref)


def _start_digest(request: SendTurnRequest, action: str = "start") -> str:
    body = request.model_dump(mode="json")
    # Identical durable request identity to the ordinary interactive start.
    body.pop("attachment_ids")
    body.pop("without_plugins", None)
    return canonical_sha256({"action": action, "request": body})


class ScheduleDispatch:
    def __init__(self, host: NativeConversationHost) -> None:
        self._host = host
        self._poll_gate = Lock()
        self._window: _Window | None = None
        self._reconcile_after: str | None = None
        self._history_after: dict[str, tuple[tuple[str, str, str, str], int, bool]] = {}
        self._storage_blocked_actor: FrameworkActor | None = None

    def storage_blocked(self, actor: FrameworkActor) -> bool:
        return self._storage_blocked_actor is actor

    def discontinue(self) -> None:
        if self._poll_gate.acquire(blocking=False):
            try:
                self._window = None
            finally:
                self._poll_gate.release()

    def poll(self, *, cancelled: Callable[[], bool], fresh: Callable[[], bool],
             effect_current: Callable[[], bool], select_host: _HostSelector,
             runtime_current: Callable[[_InteractiveHost], bool]) -> dict:
        if not self._poll_gate.acquire(blocking=False):
            return {"status": "busy"}
        actor = None
        try:
            control = self._host._schedule_control
            with self._host._guard:
                self._host._open()
                actor = self._host._actor()
            key = OwnerKey(subject_id=actor.subject_id, workspace_id=actor.workspace_id)

            def require_fresh() -> None:
                if (cancelled() or self._host._request_actor() is not actor
                        or fresh() is not True
                        or cancelled() or self._host._request_actor() is not actor):
                    raise _PollStopped()

            with self._host._guard:
                control._assert_current(actor)
                owner = control._get_owner()
            reconciled = self._reconcile(owner, actor, key, cancelled)
            if cancelled():
                raise _PollStopped()
            runtime = select_host(activate=owner._has_enabled(key))
            if runtime is None or not runtime_current(runtime):
                self._window = None
                return {"status": "model_unavailable", "reconciled": reconciled}

            with control._edit_gate:
                require_fresh()
                with self._host._guard:
                    control._assert_current(actor)
                    if cancelled() or not runtime_current(runtime):
                        raise _PollStopped()
                    wall_ms, steady_ns = _now_ms(), monotonic_ns()
                    boundary = None if self._window is None else self._window.start(wall_ms, steady_ns)
                    claims = owner.claim_due(key, wall_ms, limit=_LIMIT, active_window_start_ms=boundary)
            for item in claims:
                self._submit(owner, actor, key, item, runtime, require_fresh,
                             effect_current, lambda: runtime_current(runtime))
            if cancelled() or self._host._request_actor() is not actor or not runtime_current(runtime):
                raise _PollStopped()
            retained = boundary if len(claims) == _LIMIT and boundary is not None else wall_ms
            self._window = _Window(retained, wall_ms, steady_ns)
            self._storage_blocked_actor = None
            return {"status": "polled", "claimed": len(claims), "reconciled": reconciled}
        except FrameworkError as error:
            if error.code in {
                "conversation.framework.schedule_capacity",
                "conversation.framework.schedule_archive_capacity",
                "conversation.framework.schedule_archive_unavailable",
                "conversation.framework.schedule_archive_conflict",
                "conversation.framework.schedule_archive_invalid",
            }:
                # Keep the diagnosable condition, without exposing another
                # owner's archive identity or content through the caller.
                self._storage_blocked_actor = actor
            self._window = None
            raise
        except BaseException:
            self._window = None
            raise
        finally:
            self._poll_gate.release()

    def _submit(self, owner, actor, key, item, runtime, require_fresh, effect_current, runtime_current) -> None:
        control = self._host._schedule_control
        definition = item.schedule.definition
        target = definition.target
        source = item.schedule.source
        receipt = {"request_id": _identity(item, "start")}
        if target.kind == "new_conversation":
            receipt["mutation_id"] = _identity(item, "create")
        else:
            receipt.update(project_id=target.project_id, conversation_id=target.conversation_id)
        create_uncertain = created = start_attempted = False
        gate_error: Exception | None = None
        sequence_revision = None

        def checked() -> None:
            control._assert_current(actor)
            if not runtime_current():
                raise _PollStopped()
            if (denial := owner.current_claim_denial(key, item.occurrence_id)) is not None:
                raise FrameworkError(denial)
            control._preflight(actor, definition)
            if source is not None:
                control._source_scope(actor, source, definition)

        def check_sequence() -> None:
            nonlocal sequence_revision
            if isinstance(source, WorkbenchScheduleSource):
                current = self._host.due_workbench_schedule_revision(actor, source)
                if current is None or (sequence_revision is not None and sequence_revision != current):
                    raise FrameworkError("schedule_source_denied")
                sequence_revision = current

        try:
            with control._edit_gate:
                check_sequence()
                if target.kind == "new_conversation":
                    require_fresh()
                with self._host._guard:
                    checked()
                    if target.kind == "new_conversation":
                        create = _create_input(item)
                        if self._host._mutation_key(actor, create["mutation_id"]) in self._host._catalog.state.mutations:
                            # Even "preparing" is a possibly committed original.
                            raise _PollStopped()
                        create_uncertain = True
                        self._host.dispatch(_CREATE, create)
                    scope = self._target(item)
                    if scope is None:
                        raise _PollStopped()
                    project, conversation = scope
                    created = target.kind == 'new_conversation'
                    create_uncertain = False
                    receipt.update(project_id=project, conversation_id=conversation)

                request = _start_input(item, project, conversation)
                expected_digest = _start_digest(request)
                action = "start"

                def append_start(payload, append) -> int:
                    nonlocal start_attempted, gate_error
                    # Runtime holds the ordinary per-conversation action lane.
                    # Never acquire that lane under the edit or framework gate.
                    try:
                        with control._edit_gate:
                            require_fresh()
                            check_sequence()
                            with self._host._guard:
                                checked()
                                if (start_attempted or payload.get("action") != action
                                        or payload.get("request_id") != request.request_id
                                        or payload.get("request_sha256") != expected_digest):
                                    raise _PollStopped()
                                if action == "start" and target.kind == "existing_conversation":
                                    queue = self._host._history.queue_snapshot(conversation, preview=True)
                                    if queue["entries"] or queue["paused"]:
                                        raise InteractiveError("llm.interactive.turn_busy")
                                start_attempted = True
                                return append()
                    except Exception as exc:
                        gate_error = exc
                        raise

                def admission_current() -> bool:
                    if not effect_current():
                        return False
                    if action != "queue" or source is None:
                        return True
                    try:
                        check_sequence()
                        with self._host._guard:
                            if self._host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
                                return False
                            control._source_scope(actor, source, definition)
                        return True
                    except (InteractiveError, *STORAGE_FAILURES):
                        return False

                delegation = 'beichen-control:' + source.delegation if isinstance(source, BeichenScheduleSource) else None
                binding = self._host.issue_binding(project, conversation,
                    _effect_current=admission_current, _append_start=append_start, _control_subject=delegation)

            # Do not hold framework, native, sidecar or edit locks over runtime
            # admission. The actual command append rechecks the exact claim.
            try:
                runtime.dispatch_interactive(binding=binding, operation=_START, request=request)
            except InteractiveError as exc:
                denial = gate_error or exc
                if (target.kind != "existing_conversation" or start_attempted
                        or getattr(denial, "code", None) != "llm.interactive.turn_busy"):
                    raise
                # Busy is a proven pre-append denial. Never fall back after
                # an unknown write. Both routes use the same occurrence key.
                gate_error = None
                action = "queue"
                request = SendTurnRequest.model_validate(request.model_dump(exclude={"without_plugins"}))
                expected_digest = _start_digest(request, action)

                runtime.dispatch_interactive(binding=binding, operation=_QUEUE, request=request)
            self._observe(item, actor, receipt)
            if "turn_id" in receipt:
                outcome, code = "accepted", "queue_committed" if "entry_id" in receipt else "start_committed"
            else:
                outcome, code = "unknown", "start_unconfirmed"
        except Exception as exc:
            error = gate_error if gate_error is not None else exc
            if getattr(error, "code", None) in {
                "conversation.framework.storage_result_unknown",
                "conversation.framework.schedule_generation_conflict",
                "conversation.framework.storage_unavailable",
            }:
                raise error
            if isinstance(error, _PollStopped) and self._host._request_actor() is not actor:
                raise error
            raw = error.code if isinstance(error, InteractiveError) else None
            if not create_uncertain and not start_attempted and raw in _PRE_EFFECT_DENIALS:
                outcome, code = ("failed" if created and source is not None else "rejected"), raw
            else:
                outcome, code = "unknown", "dispatch_unconfirmed"
        self._record(owner, actor, key, item, outcome, {**receipt, "code": code})
        if outcome == "unknown":
            raise _PollStopped()

    def _target(self, item: OccurrenceRecord) -> tuple[str, str] | None:
        target = item.schedule.definition.target
        if target.kind == "existing_conversation":
            return target.project_id, target.conversation_id
        evidence = self._host.dispatch(MUTATION_RECEIPT, {
            "operation": "session.create", "request": _create_input(item),
        })
        project, conversation = evidence.get("project_id"), evidence.get("conversation_id")
        if (evidence.get("status") != "committed" or not valid_object_id(project)
                or not valid_object_id(conversation) or target.project_id not in (None, project)):
            return None
        return project, conversation

    def _observe(self, item: OccurrenceRecord, actor: FrameworkActor, receipt: dict,
                 *, terminal: bool = False) -> str | None:
        if (target := self._target(item)) is None:
            return None
        project, conversation = target
        request = _start_input(item, project, conversation)
        references = {"project_id": project, "conversation_id": conversation, "request_id": request.request_id}
        if item.schedule.definition.target.kind == "new_conversation":
            references["mutation_id"] = _identity(item, "create")
        if any(name in item.receipt and item.receipt[name] != value for name, value in references.items()):
            return None
        receipt.update(references)
        host = self._host
        with host._guard:
            session = host._operation_receipt_scope(actor, request)
            if conversation in host._unknown_history:
                return None
        incomplete, event = host._locate_operation_receipt(conversation, request.request_id)
        if incomplete or event is None:
            return None
        payload = event["payload"]
        queued = event["kind"] == "queue.state"
        if queued:
            entry = payload.get("_entry") or {}
            payload = payload.get("_receipt") or {}
            if (item.schedule.definition.target.kind != "existing_conversation"
                    or event["payload"].get("_receipt_subject") != actor.subject_id
                    or not valid_object_id(payload.get("entry_id"))
                    or any(entry.get(k) != payload.get(k) for k in ("entry_id", "turn_id", "turn_epoch"))
                    or entry.get("text") != request.text or entry.get("model_option_ref") != request.model_option_ref
                    or entry.get("attachment_ids") != []):
                return None
        elif event["kind"] != "turn.command":
            return None
        turn, epoch = payload.get("turn_id"), payload.get("turn_epoch")
        action = "queue" if queued else "start"
        if (payload.get("action") != action or payload.get("disposition") != ("queued" if queued else "accepted")
                or payload.get("request_id") != request.request_id
                or payload.get("request_sha256") != _start_digest(request, action)
                or not valid_object_id(turn) or not valid_object_id(epoch)
                or any(name in item.receipt and item.receipt[name] != value
                       for name, value in (("turn_id", turn), ("turn_epoch", epoch), ("entry_id", payload.get("entry_id"))))):
            return None

        state = None
        history_key = (conversation, turn, epoch, event["event_id"])
        if terminal:
            saved_key, after, waiting = self._history_after.get(item.occurrence_id, (history_key, event["sequence"], queued))
            if saved_key != history_key:
                after, waiting = event["sequence"], queued
            page = host._history.read(conversation, after_sequence=after, limit=32)
            if page.tail_incomplete:
                return None
            for record in page.events:
                fact = record["payload"]
                if waiting and record["kind"] == "queue.state":
                    if fact.get("_activated") == {"turn_id": turn, "turn_epoch": epoch}:
                        waiting = False
                    elif ((fact.get("_entry") or {}).get("entry_id") == payload["entry_id"]
                            or not any(x["entry_id"] == payload["entry_id"] for x in fact["entries"])):
                        # Removal or user replacement ends the scheduled input;
                        # a replacement with the same entry ID is not its run.
                        state = "cancelled"
                        break
                if (waiting or record["kind"] != "turn.state" or fact.get("turn_id") != turn
                        or fact.get("turn_epoch") != epoch):
                    continue
                if fact.get("state") == "unknown" or fact.get("code") == "conversation.framework.reopened_without_execution":
                    state = "unknown"
                elif type(fact.get("state")) is str and fact["state"] in _TERMINALS:
                    state = _TERMINALS[fact["state"]]
                    break

        with host._guard:
            current = host._operation_receipt_scope(actor, request)
            if (current.agent_uid, current.owner_id, current.owner_epoch, current.permission_revision) != (
                session.agent_uid, session.owner_id, session.owner_epoch, session.permission_revision,
            ) or conversation in host._unknown_history:
                return None
            if terminal:
                self._history_after[item.occurrence_id] = (history_key, page.next_sequence, waiting)
            receipt.update(turn_id=turn, turn_epoch=epoch)
            if queued:
                receipt["entry_id"] = payload["entry_id"]
        return state

    def _reconcile(self, owner, actor, key, cancelled) -> int:
        items = owner._unresolved_page(key, after=self._reconcile_after, limit=_RECONCILE_LIMIT)
        changed = 0
        for item in items:
            if cancelled() or self._host._request_actor() is not actor:
                raise _PollStopped()
            receipt = {"request_id": _identity(item, "start")}
            target = item.schedule.definition.target
            if target.kind == "existing_conversation":
                receipt.update(project_id=target.project_id, conversation_id=target.conversation_id)
            else:
                receipt["mutation_id"] = _identity(item, "create")
            try:
                state = self._observe(item, actor, receipt, terminal=True)
            except FrameworkError as error:
                if error.code not in _OBSERVATION_GAPS:
                    raise
                state = None
            except STORAGE_FAILURES:
                self._history_after.pop(item.occurrence_id, None)
                state = None
            if state in _TERMINALS.values():
                outcome, code = state, "terminal_committed"
            elif item.outcome == "claimed" and "turn_id" in receipt and state != "unknown":
                outcome, code = "accepted", "queue_committed" if "entry_id" in receipt else "start_committed"
            elif (item.outcome == "claimed" or (state == "unknown" and item.outcome == "accepted")):
                outcome, code = "unknown", "dispatch_unconfirmed"
            else:
                self._reconcile_after = item.occurrence_id
                continue
            # Preserve only identifiers already verified from the same receipt.
            projected = {name: item.receipt[name] for name in (*_RECEIPT_IDS, "entry_id") if valid_object_id(item.receipt.get(name))}
            try:
                self._record(owner, actor, key, item, outcome, {**projected, **receipt, "code": code})
            except Exception:
                self._history_after.pop(item.occurrence_id, None)
                raise
            if outcome not in ("accepted", "unknown"):
                self._history_after.pop(item.occurrence_id, None)
            self._reconcile_after = item.occurrence_id
            changed += 1
        return changed

    def _record(self, owner: ScheduleOwner, actor, key, item, outcome, receipt) -> None:
        with self._host._guard:
            self._host._schedule_control._assert_current(actor)
            owner.record_outcome(key, item.occurrence_id, expected_outcome=item.outcome,
                                outcome=outcome, receipt=receipt, now_ms=_now_ms())
