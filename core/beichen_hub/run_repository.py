from __future__ import annotations

import threading
from dataclasses import dataclass, replace
from typing import Any, Callable, Protocol, runtime_checkable

from pydantic import Field, field_validator

from .capture_evidence import trusted_desktop_capture_scope
from .vision_observer import vision_observer_event_scope
from .confirmation_policy import ConfirmationPolicy, same_interaction_actor, same_interaction_session
from .contracts import (
    ConfirmationAuthorization,
    EventType,
    HubRunPhase,
    HubRunState,
    HubRunStatus,
    HubResponseItem,
    HubResponseKind,
    HubResponse,
    ResponseDeliveryStatus,
    InboundEvent,
    InteractionKind,
    InteractionResponsePayload,
    InvocationId,
    ReplyTarget,
    RunId,
    SubmissionResult,
    utc_now,
)
from .contracts.common import ContractModel, ensure_json_serializable
from .contracts.managed_child import ManagedChildBinding, ManagedChildRunEvidence
from .errors import (
    HUB_INTERACTION_MISMATCH,
    HUB_INVALID_TRANSITION,
    HUB_RUN_NOT_FOUND,
    HubRuntimeError,
)


class TerminalResponseIntent(ContractModel):
    kind: HubResponseKind
    items: list[HubResponseItem] = Field(min_length=1)
    metadata: dict[str, Any] = Field(default_factory=dict)
    emission_key: str = Field(min_length=1, max_length=512)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


@dataclass(frozen=True, slots=True)
class AdmissionAckKey:
    """Opaque, source-owner-derived scope and frozen admission evidence, not authority."""

    scope_key: str
    event_id: str
    evidence_sha256: str

    def __post_init__(self) -> None:
        for value in (self.scope_key, self.evidence_sha256):
            if not isinstance(value, str) or len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
                raise ValueError("admission acknowledgement digest is invalid")
        if (not isinstance(self.event_id, str) or not 1 <= len(self.event_id) <= 512
                or any(c.isspace() or ord(c) < 32 for c in self.event_id)):
            raise ValueError("admission acknowledgement event is invalid")


AdmissionAckResolver = Callable[[InboundEvent], AdmissionAckKey | None]


@dataclass(frozen=True, slots=True)
class AdmissionAckConfirmation:
    run_id: RunId
    key: AdmissionAckKey


@dataclass(frozen=True, slots=True)
class RunRecord:
    state: HubRunState
    root_event: InboundEvent
    trigger_event: InboundEvent
    scheduling_key: str
    queue_sequence: int = 0
    interaction_events: tuple[InboundEvent, ...] = ()
    next_response_sequence: int = 1
    execution_lease_id: str | None = None
    execution_generation: int | None = None
    recovered_from_crash: bool = False
    crash_recovery_count: int = 0
    terminal_response_intent: TerminalResponseIntent | None = None
    native_response_closed_reason: str | None = None
    managed_child_binding: ManagedChildBinding | None = None
    managed_child_run_ids: tuple[RunId, ...] = ()
    managed_child_evidence: ManagedChildRunEvidence | None = None
    admission_ack_key: AdmissionAckKey | None = None
    admission_ack_confirmed: bool = False
    admission_ack_classified: bool = False
    wait_model_binding: str | None = None

    def matches_response(self, response: HubResponse, event: InboundEvent) -> bool:
        """Mirror the publisher: a resumed Run replies to its triggering event."""
        return (
            response.run_id == self.state.run_id
            and (not isinstance(event.payload, InteractionResponsePayload) or event.payload.run_id == self.state.run_id)
            and response.inbound_event_id == event.event_id
            and response.reply_target == (event.reply_target or self.root_event.reply_target)
        )


@dataclass(frozen=True, slots=True)
class AdmissionAckPage:
    records: tuple[RunRecord, ...]
    next_cursor: str | None


@dataclass(frozen=True, slots=True)
class AdmissionAckClassification:
    classified_count: int
    remaining: bool


@dataclass(frozen=True, slots=True)
class AdmissionAckOutput:
    response: HubResponse
    status: ResponseDeliveryStatus
    prepared_delivery: dict[str, Any] | None
    leased: bool
    adapter: str
    instance_id: str


@dataclass(frozen=True, slots=True)
class AdmissionAckRunInventory:
    record: RunRecord
    outputs: tuple[AdmissionAckOutput, ...]


@dataclass(frozen=True, slots=True)
class AdmissionInventorySnapshot:
    admitted_scope_keys: frozenset[str]
    accepted_run_count: int
    unsettled_run_ids: tuple[RunId, ...]


@runtime_checkable
class AdmissionInventoryRepositoryExtension(Protocol):
    def inspect_admission_inventory(
        self, *, scope_key: str | None, limit: int = 4096,
    ) -> tuple[AdmissionAckRunInventory, ...]: ...

    def list_admitted_for_reproof(self, *,scope_key:str,limit:int=40,cursor:str|None=None) -> AdmissionAckPage: ...

    def inspect_admitted_record(self, *,scope_key:str,run_id:RunId) -> RunRecord: ...

    def audit_admission_inventory(self, *,record_selector:Callable[[RunRecord],bool],
        settlement_scope_keys:frozenset[str],output_is_settled:Callable[[RunRecord,AdmissionAckOutput],bool],
        candidate_event_prefixes:tuple[str,...],candidate_output_adapters:tuple[str,...],
        active_run_ids:frozenset[RunId]=frozenset(),limit:int=4096) -> AdmissionInventorySnapshot: ...


def classify_admission_ack(record: RunRecord, resolver: AdmissionAckResolver) -> RunRecord:
    key = resolver(record.root_event)
    if key is not None and not isinstance(key, AdmissionAckKey):
        raise ValueError("admission acknowledgement resolver returned an invalid key")
    if record.admission_ack_classified:
        if key != record.admission_ack_key:
            raise ValueError("admission acknowledgement frozen evidence changed")
        return record
    return replace(record, admission_ack_key=key, admission_ack_classified=True)


@runtime_checkable
class AdmissionAcknowledgementRepositoryExtension(Protocol):
    def configure_admission_acknowledgements(self, resolver: AdmissionAckResolver) -> None: ...

    def classify_legacy_admission_acknowledgements(self, *, limit: int = 128) -> AdmissionAckClassification: ...

    def list_pending_admission_acknowledgements(
        self, *, scope_key: str, limit: int = 40, cursor: str | None = None,
    ) -> AdmissionAckPage: ...

    def confirm_admission_acknowledgements(
        self, *, scope_key: str, confirmations: tuple[AdmissionAckConfirmation, ...],
    ) -> tuple[RunId, ...]: ...


NATIVE_CONVERSATION_RELOADED = "native_conversation_reloaded"
NATIVE_CONVERSATION_INTERRUPTED = "native_conversation_interrupted_by_restart"

NATIVE_RESPONSE_CLOSURE_REASONS = frozenset(
    {
        "native_conversation_cancelled",
        "native_conversation_timed_out",
        "native_conversation_consumer_failed",
        NATIVE_CONVERSATION_RELOADED,
        NATIVE_CONVERSATION_INTERRUPTED,
    }
)


def is_native_default_run(record: RunRecord, *, owner_id: str | None = None) -> bool:
    event = record.root_event
    observer = vision_observer_event_scope(event)
    if observer is not None:
        return owner_id is None or observer["owner_id"] == owner_id
    target = event.reply_target
    native = (
        event.source.adapter == "native_frontend"
        and event.source.instance_id == "native-default"
        and target is not None
        and target.adapter == "native_frontend"
        and target.instance_id == "native-default"
    )
    if not native or owner_id is None:
        return native
    scope = event.source.metadata.get("beichen_trusted_host_scope")
    if scope is None:
        return event.actor.external_id == owner_id
    # The authenticated owner and the device channel principal are distinct.
    # Only the connector's complete, internally consistent host scope selects
    # a modern native run; malformed scope must not fall back to actor matching.
    if not isinstance(scope, dict) or trusted_desktop_capture_scope(scope) is None:
        return False
    generation = scope.get("desktop_worker_generation")
    source = event.source.metadata.get("source")
    source_metadata = source.get("metadata") if isinstance(source, dict) else None
    return (
        scope.get("owner_id") == owner_id
        and scope.get("principal_id") == event.actor.external_id
        and isinstance(scope.get("principal_id"), str)
        and bool(scope["principal_id"].strip())
        and isinstance(source_metadata, dict)
        and scope.get("workspace_id") == source_metadata.get("workspace_id")
        and isinstance(scope.get("workspace_id"), str)
        and bool(scope["workspace_id"].strip())
        and scope.get("desktop_session_id") == target.address.get("session_id")
        and isinstance(scope.get("desktop_session_id"), str)
        and bool(scope["desktop_session_id"].strip())
        and isinstance(generation, int)
        and not isinstance(generation, bool)
        and generation >= 1
    )


def close_native_response_record(record: RunRecord, *, reason_code: str) -> RunRecord:
    if reason_code not in NATIVE_RESPONSE_CLOSURE_REASONS:
        raise ValueError("native response closure reason is invalid")
    if not is_native_default_run(record):
        raise ValueError("native response closure scope is invalid")
    if record.native_response_closed_reason is not None:
        return record
    state = record.state
    if state.status in {
        HubRunStatus.QUEUED,
        HubRunStatus.RUNNING,
        HubRunStatus.WAITING_FOR_INPUT,
        HubRunStatus.WAITING_FOR_CONFIRMATION,
    }:
        state = state.transition(HubRunStatus.CANCELLED, cancellation_reason=reason_code)
    else:
        state = state.model_copy(
            update={"revision": state.revision + 1, "updated_at": utc_now()}
        )
    return replace(
        record,
        state=state,
        terminal_response_intent=None,
        native_response_closed_reason=reason_code,
        execution_lease_id=None,
        execution_generation=None,
    )


def native_response_delivery_closed(record: RunRecord, target: ReplyTarget) -> bool:
    return (
        target.adapter == "native_frontend"
        and target.instance_id == "native-default"
        and (
            record.native_response_closed_reason is not None
            or record.state.status == HubRunStatus.CANCELLED
        )
    )


class RunRepository(Protocol):
    def find_by_deduplication_key(self, key: str) -> RunRecord | None:
        ...

    def register_event(
        self,
        event: InboundEvent,
        *,
        scheduling_key: str,
        confirmation_policy: ConfirmationPolicy,
    ) -> SubmissionResult:
        ...

    def get(self, run_id: RunId) -> RunRecord:
        ...

    def recover_runnable(self) -> list[RunRecord]:
        ...

    def claim_for_execution(
        self,
        run_id: RunId,
        *,
        generation: int,
        lease_id: str,
    ) -> RunRecord:
        ...

    def replace_state(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        wait_model_binding: str | None = None,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        ...

    def advance_phase(
        self,
        run_id: RunId,
        phase: HubRunPhase,
        *,
        current_invocation_id: InvocationId | None = None,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        ...

    def allocate_response_sequence(self, run_id: RunId) -> int:
        ...

    def cancel_if_active(self, run_id: RunId, reason: str) -> RunRecord:
        ...

    def status_counts(self) -> dict[str, int]:
        ...


@runtime_checkable
class ManagedChildRunRepositoryExtension(Protocol):
    def register_managed_child_event(
        self, event: InboundEvent, *, scheduling_key: str,
        confirmation_policy: ConfirmationPolicy, binding: ManagedChildBinding,
    ) -> SubmissionResult: ...

    def record_managed_child_evidence(
        self, run_id: RunId, evidence: ManagedChildRunEvidence, *,
        generation: int, lease_id: str,
    ) -> None: ...


@runtime_checkable
class ActivityRunRepositoryExtension(Protocol):
    def list_activity_records(self) -> tuple[RunRecord, ...]:
        """Read committed nonterminal states without recovery or interaction expiry."""
        ...


@runtime_checkable
class WaitingRunRepositoryExtension(Protocol):
    def list_waiting(self) -> tuple[RunRecord, ...]:
        ...


@runtime_checkable
class TerminalResponseIntentReaderExtension(Protocol):
    def list_terminal_response_intents(self) -> tuple[RunRecord, ...]:
        ...


@runtime_checkable
class TerminalResponseIntentWriterExtension(Protocol):
    def replace_state_with_terminal_intent(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        terminal_response_intent: TerminalResponseIntent,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        ...


@runtime_checkable
class NativeResponseClosureExtension(Protocol):
    def close_native_response_delivery(
        self, run_id: RunId, *, reason_code: str
    ) -> RunRecord: ...


class InMemoryRunRepository:
    """Temporary process-local repository; it does not promise crash recovery."""

    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._records: dict[RunId, RunRecord] = {}
        self._run_by_deduplication_key: dict[str, RunId] = {}
        self._events_by_id: dict[str, InboundEvent] = {}
        self._next_queue_sequence = 1

    def find_by_deduplication_key(self, key: str) -> RunRecord | None:
        with self._lock:
            run_id = self._run_by_deduplication_key.get(key)
            return self._records.get(run_id) if run_id is not None else None

    def register_event(
        self,
        event: InboundEvent,
        *,
        scheduling_key: str,
        confirmation_policy: ConfirmationPolicy,
    ) -> SubmissionResult:
        with self._lock:
            duplicate_run_id = self._run_by_deduplication_key.get(
                event.deduplication_key
            )
            if duplicate_run_id is not None:
                record = self._records[duplicate_run_id]
                return SubmissionResult(
                    event_id=event.event_id,
                    run_id=duplicate_run_id,
                    accepted=True,
                    duplicate=True,
                    current_status=record.state.status,
                )

            if event.event_type == EventType.INTERACTION_RESPONSE:
                return self._register_interaction(event, confirmation_policy)
            return self._register_new_run(event, scheduling_key)

    def get(self, run_id: RunId) -> RunRecord:
        with self._lock:
            try:
                return self._records[run_id]
            except KeyError as exc:
                raise HubRuntimeError(
                    HUB_RUN_NOT_FOUND,
                    "Run was not found.",
                    details={"run_id": run_id},
                ) from exc

    def register_managed_child_event(
        self, event: InboundEvent, *, scheduling_key: str,
        confirmation_policy: ConfirmationPolicy, binding: ManagedChildBinding,
    ) -> SubmissionResult:
        with self._lock:
            parent = self.get(binding.parent_run_id)
            if parent.state.status != HubRunStatus.RUNNING:
                raise ValueError("managed child admission requires its running parent")
            result = self.register_event(
                event, scheduling_key=scheduling_key, confirmation_policy=confirmation_policy,
            )
            child = self.get(result.run_id)
            if result.duplicate:
                if child.managed_child_binding != binding:
                    raise ValueError("managed child deduplication binding mismatch")
                return result
            self._records[result.run_id] = replace(child, managed_child_binding=binding)
            self._records[binding.parent_run_id] = replace(
                parent, managed_child_run_ids=(*parent.managed_child_run_ids, result.run_id),
            )
            return result

    def record_managed_child_evidence(
        self, run_id: RunId, evidence: ManagedChildRunEvidence, *,
        generation: int, lease_id: str,
    ) -> None:
        with self._lock:
            record = self.get(run_id)
            self._validate_execution_lease(record, generation, lease_id)
            if record.managed_child_binding is None or record.state.status != HubRunStatus.RUNNING:
                raise ValueError("managed child evidence requires its active durable admission")
            previous = record.managed_child_evidence or ManagedChildRunEvidence()
            self._records[run_id] = replace(record, managed_child_evidence=previous.merge(evidence))

    def recover_runnable(self) -> list[RunRecord]:
        with self._lock:
            recovered: list[RunRecord] = []
            for run_id, record in tuple(self._records.items()):
                if record.state.status == HubRunStatus.RUNNING:
                    recovery_count = record.crash_recovery_count + 1
                    state = (
                        record.state.transition(
                            HubRunStatus.CANCELLED,
                            cancellation_reason=(
                                "run.crash_recovery_budget_exhausted"
                            ),
                        )
                        if recovery_count > 3
                        else record.state.recover_after_crash()
                    )
                    record = replace(
                        record,
                        state=state,
                        execution_lease_id=None,
                        execution_generation=None,
                        recovered_from_crash=recovery_count <= 3,
                        crash_recovery_count=recovery_count,
                    )
                    self._records[run_id] = record
                if record.state.status == HubRunStatus.QUEUED:
                    recovered.append(record)
            return sorted(
                recovered,
                key=lambda item: (
                    item.scheduling_key,
                    item.queue_sequence,
                ),
            )

    def list_activity_records(self) -> tuple[RunRecord, ...]:
        with self._lock:
            return tuple(
                record for record in self._records.values()
                if record.state.status in {
                    HubRunStatus.QUEUED, HubRunStatus.RUNNING,
                    HubRunStatus.WAITING_FOR_INPUT, HubRunStatus.WAITING_FOR_CONFIRMATION,
                }
            )

    def list_waiting(self) -> tuple[RunRecord, ...]:
        with self._lock:
            return tuple(
                sorted(
                    (
                        record
                        for record in self._records.values()
                        if record.state.status
                        in {
                            HubRunStatus.WAITING_FOR_INPUT,
                            HubRunStatus.WAITING_FOR_CONFIRMATION,
                        }
                    ),
                    key=lambda item: (item.scheduling_key, item.queue_sequence),
                )
            )

    def list_terminal_response_intents(self) -> tuple[RunRecord, ...]:
        with self._lock:
            return tuple(
                sorted(
                    (
                        record
                        for record in self._records.values()
                        if record.terminal_response_intent is not None
                    ),
                    key=lambda item: (item.scheduling_key, item.queue_sequence),
                )
            )

    def claim_for_execution(
        self,
        run_id: RunId,
        *,
        generation: int,
        lease_id: str,
    ) -> RunRecord:
        with self._lock:
            record = self.get(run_id)
            if record.state.status != HubRunStatus.QUEUED:
                raise HubRuntimeError(
                    HUB_INVALID_TRANSITION,
                    "Only a queued run can be claimed.",
                )
            running = record.state.transition(HubRunStatus.RUNNING)
            updated = replace(
                record,
                state=running,
                execution_lease_id=lease_id,
                execution_generation=generation,
                recovered_from_crash=False,
            )
            self._records[run_id] = updated
            return updated

    def replace_state(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        wait_model_binding: str | None = None,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        return self._replace_state(
            run_id,
            expected_revision=expected_revision,
            state=state,
            terminal_response_intent=None,
            wait_model_binding=wait_model_binding,
            generation=generation,
            lease_id=lease_id,
        )

    def replace_state_with_terminal_intent(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        terminal_response_intent: TerminalResponseIntent,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        return self._replace_state(
            run_id,
            expected_revision=expected_revision,
            state=state,
            terminal_response_intent=terminal_response_intent,
            generation=generation,
            lease_id=lease_id,
        )

    def _replace_state(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        wait_model_binding: str | None = None,
        terminal_response_intent: TerminalResponseIntent | None,
        generation: int | None,
        lease_id: str | None,
    ) -> RunRecord:
        with self._lock:
            record = self.get(run_id)
            if record.state.revision != expected_revision:
                raise HubRuntimeError(
                    HUB_INVALID_TRANSITION,
                    "Run state changed concurrently.",
                    retryable=True,
                    details={
                        "run_id": run_id,
                        "expected_revision": expected_revision,
                        "actual_revision": record.state.revision,
                    },
                )
            if state.run_id != run_id or state.revision != expected_revision + 1:
                raise HubRuntimeError(
                    HUB_INVALID_TRANSITION,
                    "Replacement state does not follow the current revision.",
                )
            if terminal_response_intent is not None and state.status not in {
                HubRunStatus.FAILED,
                HubRunStatus.TIMED_OUT,
            }:
                raise HubRuntimeError(
                    HUB_INVALID_TRANSITION,
                    "Terminal response intent requires a failed or timed-out run.",
                )
            self._validate_execution_lease(record, generation, lease_id)
            updated = replace(
                record,
                state=state,
                wait_model_binding=wait_model_binding if state.pending_interaction is not None else None,
                terminal_response_intent=terminal_response_intent,
                execution_lease_id=(
                    record.execution_lease_id
                    if state.status == HubRunStatus.RUNNING
                    else None
                ),
                execution_generation=(
                    record.execution_generation
                    if state.status == HubRunStatus.RUNNING
                    else None
                ),
            )
            self._records[run_id] = updated
            return updated

    def advance_phase(
        self,
        run_id: RunId,
        phase: HubRunPhase,
        *,
        current_invocation_id: InvocationId | None = None,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        with self._lock:
            record = self.get(run_id)
            self._validate_execution_lease(record, generation, lease_id)
            state = record.state.advance_phase(
                phase,
                current_invocation_id=current_invocation_id,
            )
            updated = replace(record, state=state)
            self._records[run_id] = updated
            return updated

    def allocate_response_sequence(self, run_id: RunId) -> int:
        with self._lock:
            record = self.get(run_id)
            sequence = record.next_response_sequence
            self._records[run_id] = replace(
                record,
                next_response_sequence=sequence + 1,
            )
            return sequence

    def enqueue_response_with_sequence(
        self,
        response: HubResponse,
        enqueue: Callable[[HubResponse], tuple[HubResponse, bool]],
    ) -> tuple[HubResponse, bool] | None:
        with self._lock:
            record = self.get(response.run_id)
            if native_response_delivery_closed(record, response.reply_target):
                return None
            sequence = record.next_response_sequence
            updated = replace(record, next_response_sequence=sequence + 1)
            stored, inserted = enqueue(response.model_copy(update={"sequence": sequence}))
            if inserted:
                self._records[response.run_id] = updated
            return stored, inserted

    def cancel_if_active(self, run_id: RunId, reason: str) -> RunRecord:
        with self._lock:
            record = self.get(run_id)
            if record.state.status in {
                HubRunStatus.QUEUED,
                HubRunStatus.RUNNING,
                HubRunStatus.WAITING_FOR_INPUT,
                HubRunStatus.WAITING_FOR_CONFIRMATION,
            }:
                state = record.state.transition(
                    HubRunStatus.CANCELLED,
                    cancellation_reason=reason,
                )
                record = replace(record, state=state)
                record = replace(
                    record,
                    execution_lease_id=None,
                    execution_generation=None,
                )
                self._records[run_id] = record
            return record

    def status_counts(self) -> dict[str, int]:
        with self._lock:
            counts = {status.value: 0 for status in HubRunStatus}
            for record in self._records.values():
                counts[record.state.status.value] += 1
            return counts

    def close_native_response_delivery(
        self, run_id: RunId, *, reason_code: str
    ) -> RunRecord:
        with self._lock:
            record = close_native_response_record(self.get(run_id), reason_code=reason_code)
            self._records[run_id] = record
            return record

    def _register_new_run(
        self,
        event: InboundEvent,
        scheduling_key: str,
    ) -> SubmissionResult:
        state = HubRunState.create(event.event_id)
        record = RunRecord(
            state=state,
            root_event=event,
            trigger_event=event,
            scheduling_key=scheduling_key,
            queue_sequence=self._allocate_queue_sequence(),
        )
        self._records[state.run_id] = record
        self._remember_event(event, state.run_id)
        return SubmissionResult(
            event_id=event.event_id,
            run_id=state.run_id,
            accepted=True,
            scheduled=True,
            current_status=state.status,
        )

    def _register_interaction(
        self,
        event: InboundEvent,
        confirmation_policy: ConfirmationPolicy,
    ) -> SubmissionResult:
        payload = event.payload
        if not isinstance(payload, InteractionResponsePayload):
            raise AssertionError("interaction event has incompatible payload")
        record = self.get(payload.run_id)
        pending = record.state.pending_interaction
        expected_status = {
            InteractionKind.INPUT: HubRunStatus.WAITING_FOR_INPUT,
            InteractionKind.CONFIRMATION: HubRunStatus.WAITING_FOR_CONFIRMATION,
        }[payload.interaction_kind]
        if (
            not same_interaction_session(record.root_event, event)
            or (payload.interaction_kind == InteractionKind.INPUT
                and not same_interaction_actor(record.root_event, event))
            or record.state.status != expected_status
            or pending is None
            or pending.interaction_id != payload.interaction_id
            or pending.kind != payload.interaction_kind
            or (
                pending.expires_at is not None
                and pending.expires_at <= utc_now()
            )
        ):
            raise HubRuntimeError(
                HUB_INTERACTION_MISMATCH,
                "Interaction response does not match the pending interaction.",
                details={
                    "run_id": payload.run_id,
                    "interaction_id": payload.interaction_id,
                },
            )

        authorization = ConfirmationAuthorization.NOT_REQUIRED
        if payload.interaction_kind == InteractionKind.CONFIRMATION:
            decision = confirmation_policy.authorize(
                root_event=record.root_event,
                response_event=event,
                pending_interaction=pending,
            )
            authorization = (
                ConfirmationAuthorization.AUTHORIZED
                if decision.authorized
                else ConfirmationAuthorization.DENIED
            )
            if not decision.authorized:
                self._records[payload.run_id] = replace(
                    record,
                    interaction_events=(*record.interaction_events, event),
                )
                self._remember_event(event, payload.run_id)
                return SubmissionResult(
                    event_id=event.event_id,
                    run_id=payload.run_id,
                    accepted=True,
                    scheduled=False,
                    resumed=False,
                    confirmation_authorization=authorization,
                    current_status=record.state.status,
                )

        resumed_state = record.state.transition(HubRunStatus.QUEUED)
        updated = replace(
            record,
            state=resumed_state,
            trigger_event=event,
            interaction_events=(*record.interaction_events, event),
            queue_sequence=self._allocate_queue_sequence(),
            execution_lease_id=None,
            execution_generation=None,
        )
        self._records[payload.run_id] = updated
        self._remember_event(event, payload.run_id)
        return SubmissionResult(
            event_id=event.event_id,
            run_id=payload.run_id,
            accepted=True,
            scheduled=True,
            resumed=True,
            confirmation_authorization=authorization,
            current_status=resumed_state.status,
        )

    def _remember_event(self, event: InboundEvent, run_id: RunId) -> None:
        self._events_by_id[event.event_id] = event
        self._run_by_deduplication_key[event.deduplication_key] = run_id

    def _allocate_queue_sequence(self) -> int:
        value = self._next_queue_sequence
        self._next_queue_sequence += 1
        return value

    @staticmethod
    def _validate_execution_lease(
        record: RunRecord,
        generation: int | None,
        lease_id: str | None,
    ) -> None:
        if generation is None and lease_id is None:
            return
        if (
            generation is None
            or lease_id is None
            or record.execution_generation != generation
            or record.execution_lease_id != lease_id
        ):
            raise HubRuntimeError(
                HUB_INVALID_TRANSITION,
                "Run execution lease is stale.",
                retryable=True,
            )
