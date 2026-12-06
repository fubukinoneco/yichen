from __future__ import annotations

from enum import StrEnum
from typing import Literal, Protocol, Self

from pydantic import Field, field_validator, model_validator

from .contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    ConsultationDeadlinePolicy,
    ConsultationReply,
    ConsultationRequest,
    InternalBeichenOriginEnvelope,
    JsonValue,
    TaskLifecycleState,
    TaskOriginKind,
    TaskPhase,
    WorkbenchV2Contract,
    canonical_sha256,
)
from .leases import LeaseFence
from .lifecycle import (
    ConsultationDeliveryEffectStartRequest,
    ConsultationObligationEvidence,
    DomainEventView,
    EffectStartFencePort,
    EffectStartReceipt,
    EffectStartVerificationContext,
    LifecycleView,
    PerTaskMutationProposal,
)
from .planning import (
    B05_AUTHORITY_REF,
    B05ConflictError,
    B05CorruptionError,
    B05DomainReader,
    B05DormantError,
    B05EventCodec,
    B05FencedWriter,
    B05FoldState,
    B05ProposalError,
    CrossDomainObligationGate,
    PROPOSAL_APPLIED_EVENT,
    ProposalApplicationKind,
    ProposalApplicationRequest,
    ProposalAppliedEventData,
    proposal_applied_body,
    basis_from_view,
    latest_plan_revision,
    open_step_plan_item_id,
    advance_fold_for_fact,
)


CONSULTATION_PREPARED_EVENT = "b05.consultation.prepared"
CONSULTATION_OUTBOX_EVENT = "b05.consultation.outbox"
CONSULTATION_RESOLUTION_EVENT = "b05.consultation.resolution"
CONSULTATION_ABORTED_EVENT = "b05.consultation.aborted"
CONSULTATION_OBLIGATION_AUTHORITY_REF = "b05.consultation-obligations"
CONSULTATION_DELIVERY_AUTHORITY_REF = "b05.main-agent.consultation-delivery"


class ConsultationDraft(WorkbenchV2Contract):
    """Untrusted model proposal with no authority, fence, identity, or clock facts."""

    schema_version: Literal["1.0"] = "1.0"
    question: str = Field(min_length=1, max_length=16_384)
    blocking_reason: str = Field(min_length=1, max_length=16_384)
    known_facts: tuple[str, ...] = Field(default=(), max_length=256)
    attempted_evidence: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    requested_answer_schema: dict[str, JsonValue]

    @field_validator("question", "blocking_reason")
    @classmethod
    def validate_text(cls, value: str) -> str:
        if value != value.strip() or not value:
            raise ValueError("consultation proposal text must be non-blank and trimmed")
        return value

    @field_validator("known_facts")
    @classmethod
    def validate_known_facts(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if any(item != item.strip() or not item for item in value):
            raise ValueError("known facts must be non-blank and trimmed")
        return value


class ConsultationDeadlineDecision(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    reply_window_ms: int = Field(ge=1)
    on_timeout: Literal["block_with_evidence", "fail_with_evidence"]
    default_resolution_summary: str = Field(min_length=1, max_length=8_192)
    policy_ref: str = Field(min_length=1, max_length=192)


class ConsultationPolicyPort(Protocol):
    def decide_deadline(
        self, *, execution_id: str, draft: ConsultationDraft
    ) -> ConsultationDeadlineDecision: ...


class ConsultationCheckpointMaterial(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    source_authority: str = Field(min_length=1, max_length=192)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    budget_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    context_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    child_barrier_closed: Literal[True]
    in_flight_tool_attempts: Literal[0]
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)


class ConsultationCheckpointPort(Protocol):
    """B06/B07/B08/B09/B14-B17 checkpoint projection, not a scheduler."""

    def freeze_checkpoint(
        self,
        *,
        execution_id: str,
        plan_revision_id: str,
        generation: int,
        source_step_id: str | None,
    ) -> ConsultationCheckpointMaterial: ...


class ConsultationCheckpointSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    request_id: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    source_authority: str = Field(min_length=1, max_length=192)
    source_sequence: int = Field(ge=1)
    observed_at_unix_ms: int = Field(ge=0)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    budget_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    context_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    child_barrier_closed: Literal[True]
    in_flight_tool_attempts: Literal[0]
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    checkpoint_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_digest(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"checkpoint_sha256"})
        if canonical_sha256(unsigned) != self.checkpoint_sha256:
            raise ValueError("consultation checkpoint digest does not match")
        return self


class ConsultationPreparedEventData(WorkbenchV2Contract):
    request: ConsultationRequest
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    draft_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    checkpoint: ConsultationCheckpointSnapshot

    @model_validator(mode="after")
    def validate_request(self) -> Self:
        if canonical_sha256(self.request) != self.request_sha256:
            raise ValueError("consultation request digest does not match")
        if self.request.request_id != self.checkpoint.request_id:
            raise ValueError("consultation checkpoint belongs to another request")
        return self


class ConsultationOutboxState(StrEnum):
    PENDING = "pending"
    CLAIMED = "claimed"
    SUPPRESSED = "suppressed"


class ConsultationOutboxRecord(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    outbox_id: str = Field(min_length=1, max_length=192)
    request_id: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    state: ConsultationOutboxState
    suppression_reason: str | None = Field(default=None, min_length=1, max_length=192)

    @model_validator(mode="after")
    def validate_state(self) -> Self:
        if (self.state is ConsultationOutboxState.SUPPRESSED) != (
            self.suppression_reason is not None
        ):
            raise ValueError("outbox suppression state and reason conflict")
        return self


class ConsultationOutboxEventData(WorkbenchV2Contract):
    record: ConsultationOutboxRecord


class ConsultationPreparationState(StrEnum):
    PREPARED = "prepared"
    WAITING_COMMITTED = "waiting_committed"
    ABORTED = "aborted"
    RESOLVED_OR_SUPPRESSED = "resolved_or_suppressed"


class ConsultationAbortedEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    request_id: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    reason_code: str = Field(min_length=1, max_length=192)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class ConsultationPrepareResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    request: ConsultationRequest
    state: ConsultationPreparationState
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class BeichenReplyAuthenticator(Protocol):
    """Only this injected boundary may turn an opaque transport value into a reply."""

    def authenticate_reply(self, received: object) -> ConsultationReply: ...


class ConsultationLifecyclePort(Protocol):
    def enter_waiting(
        self,
        request: ConsultationRequest,
        *,
        expected_head_transaction_sha256: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        obligation_authority_ref: str,
        command_id: str,
    ) -> LifecycleView: ...

    def requeue_from_reply(
        self, reply: ConsultationReply, *, command_id: str
    ) -> LifecycleView: ...

    def expire_consultation(
        self,
        execution_id: str,
        *,
        request_id: str,
        generation: int,
        command_id: str,
    ) -> LifecycleView: ...


class ConsultationResolutionKind(StrEnum):
    REPLY = "reply"
    TIMEOUT_BLOCK = "timeout_block"
    TIMEOUT_FAIL = "timeout_fail"
    CANCELLED = "cancelled"


class ConsultationResolutionEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    request_id: str
    execution_id: str
    request_generation: int = Field(ge=1)
    resumed_generation: int = Field(ge=1)
    kind: ConsultationResolutionKind
    scoped_resolution_summary: str = Field(min_length=1, max_length=8_192)
    answer_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    b04_resolution_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


def _stable_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}-{canonical_sha256([str(item) for item in parts])[:48]}"


def _delivery_receipt(
    view: LifecycleView,
    *,
    outbox_id: str,
) -> EffectStartReceipt | None:
    collisions = tuple(
        item
        for item in view.effect_start_receipts
        if item.idempotency_key == outbox_id
    )
    if not collisions:
        return None
    if len(collisions) != 1:
        raise B05CorruptionError("consultation outbox has multiple protected receipts")
    receipt = collisions[0]
    if (
        receipt.authority_ref != CONSULTATION_DELIVERY_AUTHORITY_REF
        or receipt.kind != "consultation_delivery"
        or receipt.task_execution_id != view.execution_id
    ):
        raise B05CorruptionError("consultation outbox is bound to a foreign receipt")
    return receipt


def _prepared_consultations(
    state: B05FoldState,
) -> tuple[ConsultationPreparedEventData, ...]:
    return tuple(
        item.body
        for item in state.decoded_events
        if isinstance(item.body, ConsultationPreparedEventData)
    )


def _resolved_request_ids(state: B05FoldState) -> frozenset[str]:
    return frozenset(
        item.body.request_id
        for item in state.decoded_events
        if isinstance(item.body, ConsultationResolutionEventData)
    )


def _aborted_request_ids(state: B05FoldState) -> frozenset[str]:
    return frozenset(
        item.body.request_id
        for item in state.decoded_events
        if isinstance(item.body, ConsultationAbortedEventData)
    )


def consultation_preparation_state(
    state: B05FoldState,
    view: LifecycleView,
    *,
    request_id: str,
) -> ConsultationPreparationState:
    if request_id in _aborted_request_ids(state):
        return ConsultationPreparationState.ABORTED
    if request_id in _resolved_request_ids(state):
        return ConsultationPreparationState.RESOLVED_OR_SUPPRESSED
    prepared = tuple(
        item for item in _prepared_consultations(state) if item.request.request_id == request_id
    )
    if len(prepared) != 1:
        raise B05CorruptionError("consultation preparation is missing or ambiguous")
    request = prepared[0].request
    resolved_by_b04 = (
        view.latest_consultation_reply is not None
        and view.latest_consultation_reply.request_id == request_id
    ) or (
        view.latest_consultation_timeout is not None
        and view.latest_consultation_timeout.request_id == request_id
    )
    if resolved_by_b04 or (
        view.cancel_intent_recorded and view.open_consultation is None
    ):
        return ConsultationPreparationState.RESOLVED_OR_SUPPRESSED
    if (
        view.task_execution.lifecycle_state is TaskLifecycleState.WAITING_FOR_BEICHEN
        and view.open_consultation == request
        and view.generation == request.generation_fence
    ):
        return ConsultationPreparationState.WAITING_COMMITTED
    return ConsultationPreparationState.PREPARED


def open_consultation_facts(
    state: B05FoldState,
    view: LifecycleView,
) -> tuple[ConsultationPreparedEventData, ...]:
    return tuple(
        item
        for item in _prepared_consultations(state)
        if consultation_preparation_state(
            state, view, request_id=item.request.request_id
        )
        in {
            ConsultationPreparationState.PREPARED,
            ConsultationPreparationState.WAITING_COMMITTED,
        }
    )


def unresolved_consultation_facts(
    state: B05FoldState,
    view: LifecycleView,
) -> tuple[ConsultationPreparedEventData, ...]:
    closed = _resolved_request_ids(state) | _aborted_request_ids(state)
    unresolved: list[ConsultationPreparedEventData] = []
    for item in _prepared_consultations(state):
        request_id = item.request.request_id
        if request_id in closed:
            continue
        derived = consultation_preparation_state(state, view, request_id=request_id)
        resumable_resolution = (
            view.task_execution.lifecycle_state is TaskLifecycleState.ACTIVE
            and (
                (
                    view.latest_consultation_reply is not None
                    and view.latest_consultation_reply.request_id == request_id
                )
                or (
                    view.latest_consultation_timeout is not None
                    and view.latest_consultation_timeout.request_id == request_id
                    and view.latest_consultation_timeout.on_timeout
                    == "block_with_evidence"
                )
            )
        )
        if derived in {
            ConsultationPreparationState.PREPARED,
            ConsultationPreparationState.WAITING_COMMITTED,
        } or resumable_resolution:
            unresolved.append(item)
    return tuple(unresolved)


class ConsultationCrossDomainGate(CrossDomainObligationGate):
    """Blocks controller work while a durable consultation obligation is unresolved."""

    def __init__(
        self,
        *,
        reader: B05DomainReader | None,
        codec: B05EventCodec | None,
    ) -> None:
        self._reader = reader
        self._codec = codec

    def assert_clear(self, execution_id: str, *, operation: str) -> None:
        if self._reader is None or self._codec is None:
            raise B05DormantError(
                "consultation cross-domain obligation gate is not composed"
            )
        state = self._codec.read_fold(self._reader, execution_id)
        view = self._reader.read_lifecycle_view(execution_id)
        if unresolved_consultation_facts(state, view):
            raise B05ConflictError(
                f"unresolved consultation blocks controller operation: {operation}"
            )


def effective_consultation_outbox_state(
    state: B05FoldState,
    view: LifecycleView,
    *,
    request_id: str,
) -> ConsultationOutboxState:
    record = _outbox_for(state, request_id)
    if record is None:
        raise B05CorruptionError("consultation has no durable outbox record")
    derived = consultation_preparation_state(state, view, request_id=request_id)
    if derived in {
        ConsultationPreparationState.ABORTED,
        ConsultationPreparationState.RESOLVED_OR_SUPPRESSED,
    }:
        return ConsultationOutboxState.SUPPRESSED
    if _delivery_receipt(view, outbox_id=record.outbox_id) is not None:
        return ConsultationOutboxState.CLAIMED
    return record.state


def _outbox_for(
    state: B05FoldState, request_id: str
) -> ConsultationOutboxRecord | None:
    matches = [
        item.body.record
        for item in state.decoded_events
        if isinstance(item.body, ConsultationOutboxEventData)
        and item.body.record.request_id == request_id
    ]
    return matches[-1] if matches else None


def _pending_outbox_for(
    state: B05FoldState, request_id: str
) -> ConsultationOutboxRecord | None:
    matches = tuple(
        item.body.record
        for item in state.decoded_events
        if isinstance(item.body, ConsultationOutboxEventData)
        and item.body.record.request_id == request_id
        and item.body.record.state is ConsultationOutboxState.PENDING
    )
    if len(matches) > 1:
        raise B05CorruptionError("consultation has multiple pending outbox identities")
    return matches[0] if matches else None


class ConsultationObligationVerifier:
    """B04 composition callback rooted in the durable B05 prepared checkpoint."""

    def __init__(
        self,
        *,
        reader: B05DomainReader | None,
        codec: B05EventCodec | None,
        authority_ref: str = CONSULTATION_OBLIGATION_AUTHORITY_REF,
    ) -> None:
        self._reader = reader
        self._codec = codec
        self._authority_ref = authority_ref

    def __call__(
        self, request: ConsultationRequest, view: LifecycleView
    ) -> ConsultationObligationEvidence | None:
        if self._reader is None or self._codec is None:
            return None
        try:
            state = self._codec.read_fold(self._reader, request.task_execution_id)
        except (B05ConflictError, B05CorruptionError, ValueError):
            return None
        matches = tuple(
            item
            for item in _prepared_consultations(state)
            if item.request == request
        )
        if (
            len(matches) != 1
            or request.request_id in _aborted_request_ids(state)
            or open_step_plan_item_id(state) is not None
        ):
            return None
        checkpoint = matches[0].checkpoint
        try:
            plan = latest_plan_revision(state)
        except (B05ConflictError, B05CorruptionError):
            return None
        if (
            checkpoint.source_authority != self._authority_ref
            or checkpoint.generation != view.generation
            or checkpoint.source_sequence != view.head_sequence
            or checkpoint.plan_revision_id != plan.plan_revision_id
            or checkpoint.plan_sha256 != canonical_sha256(plan)
            or checkpoint.observed_at_unix_ms < view.task_execution.updated_at_unix_ms
            or not checkpoint.child_barrier_closed
            or checkpoint.in_flight_tool_attempts != 0
        ):
            return None
        return ConsultationObligationEvidence.create(
            request_id=request.request_id,
            task_execution_id=request.task_execution_id,
            generation=request.generation_fence,
            source_authority=self._authority_ref,
            source_sequence=checkpoint.source_sequence,
            observed_at_unix_ms=checkpoint.observed_at_unix_ms,
        )


class ConsultationDeliveryIntentVerifier:
    """Authorize delivery only from the same-head durable request and outbox."""

    def __init__(self, *, codec: B05EventCodec) -> None:
        self._codec = codec

    @property
    def domain_event_types(self) -> tuple[str, ...]:
        return self._codec.event_types

    def __call__(
        self,
        request: ConsultationDeliveryEffectStartRequest,
        context: EffectStartVerificationContext,
    ) -> bool:
        try:
            view = context.lifecycle_view
            if (
                request.kind != "consultation_delivery"
                or request.task_execution_id != view.execution_id
                or request.task_execution_id != context.domain_events.execution_id
                or request.expected_head_sequence != context.head_sequence
                or request.expected_head_transaction_sha256
                != context.head_transaction_sha256
                or request.expected_generation != context.generation
                or view.task_execution.lifecycle_state
                is not TaskLifecycleState.WAITING_FOR_BEICHEN
                or view.open_consultation is None
                or view.open_consultation.request_id != request.request_id
                or view.open_consultation.generation_fence
                != request.expected_generation
                or view.open_consultation.deadline_policy.reply_deadline_unix_ms
                != request.reply_deadline_unix_ms
            ):
                return False
            b05_events = tuple(
                item
                for item in context.domain_events.events
                if item.event_type.startswith("b05.")
            )
            state = self._codec.fold(
                DomainEventView(
                    execution_id=context.domain_events.execution_id,
                    head_sequence=context.domain_events.head_sequence,
                    head_transaction_sha256=(
                        context.domain_events.head_transaction_sha256
                    ),
                    generation=context.domain_events.generation,
                    events=b05_events,
                )
            )
            prepared = tuple(
                item
                for item in _prepared_consultations(state)
                if item.request.request_id == request.request_id
            )
            if len(prepared) != 1 or prepared[0].request != view.open_consultation:
                return False
            outbox = _outbox_for(state, request.request_id)
            return bool(
                outbox is not None
                and outbox.state is ConsultationOutboxState.PENDING
                and outbox.outbox_id == request.outbox_ref
                and outbox.execution_id == view.execution_id
                and outbox.generation == request.expected_generation
                and outbox.request_sha256 == prepared[0].request_sha256
                and request.outbox_sha256 == canonical_sha256(outbox)
                and request.artifact_refs
                == prepared[0].request.attempted_evidence
                and request.request_id not in _aborted_request_ids(state)
                and request.request_id not in _resolved_request_ids(state)
            )
        except (TypeError, ValueError, B05ConflictError, B05CorruptionError):
            return False


class ConsultationController:
    def __init__(
        self,
        *,
        domain_reader: B05DomainReader | None,
        writer: B05FencedWriter | None,
        codec: B05EventCodec | None,
        lifecycle: ConsultationLifecyclePort | None,
        checkpoint_port: ConsultationCheckpointPort | None,
        policy_port: ConsultationPolicyPort | None,
        effect_start_port: EffectStartFencePort | None,
        reply_authenticator: BeichenReplyAuthenticator | None,
        authority_ref: str = B05_AUTHORITY_REF,
        obligation_authority_ref: str = CONSULTATION_OBLIGATION_AUTHORITY_REF,
    ) -> None:
        self._reader = domain_reader
        self._writer = writer
        self._codec = codec
        self._lifecycle = lifecycle
        self._checkpoint = checkpoint_port
        self._policy = policy_port
        self._effect_start = effect_start_port
        self._authenticator = reply_authenticator
        self._authority_ref = authority_ref
        self._obligation_authority_ref = obligation_authority_ref

    def _core(
        self,
    ) -> tuple[
        B05DomainReader,
        B05FencedWriter,
        B05EventCodec,
        ConsultationLifecyclePort,
    ]:
        if (
            self._reader is None
            or self._writer is None
            or self._codec is None
            or self._lifecycle is None
        ):
            raise B05DormantError("B05 consultation lifecycle adapters are not composed")
        return self._reader, self._writer, self._codec, self._lifecycle

    def _abort_preparation(
        self,
        *,
        prepared: ConsultationPreparedEventData,
        outbox: ConsultationOutboxRecord,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        parent_command_id: str,
        occurred_at_unix_ms: int,
        reason_code: str,
    ) -> ConsultationPrepareResult:
        reader, writer, codec, _lifecycle = self._core()
        execution_id = prepared.request.task_execution_id
        state = codec.read_fold(reader, execution_id)
        view = reader.read_lifecycle_view(execution_id)
        derived = consultation_preparation_state(
            state, view, request_id=prepared.request.request_id
        )
        if derived is ConsultationPreparationState.WAITING_COMMITTED:
            return ConsultationPrepareResult(
                request=prepared.request,
                state=derived,
                b04_head_transaction_sha256=view.head_transaction_sha256,
            )
        if derived is ConsultationPreparationState.RESOLVED_OR_SUPPRESSED:
            return ConsultationPrepareResult(
                request=prepared.request,
                state=derived,
                b04_head_transaction_sha256=view.head_transaction_sha256,
            )
        if prepared.request.request_id not in _aborted_request_ids(state):
            if view.task_execution.lifecycle_state is TaskLifecycleState.ACTIVE:
                abort_command = _stable_ref(
                    "command", parent_command_id, "abort-consultation"
                )
                semantic = canonical_sha256(
                    {
                        "operation": "abort_consultation",
                        "request_id": prepared.request.request_id,
                        "reason_code": reason_code,
                    }
                )
                abort_body = ConsultationAbortedEventData(
                    request_id=prepared.request.request_id,
                    execution_id=execution_id,
                    generation=view.generation,
                    reason_code=reason_code,
                    b04_head_transaction_sha256=view.head_transaction_sha256,
                )
                suppressed = outbox.model_copy(
                    update={
                        "state": ConsultationOutboxState.SUPPRESSED,
                        "suppression_reason": reason_code,
                    }
                )
                current_fence = lease_fence.model_copy(
                    update={"ledger_sequence": view.head_sequence}
                )
                basis = basis_from_view(view, current_fence)
                abort_fact = codec.make_fact(
                    event_type=CONSULTATION_ABORTED_EVENT,
                    body=abort_body,
                    command_id=abort_command,
                    command_payload_sha256=semantic,
                    basis=basis,
                    previous_state=state,
                )
                outbox_state = advance_fold_for_fact(
                    state, abort_fact, generation=view.generation
                )
                outbox_fact = codec.make_fact(
                    event_type=CONSULTATION_OUTBOX_EVENT,
                    body=ConsultationOutboxEventData(record=suppressed),
                    command_id=abort_command,
                    command_payload_sha256=semantic,
                    basis=basis,
                    previous_state=outbox_state,
                )
                view = writer.apply_fenced_domain_mutation(
                    execution_id,
                    expected_head_transaction_sha256=view.head_transaction_sha256,
                    lease_fence=current_fence,
                    lease_owner_ref=lease_owner_ref,
                    command_id=abort_command,
                    proposal=PerTaskMutationProposal(
                        authority_ref=self._authority_ref,
                        operation="b05.consultation.abort",
                        task_phase=TaskPhase.REVIEWING,
                        facts=(abort_fact, outbox_fact),
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    ),
                    observed_wall_clock_unix_ms=occurred_at_unix_ms,
                )
            else:
                return ConsultationPrepareResult(
                    request=prepared.request,
                    state=ConsultationPreparationState.PREPARED,
                    b04_head_transaction_sha256=view.head_transaction_sha256,
                )
        return ConsultationPrepareResult(
            request=prepared.request,
            state=ConsultationPreparationState.ABORTED,
            b04_head_transaction_sha256=view.head_transaction_sha256,
        )

    def recover_prepared_consultation(
        self,
        execution_id: str,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> ConsultationPrepareResult | None:
        """Recover the unique durable PREPARED checkpoint before any new work."""

        reader, _writer, codec, lifecycle = self._core()
        state = codec.read_fold(reader, execution_id)
        view = reader.read_lifecycle_view(execution_id)
        candidates = tuple(
            item
            for item in _prepared_consultations(state)
            if consultation_preparation_state(
                state, view, request_id=item.request.request_id
            )
            in {
                ConsultationPreparationState.PREPARED,
                ConsultationPreparationState.WAITING_COMMITTED,
            }
        )
        if not candidates:
            return None
        if len(candidates) != 1:
            raise B05CorruptionError(
                "TaskExecution has multiple unresolved consultation preparations"
            )
        prepared = candidates[0]
        derived = consultation_preparation_state(
            state, view, request_id=prepared.request.request_id
        )
        if derived is ConsultationPreparationState.WAITING_COMMITTED:
            return ConsultationPrepareResult(
                request=prepared.request,
                state=derived,
                b04_head_transaction_sha256=view.head_transaction_sha256,
            )
        outbox = _outbox_for(state, prepared.request.request_id)
        if outbox is None:
            raise B05CorruptionError("prepared consultation lacks its durable outbox")
        prepared_events = tuple(
            item
            for item in state.decoded_events
            if isinstance(item.body, ConsultationPreparedEventData)
            and item.body.request.request_id == prepared.request.request_id
        )
        if len(prepared_events) != 1:
            raise B05CorruptionError("consultation preparation lineage is ambiguous")
        prepared_basis = prepared_events[0].envelope.basis
        original_command_id = prepared_events[0].envelope.command_id
        session = view.current_session
        current_fence = lease_fence.model_copy(
            update={"ledger_sequence": view.head_sequence}
        )
        current_authority = bool(
            view.task_execution.lifecycle_state is TaskLifecycleState.ACTIVE
            and not view.cancel_intent_recorded
            and session is not None
            and lease_fence.task_execution_id == execution_id
            and lease_fence.generation == view.generation
            and lease_fence.session_id == session.session_id
            and lease_fence.lease_id == session.lease_id
            and lease_fence.lease_owner_ref == lease_owner_ref
            and session.lease_owner_ref == lease_owner_ref
            and occurred_at_unix_ms < lease_fence.lease_deadline_unix_ms
        )
        same_preparation_authority = bool(
            current_authority
            and view.generation == prepared.request.generation_fence
            and prepared_basis.generation == view.generation
            and prepared_basis.session_id == lease_fence.session_id
            and prepared_basis.lease_id == lease_fence.lease_id
            and occurred_at_unix_ms
            < prepared.request.deadline_policy.reply_deadline_unix_ms
        )
        if not same_preparation_authority:
            if current_authority:
                if view.generation != prepared.request.generation_fence:
                    reason = "generation-changed-before-wait"
                elif (
                    prepared_basis.session_id != lease_fence.session_id
                    or prepared_basis.lease_id != lease_fence.lease_id
                ):
                    reason = "lease-changed-before-wait"
                elif occurred_at_unix_ms >= (
                    prepared.request.deadline_policy.reply_deadline_unix_ms
                ):
                    reason = "deadline-elapsed-before-wait"
                else:
                    reason = "authority-changed-before-wait"
                return self._abort_preparation(
                    prepared=prepared,
                    outbox=outbox,
                    lease_fence=current_fence,
                    lease_owner_ref=lease_owner_ref,
                    parent_command_id=command_id,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                    reason_code=reason,
                )
            return ConsultationPrepareResult(
                request=prepared.request,
                state=ConsultationPreparationState.PREPARED,
                b04_head_transaction_sha256=view.head_transaction_sha256,
            )
        try:
            waiting = lifecycle.enter_waiting(
                prepared.request,
                expected_head_transaction_sha256=view.head_transaction_sha256,
                lease_fence=current_fence,
                lease_owner_ref=lease_owner_ref,
                obligation_authority_ref=self._obligation_authority_ref,
                command_id=_stable_ref(
                    "command", original_command_id, "enter-waiting"
                ),
            )
        except Exception:
            return self._abort_preparation(
                prepared=prepared,
                outbox=outbox,
                lease_fence=current_fence,
                lease_owner_ref=lease_owner_ref,
                parent_command_id=command_id,
                occurred_at_unix_ms=occurred_at_unix_ms,
                reason_code="enter-waiting-failed",
            )
        return ConsultationPrepareResult(
            request=prepared.request,
            state=ConsultationPreparationState.WAITING_COMMITTED,
            b04_head_transaction_sha256=waiting.head_transaction_sha256,
        )

    def prepare_and_wait(
        self,
        execution_id: str,
        draft: ConsultationDraft,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> ConsultationPrepareResult:
        return self._prepare_and_wait(
            execution_id,
            draft,
            application=None,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def apply_decoded_consultation(
        self,
        execution_id: str,
        draft: ConsultationDraft,
        *,
        application: ProposalApplicationRequest,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> ConsultationPrepareResult:
        return self._prepare_and_wait(
            execution_id,
            draft,
            application=application,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def _prepare_and_wait(
        self,
        execution_id: str,
        draft: ConsultationDraft,
        *,
        application: ProposalApplicationRequest | None,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> ConsultationPrepareResult:
        reader, writer, codec, lifecycle = self._core()
        if (
            self._checkpoint is None
            or self._policy is None
            or self._effect_start is None
        ):
            raise B05DormantError(
                "consultation checkpoint/policy/B04 effect-start adapter is required"
            )
        semantic = canonical_sha256(
            {
                "operation": "prepare_consultation",
                "execution_id": execution_id,
                "draft": draft.model_dump(mode="json"),
            }
        )
        state = codec.read_fold(reader, execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=CONSULTATION_PREPARED_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, ConsultationPreparedEventData)
            if application is not None:
                applied = codec.replay_body(
                    state,
                    command_id=command_id,
                    command_payload_sha256=semantic,
                    event_type=PROPOSAL_APPLIED_EVENT,
                )
                if not isinstance(applied, ProposalAppliedEventData):
                    raise B05CorruptionError(
                        "decoded consultation replay lacks its application receipt"
                    )
            outbox = _outbox_for(state, replay.request.request_id)
            if outbox is None:
                raise B05CorruptionError("consultation replay lacks its durable outbox")
            view = reader.read_lifecycle_view(execution_id)
            derived = consultation_preparation_state(
                state, view, request_id=replay.request.request_id
            )
            if derived is ConsultationPreparationState.ABORTED:
                return ConsultationPrepareResult(
                    request=replay.request,
                    state=derived,
                    b04_head_transaction_sha256=view.head_transaction_sha256,
                )
            if derived is ConsultationPreparationState.WAITING_COMMITTED:
                return ConsultationPrepareResult(
                    request=replay.request,
                    state=derived,
                    b04_head_transaction_sha256=view.head_transaction_sha256,
                )
            if derived is ConsultationPreparationState.RESOLVED_OR_SUPPRESSED:
                return ConsultationPrepareResult(
                    request=replay.request,
                    state=derived,
                    b04_head_transaction_sha256=view.head_transaction_sha256,
                )
            if (
                view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            ):
                return ConsultationPrepareResult(
                    request=replay.request,
                    state=ConsultationPreparationState.PREPARED,
                    b04_head_transaction_sha256=view.head_transaction_sha256,
                )
            if view.generation != replay.request.generation_fence:
                return self._abort_preparation(
                    prepared=replay,
                    outbox=outbox,
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    parent_command_id=command_id,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                    reason_code="generation-changed-before-wait",
                )
            resumed_fence = lease_fence.model_copy(
                update={"ledger_sequence": view.head_sequence}
            )
            try:
                waiting = lifecycle.enter_waiting(
                    replay.request,
                    expected_head_transaction_sha256=view.head_transaction_sha256,
                    lease_fence=resumed_fence,
                    lease_owner_ref=lease_owner_ref,
                    obligation_authority_ref=self._obligation_authority_ref,
                    command_id=_stable_ref("command", command_id, "enter-waiting"),
                )
            except Exception:
                return self._abort_preparation(
                    prepared=replay,
                    outbox=outbox,
                    lease_fence=resumed_fence,
                    lease_owner_ref=lease_owner_ref,
                    parent_command_id=command_id,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                    reason_code="enter-waiting-failed",
                )
            return ConsultationPrepareResult(
                request=replay.request,
                state=ConsultationPreparationState.WAITING_COMMITTED,
                b04_head_transaction_sha256=waiting.head_transaction_sha256,
            )
        if application is not None and (
            application.application_kind is not ProposalApplicationKind.CONSULTATION
            or application.proposal_sha256 != canonical_sha256(draft)
            or application.action_command_id != command_id
        ):
            raise B05CorruptionError(
                "decoded consultation application identity conflicts"
            )
        unresolved_preparations = tuple(
            item
            for item in _prepared_consultations(state)
            if item.request.request_id not in _resolved_request_ids(state)
            and item.request.request_id not in _aborted_request_ids(state)
        )
        if unresolved_preparations:
            raise B05ConflictError("TaskExecution already has a consultation preparation")
        if open_step_plan_item_id(state) is not None:
            raise B05ConflictError("an open Step blocks consultation checkpointing")
        plan = latest_plan_revision(state)
        view = reader.read_lifecycle_view(execution_id)
        task = view.task_execution
        if (
            task.lifecycle_state is not TaskLifecycleState.ACTIVE
            or task.origin.origin_kind is not TaskOriginKind.BEICHEN
            or not task.origin.beichen_consultation_allowed
            or task.current_plan_revision_id != plan.plan_revision_id
            or plan.generation_fence != view.generation
        ):
            raise B05ProposalError(
                "consultation is limited to an active authenticated Beichen-origin MainAgent"
            )
        decision = self._policy.decide_deadline(execution_id=execution_id, draft=draft)
        deadline = occurred_at_unix_ms + decision.reply_window_ms
        request_id = _stable_ref(
            "consultation", execution_id, task.generation, semantic, command_id
        )
        origin = InternalBeichenOriginEnvelope(
            envelope_kind="internal_beichen_origin",
            origin_kind=TaskOriginKind.BEICHEN,
            owner=task.owner,
            caller_ref=task.origin.caller_ref,
            authenticated=True,
            consultation_allowed=True,
            authentication_context_ref=task.origin.authentication_context_ref,
        )
        request = ConsultationRequest(
            schema_version="2.0",
            envelope_visibility="internal",
            request_id=request_id,
            task_execution_id=execution_id,
            origin=origin,
            requested_by=AgentExecutionOwner(
                task_execution_id=execution_id,
                identity=task.main_agent_identity,
            ),
            generation_fence=task.generation,
            question=draft.question,
            blocking_reason=draft.blocking_reason,
            known_facts=draft.known_facts,
            attempted_evidence=draft.attempted_evidence,
            requested_answer_schema=draft.requested_answer_schema,
            answer_schema_sha256=canonical_sha256(draft.requested_answer_schema),
            deadline_policy=ConsultationDeadlinePolicy(
                reply_deadline_unix_ms=deadline,
                on_timeout=decision.on_timeout,
                default_resolution_summary=decision.default_resolution_summary,
            ),
            child_barrier_closed=True,
            in_flight_tool_attempts=0,
            created_at_unix_ms=occurred_at_unix_ms,
        )
        request.validate_for_open(task_execution=task)
        material = self._checkpoint.freeze_checkpoint(
            execution_id=execution_id,
            plan_revision_id=plan.plan_revision_id,
            generation=task.generation,
            source_step_id=(
                application.source_step_id if application is not None else None
            ),
        )
        if (
            material.source_authority != self._obligation_authority_ref
            or material.plan_revision_id != plan.plan_revision_id
            or material.plan_sha256 != canonical_sha256(plan)
            or not material.child_barrier_closed
            or material.in_flight_tool_attempts != 0
        ):
            raise B05ConflictError("consultation checkpoint is not fully closed")
        checkpoint_unsigned = {
            "schema_version": "1.0",
            "request_id": request_id,
            "execution_id": execution_id,
            "generation": task.generation,
            "source_authority": material.source_authority,
            "source_sequence": view.head_sequence + 1,
            "observed_at_unix_ms": occurred_at_unix_ms,
            "plan_revision_id": material.plan_revision_id,
            "plan_sha256": material.plan_sha256,
            "budget_sha256": material.budget_sha256,
            "context_sha256": material.context_sha256,
            "child_barrier_closed": True,
            "in_flight_tool_attempts": 0,
            "artifact_refs": [
                item.model_dump(mode="json") for item in material.artifact_refs
            ],
        }
        checkpoint = ConsultationCheckpointSnapshot(
            request_id=request_id,
            execution_id=execution_id,
            generation=task.generation,
            source_authority=material.source_authority,
            source_sequence=view.head_sequence + 1,
            observed_at_unix_ms=occurred_at_unix_ms,
            plan_revision_id=material.plan_revision_id,
            plan_sha256=material.plan_sha256,
            budget_sha256=material.budget_sha256,
            context_sha256=material.context_sha256,
            child_barrier_closed=True,
            in_flight_tool_attempts=0,
            artifact_refs=material.artifact_refs,
            checkpoint_sha256=canonical_sha256(checkpoint_unsigned),
        )
        prepared = ConsultationPreparedEventData(
            request=request,
            request_sha256=canonical_sha256(request),
            draft_sha256=canonical_sha256(draft),
            checkpoint=checkpoint,
        )
        outbox = ConsultationOutboxRecord(
            outbox_id=_stable_ref("consultation-outbox", request_id),
            request_id=request_id,
            execution_id=execution_id,
            generation=task.generation,
            request_sha256=canonical_sha256(request),
            state=ConsultationOutboxState.PENDING,
        )
        prepared_fact = codec.make_fact(
            event_type=CONSULTATION_PREPARED_EVENT,
            body=prepared,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
            artifact_refs=material.artifact_refs,
        )
        intermediate = B05FoldState(
            execution_id=state.execution_id,
            aggregate_revision=state.aggregate_revision + 1,
            head_event_sha256=prepared_fact.payload["event_sha256"],
            main_agent_owner_sha256=prepared_fact.payload["basis"][
                "main_agent_owner_sha256"
            ],
            generation=task.generation,
            decoded_events=state.decoded_events,
        )
        outbox_fact = codec.make_fact(
            event_type=CONSULTATION_OUTBOX_EVENT,
            body=ConsultationOutboxEventData(record=outbox),
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=intermediate,
        )
        facts = (prepared_fact, outbox_fact)
        if application is not None:
            application_state = advance_fold_for_fact(
                intermediate, outbox_fact, generation=view.generation
            )
            application_fact = codec.make_fact(
                event_type=PROPOSAL_APPLIED_EVENT,
                body=proposal_applied_body(
                    application,
                    result_sha256=canonical_sha256(prepared),
                ),
                command_id=command_id,
                command_payload_sha256=semantic,
                basis=basis_from_view(view, lease_fence),
                previous_state=application_state,
            )
            facts = (prepared_fact, outbox_fact, application_fact)
        committed = writer.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation="b05.consultation.prepare",
                task_phase=TaskPhase.REVIEWING,
                facts=facts,
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )
        waiting_fence = lease_fence.model_copy(
            update={"ledger_sequence": committed.head_sequence}
        )
        try:
            waiting = lifecycle.enter_waiting(
                request,
                expected_head_transaction_sha256=committed.head_transaction_sha256,
                lease_fence=waiting_fence,
                lease_owner_ref=lease_owner_ref,
                obligation_authority_ref=self._obligation_authority_ref,
                command_id=_stable_ref("command", command_id, "enter-waiting"),
            )
        except Exception:
            return self._abort_preparation(
                prepared=prepared,
                outbox=outbox,
                lease_fence=waiting_fence,
                lease_owner_ref=lease_owner_ref,
                parent_command_id=command_id,
                occurred_at_unix_ms=occurred_at_unix_ms,
                reason_code="enter-waiting-failed",
            )
        return ConsultationPrepareResult(
            request=request,
            state=ConsultationPreparationState.WAITING_COMMITTED,
            b04_head_transaction_sha256=waiting.head_transaction_sha256,
        )

    def dispatch_pending(
        self, execution_id: str, *, request_id: str
    ) -> EffectStartReceipt | None:
        reader, _writer, codec, _lifecycle = self._core()
        if self._effect_start is None:
            raise B05DormantError(
                "B04 consultation effect-start adapter is not composed"
            )
        state = codec.read_fold(reader, execution_id)
        outbox = _pending_outbox_for(state, request_id)
        if outbox is None:
            raise B05ConflictError("consultation has no durable pending outbox identity")
        prepared = tuple(
            item
            for item in _prepared_consultations(state)
            if item.request.request_id == request_id
        )
        if len(prepared) != 1:
            raise B05CorruptionError("consultation outbox request is missing or ambiguous")
        view = reader.read_lifecycle_view(execution_id)
        request = prepared[0].request
        receipt = _delivery_receipt(view, outbox_id=outbox.outbox_id)
        if receipt is None:
            open_authorizations = tuple(
                item
                for item in view.open_effect_start_authorizations
                if item.authority_ref == CONSULTATION_DELIVERY_AUTHORITY_REF
                and item.kind == "consultation_delivery"
                and item.idempotency_key == outbox.outbox_id
            )
            if len(open_authorizations) > 1:
                raise B05CorruptionError(
                    "consultation delivery has multiple open authorizations"
                )
            if open_authorizations:
                start = open_authorizations[0].request
                if (
                    not isinstance(start, ConsultationDeliveryEffectStartRequest)
                    or start.task_execution_id != execution_id
                    or start.request_id != request.request_id
                    or start.outbox_ref != outbox.outbox_id
                    or start.outbox_sha256 != canonical_sha256(outbox)
                    or start.reply_deadline_unix_ms
                    != request.deadline_policy.reply_deadline_unix_ms
                    or start.artifact_refs != request.attempted_evidence
                ):
                    raise B05CorruptionError(
                        "open consultation delivery authorization is foreign"
                    )
            else:
                if consultation_preparation_state(
                    state, view, request_id=request_id
                ) is not ConsultationPreparationState.WAITING_COMMITTED:
                    return None
                start = ConsultationDeliveryEffectStartRequest(
                    authority_ref=CONSULTATION_DELIVERY_AUTHORITY_REF,
                    task_execution_id=execution_id,
                    command_id=_stable_ref(
                        "consultation-delivery-start", execution_id, outbox.outbox_id
                    ),
                    idempotency_key=outbox.outbox_id,
                    expected_head_sequence=view.head_sequence,
                    expected_head_transaction_sha256=view.head_transaction_sha256,
                    expected_generation=view.generation,
                    request_id=request.request_id,
                    outbox_ref=outbox.outbox_id,
                    outbox_sha256=canonical_sha256(outbox),
                    reply_deadline_unix_ms=(
                        request.deadline_policy.reply_deadline_unix_ms
                    ),
                    artifact_refs=request.attempted_evidence,
                )
            receipt = self._effect_start.start_if_current(start)
            refreshed = reader.read_lifecycle_view(execution_id)
            if (
                receipt.authority_ref != start.authority_ref
                or receipt.kind != "consultation_delivery"
                or receipt.task_execution_id != execution_id
                or receipt.idempotency_key != outbox.outbox_id
                or receipt.request_sha256 != canonical_sha256(start)
                or receipt.authorized_sequence != start.expected_head_sequence + 1
                or receipt.authorized_generation != start.expected_generation
                or receipt.committed_sequence <= receipt.authorized_sequence
                or receipt.resulting_generation > refreshed.generation
                or receipt.committed_sequence > refreshed.head_sequence
                or not any(item == receipt for item in refreshed.effect_start_receipts)
            ):
                raise B05CorruptionError(
                    "consultation delivery effect-start receipt is foreign"
                )
        return receipt

    def accept_authenticated_reply(
        self, received: object, *, command_id: str
    ) -> LifecycleView:
        reader, _writer, codec, lifecycle = self._core()
        if self._authenticator is None:
            raise B05DormantError("Beichen reply authenticator is not composed")
        reply = self._authenticator.authenticate_reply(received)
        result = lifecycle.requeue_from_reply(reply, command_id=command_id)
        state = codec.read_fold(reader, reply.task_execution_id)
        outbox = _outbox_for(state, reply.request_id)
        prepared = tuple(
            item
            for item in _prepared_consultations(state)
            if item.request.request_id == reply.request_id
        )
        if outbox is None or len(prepared) != 1:
            raise B05CorruptionError("accepted reply lacks its B05 outbox lineage")
        return result

    def expire_due(
        self,
        execution_id: str,
        *,
        request_id: str,
        generation: int,
        command_id: str,
    ) -> LifecycleView:
        reader, _writer, codec, lifecycle = self._core()
        result = lifecycle.expire_consultation(
            execution_id,
            request_id=request_id,
            generation=generation,
            command_id=command_id,
        )
        state = codec.read_fold(reader, execution_id)
        outbox = _outbox_for(state, request_id)
        prepared = tuple(
            item
            for item in _prepared_consultations(state)
            if item.request.request_id == request_id
        )
        if outbox is None or len(prepared) != 1:
            raise B05CorruptionError("timeout resolution lacks its B05 outbox lineage")
        return result

    def record_resolution_after_resume(
        self,
        execution_id: str,
        *,
        request_id: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> ConsultationResolutionEventData:
        reader, writer, codec, _lifecycle = self._core()
        semantic = canonical_sha256(
            {
                "operation": "consultation_resolution",
                "execution_id": execution_id,
                "request_id": request_id,
            }
        )
        state = codec.read_fold(reader, execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=CONSULTATION_RESOLUTION_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, ConsultationResolutionEventData)
            return replay
        prepared_matches = tuple(
            item
            for item in _prepared_consultations(state)
            if item.request.request_id == request_id
        )
        if len(prepared_matches) != 1:
            raise B05CorruptionError("consultation prepared fact is missing or ambiguous")
        prepared = prepared_matches[0]
        view = reader.read_lifecycle_view(execution_id)
        if view.open_consultation is not None:
            raise B05ConflictError("consultation remains open")
        reply = view.latest_consultation_reply
        timeout = view.latest_consultation_timeout
        if reply is not None and reply.request_id == request_id:
            kind = ConsultationResolutionKind.REPLY
            summary = reply.resolution_summary
            answer_sha = canonical_sha256(reply.answer)
            b04_sha = canonical_sha256(reply)
        elif timeout is not None and timeout.request_id == request_id:
            kind = (
                ConsultationResolutionKind.TIMEOUT_BLOCK
                if timeout.on_timeout == "block_with_evidence"
                else ConsultationResolutionKind.TIMEOUT_FAIL
            )
            summary = timeout.resolution_summary
            answer_sha = None
            b04_sha = canonical_sha256(timeout)
        elif view.cancel_intent_recorded:
            kind = ConsultationResolutionKind.CANCELLED
            summary = "The TaskExecution was cancelled while consultation was pending."
            answer_sha = None
            b04_sha = canonical_sha256(
                {
                    "execution_id": execution_id,
                    "request_id": request_id,
                    "cancel_intent_recorded": True,
                    "head": view.head_transaction_sha256,
                }
            )
        else:
            raise B05ConflictError("B04 has no winning reply/timeout resolution")
        body = ConsultationResolutionEventData(
            request_id=request_id,
            execution_id=execution_id,
            request_generation=prepared.request.generation_fence,
            resumed_generation=view.generation,
            kind=kind,
            scoped_resolution_summary=summary,
            answer_sha256=answer_sha,
            b04_resolution_sha256=b04_sha,
        )
        fact = codec.make_fact(
            event_type=CONSULTATION_RESOLUTION_EVENT,
            body=body,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
        )
        outbox = _outbox_for(state, request_id)
        if outbox is None:
            raise B05CorruptionError("consultation resolution lacks its outbox")
        suppressed = outbox.model_copy(
            update={
                "state": ConsultationOutboxState.SUPPRESSED,
                "suppression_reason": kind.value,
            }
        )
        outbox_state = advance_fold_for_fact(state, fact, generation=view.generation)
        outbox_fact = codec.make_fact(
            event_type=CONSULTATION_OUTBOX_EVENT,
            body=ConsultationOutboxEventData(record=suppressed),
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=outbox_state,
        )
        committed = writer.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation="b05.consultation.resolve",
                task_phase=TaskPhase.REVIEWING,
                facts=(fact, outbox_fact),
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )
        del committed
        return body


__all__ = [
    "BeichenReplyAuthenticator",
    "CONSULTATION_ABORTED_EVENT",
    "CONSULTATION_DELIVERY_AUTHORITY_REF",
    "CONSULTATION_OBLIGATION_AUTHORITY_REF",
    "CONSULTATION_OUTBOX_EVENT",
    "CONSULTATION_PREPARED_EVENT",
    "CONSULTATION_RESOLUTION_EVENT",
    "ConsultationCheckpointMaterial",
    "ConsultationCheckpointPort",
    "ConsultationCheckpointSnapshot",
    "ConsultationAbortedEventData",
    "ConsultationController",
    "ConsultationDeadlineDecision",
    "ConsultationDeliveryIntentVerifier",
    "ConsultationDraft",
    "ConsultationLifecyclePort",
    "ConsultationObligationVerifier",
    "ConsultationOutboxEventData",
    "ConsultationOutboxRecord",
    "ConsultationOutboxState",
    "ConsultationPolicyPort",
    "ConsultationPrepareResult",
    "ConsultationPreparationState",
    "ConsultationPreparedEventData",
    "ConsultationResolutionEventData",
    "ConsultationResolutionKind",
    "consultation_preparation_state",
    "effective_consultation_outbox_state",
    "open_consultation_facts",
    "unresolved_consultation_facts",
]
