from __future__ import annotations

from ..accepted_domain_payload import remember_domain_payload
from ..contracts import _is_runtime_accepted_contract
from ..generated_digests import create_with_digests

import hashlib
import threading
import time
from collections.abc import Callable, Mapping
from typing import Any, Literal, Protocol

from pydantic import JsonValue, ValidationError

from ..artifacts import ArtifactEncoding, canonicalize_artifact_payload
from ..budget import (
    B09_TOOL_USAGE_MEASUREMENT_VERIFIER_REF,
    AttemptReservationRequest,
    AttemptReservationFailureReason,
    B06AttemptReservationRejectedError,
    BudgetDispatchRecord,
    BudgetGovernor,
    BudgetPolicySnapshot,
    BudgetMutationBinding,
    BudgetReservation,
    DispatchAccountingRequest,
    DispatchBindingVerification,
    ProgressObservationRequest,
    ReservationTerminalState,
    SettlementDisposition,
    SettlementRequest,
    ToolAttemptReservationAuthorityBinding,
    ToolAttemptReservationProfile,
)
from ..contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
    canonical_json_bytes,
)
from ..lifecycle import (
    DomainEventView,
    EffectStartReceipt,
    LifecycleController,
    LifecycleView,
    ToolEffectStartRequest,
)
from ..measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
    ToolBudgetSettlementBinding,
    UsageMeasurementBinding,
    UsageMeasurementBindingVerification,
    add_known_usage,
)
from ..progress import (
    ProgressFailureClass,
    ProgressObservation,
    ProgressObservationBindingVerification,
)
from ..store import (
    IdempotencyConflictError,
    LedgerConflictError,
    LedgerEvent,
    TaskExecutionStore,
)
from ..tool_artifacts import (
    GenericPackageHostError,
    _ControllerAttachmentDeliveryError,
    attachment_delivery_facts,
    validate_attachment_delivery_successor,
)
from .descriptors import (
    ToolAvailabilityState,
    ToolEffectClass,
    ToolIdempotencySemantics,
    UnifiedToolDescriptor,
    canonical_tool_sha256 as canonical_sha256,
)
from .execution_context import (
    DetachedToolExecutionContextFactory,
    DetachedToolWallClockHighWater,
    ToolBackendExecutionContext,
    ToolExecutionCancelled,
    ToolWallClockHighWater,
)
from .registry import StepToolDisclosure, TaskToolEnvelope, ToolEnvelopeViolation
from .result_projection import (
    CanonicalToolOutcome,
    ProjectedToolResult,
    ToolResultProjector,
    tool_projection_logical_usage,
)
from .tool_attempt_codec import (
    B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
    _B09ReferencedToolAttemptSnapshotFact,
    _B09ToolAttemptAuthorityArtifact,
    _B09ToolAttemptSnapshotFact,
    _b09_referenced_authority_artifact,
    _hydrate_b09_tool_attempt_fact,
    _parse_b09_tool_attempt_fact,
    _reference_b09_tool_attempt_authority,
    _seed_b09_tool_attempt_authority,
)
from .tool_attempt_records import (
    TOOL_ATTEMPT_SNAPSHOT_EVENT,
    TOOL_GATEWAY_SCHEMA_VERSION,
    GatewayAttemptPhase,
    GatewayAttemptRecord,
    NoExecutionEvidence,
    NoExecutionEvidenceKind,
    ToolAttemptSnapshotFact,
    ToolAuthorizationDecision,
    ToolBackendOutcome,
    ToolBackendRequest,
    ToolBudgetDispatchBinding,
    ToolBudgetReservationDecision,
    ToolBudgetReservationGranted,
    ToolBudgetReservationBinding,
    ToolBudgetReservationRefused,
    ToolBudgetReservationRefusalBinding,
    ToolCallResultPair,
    ToolReservationRefusedAccounting,
    ToolSettledAccounting,
    ToolEffectStartBindingVerification,
    ToolGatewayConflictError,
    ToolGatewayDormantError,
    ToolGatewayError,
    ToolGatewayInjectedCrash,
    ToolGatewayInvocation,
)


_WEB_SEARCH_DESCRIPTOR_REF = "workbench.common.web.search.v1"
_WEB_OPEN_DESCRIPTOR_REF = "workbench.common.web.open.v1"
_WEB_INITIAL_RESEARCH_PAIR = frozenset(
    {_WEB_SEARCH_DESCRIPTOR_REF, _WEB_OPEN_DESCRIPTOR_REF}
)
_TOOL_GATEWAY_AUTHORITY_REF = "workbench:v2:tool-execution-gateway"
_TOOL_PROJECTION_MEASUREMENT_METHOD_REF = "workbench.tool-result-logical-bytes.v1"
_TOOL_ATTACHMENT_MEASUREMENT_METHOD_REF = "workbench.tool-result-logical-bytes.v2"
_LOCAL_NO_EXECUTION_TERMINALS = {
    NoExecutionEvidenceKind.POLICY_REJECTED: (
        ToolAttemptState.REJECTED,
        "durable-policy-rejection",
    ),
    NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH: (
        ToolAttemptState.CANCELLED,
        "durable-pre-dispatch-cancellation",
    ),
    NoExecutionEvidenceKind.BACKEND_FAILURE_BEFORE_PHYSICAL_DISPATCH: (
        ToolAttemptState.FAILED,
        "durable-pre-dispatch-backend-failure",
    ),
    NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED: (
        ToolAttemptState.REJECTED,
        "durable-budget-reservation-refusal",
    ),
}


def _stable_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}:{canonical_sha256([str(item) for item in parts])}"


def effect_receipt_ref(receipt: EffectStartReceipt) -> str:
    return _stable_ref("b04-effect-receipt", canonical_sha256(receipt))


class ToolExecutionBackend(Protocol):
    descriptor_ref: str

    def query(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None: ...

    def execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome: ...

    def reconcile(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None: ...


class ToolExecutionContextFactory(Protocol):
    wall_clock_high_water: ToolWallClockHighWater

    def create(self, request: ToolBackendRequest) -> ToolBackendExecutionContext: ...


class ToolBackendIdentityAuthority(Protocol):
    authority_ref: str

    def verify_backend_identity(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        backend: object,
    ) -> bool: ...


class StepToolCallFactory(Protocol):
    def prepare_call(
        self,
        *,
        request: object,
        attempt_ref: str,
        effect_receipt: EffectStartReceipt,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
    ) -> tuple[ToolGatewayInvocation, ToolAuthorizationDecision]: ...


class ToolEffectStartVerifier(Protocol):
    def verify_tool_effect_start(
        self,
        *,
        invocation: ToolGatewayInvocation,
        effect_receipt: EffectStartReceipt,
        authorization: ToolAuthorizationDecision,
    ) -> ToolEffectStartBindingVerification | None: ...


class ProtectedB04ToolEffectReader(Protocol):
    def read_lifecycle_view(self, execution_id: str) -> LifecycleView: ...

    def read_domain_events(
        self,
        execution_id: str,
        *,
        event_types: tuple[str, ...] | None = None,
    ) -> DomainEventView: ...


class B04ToolEffectStartVerifier:
    """Re-read protected B04 plus the exact B05 tool-intent at one head."""

    authority_ref = "workbench:v2:b04-tool-effect-start-verifier"

    def __init__(
        self,
        reader: ProtectedB04ToolEffectReader,
        child_intent_reader: object | None = None,
        *,
        b05_codec: object | None = None,
    ) -> None:
        self._reader = reader
        self._child_intent_reader = child_intent_reader
        self._b05_codec = b05_codec

    def _same_head(
        self,
        execution_id: str,
    ) -> tuple[LifecycleView, DomainEventView] | None:
        from ..steps import STEP_CURSOR_EVENT

        for _attempt in range(4):
            lifecycle = self._reader.read_lifecycle_view(execution_id)
            domain = self._reader.read_domain_events(
                execution_id,
                event_types=(STEP_CURSOR_EVENT,) if self._b05_codec is None else None,
            )
            if (
                lifecycle.head_sequence == domain.head_sequence
                and lifecycle.head_transaction_sha256
                == domain.head_transaction_sha256
                and lifecycle.generation == domain.generation
            ):
                return lifecycle, domain
        return None

    def verify_tool_effect_start(
        self,
        *,
        invocation: ToolGatewayInvocation,
        effect_receipt: EffectStartReceipt,
        authorization: ToolAuthorizationDecision,
    ) -> ToolEffectStartBindingVerification | None:
        from ..steps import (
            B05_TOOL_EFFECT_AUTHORITY_REF,
            CursorKind,
            STEP_CURSOR_EVENT,
            StepCursorEventData,
            ToolInvocationRequest,
        )
        from ..planning import B05EventEnvelope

        snapshot = self._same_head(invocation.execution_id)
        if snapshot is None:
            return None
        lifecycle, domain = snapshot
        receipts = tuple(
            item
            for item in lifecycle.effect_start_receipts
            if item.command_id == effect_receipt.command_id
            and item.authorization_payload_sha256
            == effect_receipt.authorization_payload_sha256
        )
        if len(receipts) != 1 or receipts[0] != effect_receipt:
            return None
        authorizations = tuple(
            item
            for item in lifecycle.effect_start_authorizations
            if item.command_id == effect_receipt.command_id
            and item.authorization_payload_sha256
            == effect_receipt.authorization_payload_sha256
        )
        if len(authorizations) != 1:
            return None
        protected_authorization = authorizations[0]
        request = protected_authorization.request
        if not isinstance(request, ToolEffectStartRequest):
            return None
        if invocation.owner.identity.agent_kind.value == "child":
            reader = self._child_intent_reader
            intent = (
                None
                if reader is None
                else reader.child_tool_intent_for_task(
                    invocation.execution_id,
                    invocation.attempt_ref,
                )
            )
            assignment = next(
                (
                    item for item in lifecycle.child_assignments
                    if intent is not None
                    and item.assignment_id == intent.assignment_id
                ),
                None,
            )
            if (
                intent is None
                or assignment is None
                or assignment.child_identity != intent.child_identity
                or assignment.current_generation != intent.runtime_generation
                or invocation.step_id != intent.step_id
                or invocation.owner.identity != intent.child_identity
                or invocation.owner.assignment_id != intent.assignment_id
                or lifecycle.execution_id != invocation.execution_id
                or invocation.generation != lifecycle.generation
                or request.authority_ref != B05_TOOL_EFFECT_AUTHORITY_REF
                or request.task_execution_id != invocation.execution_id
                or request.expected_generation != invocation.generation
                or request.subject_ref != invocation.step_id
                or request.intent_ref != invocation.effect_intent_ref
                or invocation.descriptor_ref != intent.call.tool_ref
                or invocation.arguments
                != intent.call.model_dump(mode="json")["arguments"]
                or invocation.effect_intent_sha256 != canonical_sha256(intent)
                or request.intent_sha256 != invocation.effect_intent_sha256
                or request.idempotency_key != invocation.idempotency_key
                or protected_authorization.request_sha256 != canonical_sha256(request)
                or effect_receipt.request_sha256 != protected_authorization.request_sha256
                or effect_receipt.authority_ref != request.authority_ref
                or effect_receipt.kind != "tool"
                or effect_receipt.idempotency_key != invocation.idempotency_key
                or effect_receipt.authorized_generation != invocation.generation
                or effect_receipt.resulting_generation != invocation.generation
                or invocation.effect_authorization_payload_sha256
                != protected_authorization.authorization_payload_sha256
                or authorization.attempt_ref != invocation.attempt_ref
                or authorization.descriptor_ref != invocation.descriptor_ref
            ):
                return None
            values: dict[str, Any] = {
                "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
                "verifier_ref": self.authority_ref,
                "execution_id": invocation.execution_id,
                "generation": invocation.generation,
                "step_id": invocation.step_id,
                "attempt_ref": invocation.attempt_ref,
                "descriptor_ref": invocation.descriptor_ref,
                "task_envelope_sha256": invocation.task_envelope_sha256,
                "step_disclosure_sha256": invocation.step_disclosure_sha256,
                "arguments_sha256": canonical_sha256(invocation.arguments),
                "tool_request_sha256": canonical_sha256(intent.call),
                "effect_intent_ref": invocation.effect_intent_ref,
                "effect_intent_sha256": invocation.effect_intent_sha256,
                "authorization_decision_sha256": authorization.decision_sha256,
                "authorization_payload_sha256": protected_authorization.authorization_payload_sha256,
                "b04_effect_request_sha256": protected_authorization.request_sha256,
                "b04_effect_receipt_ref": effect_receipt_ref(effect_receipt),
                "b04_effect_receipt_sha256": canonical_sha256(effect_receipt),
                "idempotency_key": invocation.idempotency_key,
            }
            return ToolEffectStartBindingVerification(
                **values,
                verification_sha256=canonical_sha256(values),
            )
        intents = []
        if self._b05_codec is not None:
            from ..planning import B05Error

            try:
                state = self._b05_codec.fold_read_stream(self._reader, domain)
                intents = [
                    item.body.cursor for item in state.tool_intent_sources(
                        invocation.step_id, invocation.attempt_ref,
                    )
                ]
            except (B05Error, TypeError, ValueError):
                return None
        # Bare-body readers are fixture-only; production uses the shared B05 fold.
        for event in (() if self._b05_codec is not None else domain.events):
            if event.event_type != STEP_CURSOR_EVENT:
                continue
            try:
                if "body" in event.payload and "event_type" in event.payload:
                    if (
                        getattr(event, "payload_sha256", None)
                        != canonical_sha256(event.payload)
                        or not hasattr(event, "artifact_refs")
                    ):
                        return None
                    envelope = B05EventEnvelope.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                    if (
                        envelope.event_type != event.event_type
                        or envelope.artifact_refs_sha256
                        != canonical_sha256(
                            [
                                item.model_dump(mode="json")
                                for item in event.artifact_refs
                            ]
                        )
                    ):
                        return None
                    body_payload = envelope.body
                else:
                    # Narrow compatibility seam for protected-reader unit tests;
                    # production B04 records always carry the B05 envelope.
                    payload_sha256 = getattr(event, "payload_sha256", None)
                    if (
                        payload_sha256 is not None
                        and payload_sha256 != canonical_sha256(event.payload)
                    ):
                        return None
                    body_payload = event.payload
                body = StepCursorEventData.model_validate_json(
                    canonical_json_bytes(body_payload)
                )
            except (TypeError, ValueError, ValidationError):
                return None
            cursor = body.cursor
            if (
                cursor.kind is CursorKind.TOOL_INTENT
                and cursor.step_id == invocation.step_id
                and cursor.attempt_id == invocation.attempt_ref
            ):
                intents.append(cursor)
        if len(intents) != 1:
            return None
        intent = intents[0]
        tool_request = ToolInvocationRequest(
            step_id=invocation.step_id,
            tool_ref=invocation.descriptor_ref,
            arguments=invocation.model_dump(mode="json")["arguments"],
        )
        tool_request_sha256 = canonical_sha256(tool_request)
        if (
            lifecycle.execution_id != invocation.execution_id
            or request.authority_ref != B05_TOOL_EFFECT_AUTHORITY_REF
            or request.task_execution_id != invocation.execution_id
            or request.expected_generation != invocation.generation
            or request.subject_ref != invocation.step_id
            or request.intent_ref != invocation.attempt_ref
            or request.intent_ref != invocation.effect_intent_ref
            or request.intent_sha256 != invocation.effect_intent_sha256
            or request.intent_sha256 != canonical_sha256(intent)
            or request.idempotency_key != invocation.idempotency_key
            or protected_authorization.request_sha256
            != canonical_sha256(request)
            or effect_receipt.request_sha256
            != protected_authorization.request_sha256
            or effect_receipt.authority_ref != request.authority_ref
            or effect_receipt.idempotency_key != request.idempotency_key
            or effect_receipt.authorized_generation != invocation.generation
            or effect_receipt.resulting_generation != invocation.generation
            or invocation.effect_authorization_payload_sha256
            != protected_authorization.authorization_payload_sha256
            or intent.request_sha256 != tool_request_sha256
            or authorization.attempt_ref != invocation.attempt_ref
            or authorization.descriptor_ref != invocation.descriptor_ref
        ):
            return None
        values: dict[str, Any] = {
            "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
            "verifier_ref": self.authority_ref,
            "execution_id": invocation.execution_id,
            "generation": invocation.generation,
            "step_id": invocation.step_id,
            "attempt_ref": invocation.attempt_ref,
            "descriptor_ref": invocation.descriptor_ref,
            "task_envelope_sha256": invocation.task_envelope_sha256,
            "step_disclosure_sha256": invocation.step_disclosure_sha256,
            "arguments_sha256": canonical_sha256(invocation.arguments),
            "tool_request_sha256": tool_request_sha256,
            "effect_intent_ref": invocation.effect_intent_ref,
            "effect_intent_sha256": invocation.effect_intent_sha256,
            "authorization_decision_sha256": authorization.decision_sha256,
            "authorization_payload_sha256": (
                protected_authorization.authorization_payload_sha256
            ),
            "b04_effect_request_sha256": protected_authorization.request_sha256,
            "b04_effect_receipt_ref": effect_receipt_ref(effect_receipt),
            "b04_effect_receipt_sha256": canonical_sha256(effect_receipt),
            "idempotency_key": invocation.idempotency_key,
        }
        return ToolEffectStartBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class DurableToolAttemptLedger(Protocol):
    durable: bool

    def read(self, attempt_ref: str) -> GatewayAttemptRecord | None: ...

    def read_pair(self, pair_ref: str) -> ToolCallResultPair | None: ...

    def create_if_absent(self, record: GatewayAttemptRecord) -> GatewayAttemptRecord: ...

    def compare_and_swap(
        self,
        *,
        expected_sha256: str,
        replacement: GatewayAttemptRecord,
    ) -> GatewayAttemptRecord: ...

    def list_attempts(self) -> tuple[GatewayAttemptRecord, ...]: ...

    def list_open_attempts(self) -> tuple[GatewayAttemptRecord, ...]: ...


class InMemoryToolAttemptLedger:
    """Deterministic test ledger; production composition must inject durability."""

    durable = False

    def __init__(self) -> None:
        self._records: dict[str, GatewayAttemptRecord] = {}
        self._pairs: dict[str, ToolCallResultPair] = {}
        self._lock = threading.RLock()

    def read(self, attempt_ref: str) -> GatewayAttemptRecord | None:
        with self._lock:
            return self._records.get(attempt_ref)

    def read_pair(self, pair_ref: str) -> ToolCallResultPair | None:
        with self._lock:
            return self._pairs.get(pair_ref)

    def create_if_absent(self, record: GatewayAttemptRecord) -> GatewayAttemptRecord:
        with self._lock:
            return self._records.setdefault(
                record.invocation.attempt_ref,
                record,
            )

    def compare_and_swap(
        self,
        *,
        expected_sha256: str,
        replacement: GatewayAttemptRecord,
    ) -> GatewayAttemptRecord:
        attempt_ref = replacement.invocation.attempt_ref
        with self._lock:
            current = self._records.get(attempt_ref)
            if current is None or current.record_sha256 != expected_sha256:
                raise ToolGatewayConflictError("tool Attempt CAS lost")
            self._records[attempt_ref] = replacement
            if replacement.call_result_pair is not None:
                pair = replacement.call_result_pair
                self._pairs[pair.pair_ref] = pair
            return replacement

    def list_attempts(self) -> tuple[GatewayAttemptRecord, ...]:
        with self._lock:
            return tuple(
                self._records[attempt_ref]
                for attempt_ref in sorted(self._records)
            )

    def list_open_attempts(self) -> tuple[GatewayAttemptRecord, ...]:
        return tuple(
            record
            for record in self.list_attempts()
            if record.phase is not GatewayAttemptPhase.TERMINAL
        )


_ALLOWED_ATTEMPT_PHASE_TRANSITIONS = {
    GatewayAttemptPhase.REQUESTED: {
        GatewayAttemptPhase.RESERVED,
        GatewayAttemptPhase.RESERVATION_REFUSED,
    },
    GatewayAttemptPhase.RESERVATION_REFUSED: {
        GatewayAttemptPhase.RESULT_COMMITTED,
    },
    GatewayAttemptPhase.RESERVED: {
        GatewayAttemptPhase.RESERVED,
        GatewayAttemptPhase.DISPATCH_CLAIMED,
        GatewayAttemptPhase.RESULT_COMMITTED,
    },
    GatewayAttemptPhase.DISPATCH_CLAIMED: {
        GatewayAttemptPhase.DISPATCH_CLAIMED,
        GatewayAttemptPhase.EXECUTING,
        GatewayAttemptPhase.RESULT_COMMITTED,
    },
    GatewayAttemptPhase.EXECUTING: {
        GatewayAttemptPhase.RESULT_COMMITTED,
    },
    GatewayAttemptPhase.RESULT_COMMITTED: {
        GatewayAttemptPhase.OUTCOME_UNKNOWN,
        GatewayAttemptPhase.TERMINAL,
    },
    GatewayAttemptPhase.OUTCOME_UNKNOWN: {
        GatewayAttemptPhase.RESULT_COMMITTED,
        GatewayAttemptPhase.TERMINAL,
    },
    GatewayAttemptPhase.TERMINAL: set(),
}


def _same_attempt_fields(
    left: GatewayAttemptRecord,
    right: GatewayAttemptRecord,
    *,
    excluded: set[str],
) -> bool:
    return all(
        getattr(left, name) is getattr(right, name)
        or getattr(left, name) == getattr(right, name)
        for name in GatewayAttemptRecord.model_fields
        if name not in excluded and name != "record_schema_version"
    )


def _validate_attempt_replacement(
    current: GatewayAttemptRecord,
    replacement: GatewayAttemptRecord,
) -> None:
    from ..tool_artifacts import validate_attachment_delivery_successor

    try:
        validate_attachment_delivery_successor(current.attachment_delivery, replacement.attachment_delivery)
    except ValueError as error:
        raise ToolGatewayConflictError(str(error)) from error
    if (
        current.authority is not replacement.authority
        and current.authority != replacement.authority
    ):
        raise ToolGatewayConflictError(
            "durable tool Attempt authority facts were rewritten"
        )
    if (
        current.reservation is not None
        and replacement.reservation != current.reservation
    ) or (
        current.reservation_refusal is not None
        and replacement.reservation_refusal != current.reservation_refusal
    ):
        raise ToolGatewayConflictError(
            "durable tool Attempt budget decision was rewritten"
        )
    if replacement.record_revision != current.record_revision + 1:
        raise ToolGatewayConflictError(
            "durable tool Attempt revision is not contiguous"
        )
    if current.record_schema_version == "2.0" and replacement.record_schema_version != "2.0":
        raise ToolGatewayConflictError("durable tool Attempt state format cannot regress")
    delivery_only = (
        current.phase in {GatewayAttemptPhase.EXECUTING, GatewayAttemptPhase.OUTCOME_UNKNOWN}
        and replacement.phase is current.phase
    )
    if delivery_only:
        excluded = {"attachment_delivery", "record_revision", "record_sha256", "updated_at_unix_ms"}
        if (
            replacement.attachment_delivery == current.attachment_delivery
            or not _same_attempt_fields(current, replacement, excluded=excluded)
        ):
            raise ToolGatewayConflictError("same-phase Attempt update is not monotonic attachment delivery")
    elif replacement.phase not in _ALLOWED_ATTEMPT_PHASE_TRANSITIONS[current.phase]:
        raise ToolGatewayConflictError(
            "durable tool Attempt phase transition is invalid"
        )


class _LiveToolAttemptPrefix:
    def __init__(self) -> None:
        self.lock = threading.RLock()
        self.sequence = 0
        self.transaction_sha256: str | None = None
        self.records: dict[str, GatewayAttemptRecord] = {}
        self.pairs: dict[str, ToolCallResultPair] = {}
        self.authority_artifacts: dict[str, ArtifactRef] = {}


class B03DurableToolAttemptLedger:
    """B03-backed single-writer/CAS snapshot ledger for one TaskExecution."""

    durable = True

    def __init__(
        self,
        *,
        store: TaskExecutionStore,
        execution_id: str,
        max_cas_retries: int = 16,
    ) -> None:
        if not execution_id:
            raise ValueError("durable tool ledger requires an execution ID")
        if max_cas_retries < 1:
            raise ValueError("tool ledger CAS retries must be positive")
        self._store = store
        self._execution_id = execution_id
        self._max_cas_retries = max_cas_retries
        self._lock = threading.RLock()

    def _live_prefix(self) -> _LiveToolAttemptPrefix:
        return self._store._cached_live_value(
            self._execution_id,
            "tools.attempt-prefix.v1",
            "current",
            _LiveToolAttemptPrefix,
        )

    def _fold(
        self,
        *,
        pairs: dict[str, ToolCallResultPair] | None = None,
        authority_artifacts: dict[str, ArtifactRef] | None = None,
    ) -> tuple[int, int, dict[str, GatewayAttemptRecord]]:
        transactions = self._store.read_transactions(self._execution_id)
        prefix = self._live_prefix()
        with prefix.lock:
            if (
                prefix.sequence > len(transactions)
                or (prefix.sequence and transactions[prefix.sequence - 1].transaction_sha256
                    != prefix.transaction_sha256)
            ):
                # A stale reader must not rewind the shared accepted prefix.
                prefix = _LiveToolAttemptPrefix()
            records = dict(prefix.records)
            accepted_pairs = dict(prefix.pairs)
            accepted_authorities = dict(prefix.authority_artifacts)
            self._fold_suffix(
                transactions[prefix.sequence:],
                records,
                accepted_pairs,
                accepted_authorities,
            )
            head = transactions[-1]
            prefix.sequence = head.sequence
            prefix.transaction_sha256 = head.transaction_sha256
            prefix.records = records
            prefix.pairs = accepted_pairs
            prefix.authority_artifacts = accepted_authorities
            if pairs is not None:
                pairs.update(accepted_pairs)
            if authority_artifacts is not None:
                authority_artifacts.update(accepted_authorities)
            return head.sequence, head.generation, records

    def _fold_suffix(
        self,
        transactions,
        records,
        pairs,
        accepted_authorities: dict[str, ArtifactRef],
    ) -> None:
        authority_cache = {}
        for transaction in transactions:
            for event in transaction.events:
                if event.event_type != TOOL_ATTEMPT_SNAPSHOT_EVENT:
                    continue
                fact = _parse_b09_tool_attempt_fact(event.payload, source=event)
                if (
                    event.task_execution_id != self._execution_id
                    or fact.execution_id != self._execution_id
                ):
                    raise ToolGatewayConflictError(
                        "B03 tool Attempt event authority is invalid"
                    )
                record = _hydrate_b09_tool_attempt_fact(
                    fact,
                    store=self._store,
                    execution_id=self._execution_id,
                    authority_cache=authority_cache,
                    source=event,
                )
                if event.agent_owner != record.invocation.owner.identity.as_ref():
                    raise ToolGatewayConflictError(
                        "B03 tool Attempt event authority is invalid"
                    )
                current = records.get(fact.attempt_ref)
                if fact.expected_record_sha256 is None:
                    if record.record_revision != 1:
                        raise ToolGatewayConflictError(
                            "initial tool Attempt revision is invalid"
                        )
                    if current is not None and current != record:
                        raise ToolGatewayConflictError(
                            "tool Attempt was created more than once"
                        )
                else:
                    if (
                        current is None
                        or current.record_sha256
                        != fact.expected_record_sha256
                    ):
                        raise ToolGatewayConflictError(
                            "tool Attempt snapshot crossed a CAS gap"
                        )
                    _validate_attempt_replacement(current, record)
                authority_artifact = _b09_referenced_authority_artifact(fact)
                existing_authority = accepted_authorities.get(fact.attempt_ref)
                if authority_artifact is None:
                    if existing_authority is not None:
                        raise ToolGatewayConflictError(
                            "referenced tool Attempt authority was downgraded"
                        )
                elif (
                    existing_authority is not None
                    and existing_authority != authority_artifact
                ):
                    raise ToolGatewayConflictError(
                        "referenced tool Attempt authority was rewritten"
                    )
                elif authority_artifact is not None:
                    accepted_authorities[fact.attempt_ref] = authority_artifact
                records[fact.attempt_ref] = record
                if record.call_result_pair is not None:
                    pair = record.call_result_pair
                    existing_pair = pairs.setdefault(pair.pair_ref, pair)
                    if existing_pair != pair:
                        raise ToolGatewayConflictError("durable tool pair was rewritten")

    def read(self, attempt_ref: str) -> GatewayAttemptRecord | None:
        with self._lock:
            _sequence, _generation, records = self._fold()
            return records.get(attempt_ref)

    def read_with_pairs(
        self,
        attempt_ref: str,
    ) -> tuple[GatewayAttemptRecord | None, Mapping[str, ToolCallResultPair]]:
        """Read one Attempt and its reconciliation pairs from one B03 fold."""

        with self._lock:
            pairs: dict[str, ToolCallResultPair] = {}
            _sequence, _generation, records = self._fold(pairs=pairs)
            return records.get(attempt_ref), pairs

    def read_pair(self, pair_ref: str) -> ToolCallResultPair | None:
        with self._lock:
            pairs: dict[str, ToolCallResultPair] = {}
            self._fold(pairs=pairs)
            return pairs.get(pair_ref)

    def _event(
        self,
        fact: _B09ToolAttemptSnapshotFact,
        *,
        accepted_record: GatewayAttemptRecord,
    ) -> LedgerEvent:
        artifact_refs = (
            (fact.record.attachment_delivery.artifact_refs() if fact.record.attachment_delivery is not None else ())
            if isinstance(fact, ToolAttemptSnapshotFact)
            else (
                fact.record.artifact_refs()
                if not isinstance(fact, _B09ReferencedToolAttemptSnapshotFact)
                else fact.artifact_refs()
            )
        )
        event = LedgerEvent.create(
            event_id=_stable_ref(
                "b09-tool-attempt-event",
                self._execution_id,
                fact.attempt_ref,
                accepted_record.record_revision,
            ),
            event_type=TOOL_ATTEMPT_SNAPSHOT_EVENT,
            payload=fact.model_dump(mode="json"),
            task_execution_id=self._execution_id,
            agent_owner=accepted_record.invocation.owner.identity.as_ref(),
            occurred_at_unix_ms=accepted_record.updated_at_unix_ms,
            artifact_refs=artifact_refs,
        )
        remember_domain_payload(
            event, lineage="b09.tool-attempt.snapshot", envelope=fact, body=accepted_record,
        )
        return event

    def _commit(
        self,
        *,
        fact: _B09ToolAttemptSnapshotFact,
        expected_sequence: int,
        expected_generation: int,
        accepted_record: GatewayAttemptRecord,
    ) -> None:
        prefix = self._live_prefix()
        committed = self._store.commit(
            self._execution_id,
            (self._event(fact, accepted_record=accepted_record),),
            expected_sequence=expected_sequence,
            expected_generation=expected_generation,
            idempotency_key=_stable_ref(
                "b09-tool-attempt-command",
                self._execution_id,
                fact.attempt_ref,
                fact.record.record_revision,
            ),
            committed_at_unix_ms=fact.record.updated_at_unix_ms,
        )
        with prefix.lock:
            if (
                prefix.sequence == expected_sequence
                and committed.sequence == expected_sequence + 1
                and committed.previous_transaction_sha256 == prefix.transaction_sha256
            ):
                prefix.records = {**prefix.records, fact.attempt_ref: accepted_record}
                pair = accepted_record.call_result_pair
                if pair is not None:
                    prefix.pairs = {**prefix.pairs, pair.pair_ref: pair}
                authority_artifact = _b09_referenced_authority_artifact(fact)
                if authority_artifact is not None:
                    prefix.authority_artifacts = {
                        **prefix.authority_artifacts,
                        fact.attempt_ref: authority_artifact,
                    }
                prefix.sequence = committed.sequence
                prefix.transaction_sha256 = committed.transaction_sha256

    def _authority_artifact_for(
        self,
        record: GatewayAttemptRecord,
        *,
        existing: ArtifactRef | None,
    ) -> ArtifactRef:
        """Reuse this fold's accepted binding; write only for a new or legacy Attempt."""

        if existing is not None:
            return existing
        authority = _B09ToolAttemptAuthorityArtifact.from_record(record)
        wire_authority = _reference_b09_tool_attempt_authority(
            self._store, self._execution_id, authority,
        )
        artifact = self._store.put_artifact(
            self._execution_id,
            canonical_json_bytes(wire_authority),
            media_type=B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
        )
        _seed_b09_tool_attempt_authority(
            store=self._store,
            execution_id=self._execution_id,
            artifact=artifact,
            authority=authority,
        )
        return artifact

    def create_if_absent(
        self,
        record: GatewayAttemptRecord,
    ) -> GatewayAttemptRecord:
        if record.invocation.execution_id != self._execution_id:
            raise ToolGatewayConflictError(
                "tool Attempt belongs to another B03 task ledger"
            )
        with self._lock:
            for _attempt in range(self._max_cas_retries):
                accepted_authorities: dict[str, ArtifactRef] = {}
                sequence, generation, records = self._fold(
                    authority_artifacts=accepted_authorities,
                )
                current = records.get(record.invocation.attempt_ref)
                if current is not None:
                    return current
                fact = _B09ReferencedToolAttemptSnapshotFact.create(
                    execution_id=self._execution_id,
                    attempt_ref=record.invocation.attempt_ref,
                    expected_record_sha256=None,
                    authority_artifact=self._authority_artifact_for(
                        record,
                        existing=accepted_authorities.get(
                            record.invocation.attempt_ref
                        ),
                    ),
                    record=record,
                )
                try:
                    self._commit(
                        fact=fact,
                        expected_sequence=sequence,
                        expected_generation=generation,
                        accepted_record=record,
                    )
                    return record
                except (LedgerConflictError, IdempotencyConflictError):
                    current = self.read(record.invocation.attempt_ref)
                    if current is not None:
                        return current
            raise ToolGatewayConflictError(
                "tool Attempt create could not win the B03 CAS"
            )

    def compare_and_swap(
        self,
        *,
        expected_sha256: str,
        replacement: GatewayAttemptRecord,
    ) -> GatewayAttemptRecord:
        if replacement.invocation.execution_id != self._execution_id:
            raise ToolGatewayConflictError(
                "replacement tool Attempt belongs to another task"
            )
        attempt_ref = replacement.invocation.attempt_ref
        with self._lock:
            for _attempt in range(self._max_cas_retries):
                accepted_authorities: dict[str, ArtifactRef] = {}
                sequence, generation, records = self._fold(
                    authority_artifacts=accepted_authorities,
                )
                current = records.get(attempt_ref)
                if current == replacement:
                    return replacement
                if current is None or current.record_sha256 != expected_sha256:
                    raise ToolGatewayConflictError("tool Attempt CAS lost")
                _validate_attempt_replacement(current, replacement)
                fact: _B09ToolAttemptSnapshotFact = (
                    _B09ReferencedToolAttemptSnapshotFact.create(
                        execution_id=self._execution_id,
                        attempt_ref=attempt_ref,
                        expected_record_sha256=expected_sha256,
                        authority_artifact=self._authority_artifact_for(
                            current,
                            existing=accepted_authorities.get(attempt_ref),
                        ),
                        record=replacement,
                    )
                )
                try:
                    self._commit(
                        fact=fact,
                        expected_sequence=sequence,
                        expected_generation=generation,
                        accepted_record=replacement,
                    )
                    return replacement
                except (LedgerConflictError, IdempotencyConflictError):
                    after = self.read(attempt_ref)
                    if after == replacement:
                        return replacement
                    if after is None or after.record_sha256 != expected_sha256:
                        raise ToolGatewayConflictError("tool Attempt CAS lost")
            raise ToolGatewayConflictError(
                "tool Attempt update could not win the B03 CAS"
            )

    def list_open_attempts(self) -> tuple[GatewayAttemptRecord, ...]:
        return tuple(
            record
            for record in self.list_attempts()
            if record.phase is not GatewayAttemptPhase.TERMINAL
        )

    def list_attempts(self) -> tuple[GatewayAttemptRecord, ...]:
        with self._lock:
            _sequence, _generation, records = self._fold()
            return tuple(
                records[attempt_ref]
                for attempt_ref in sorted(records)
            )


class ToolBudgetAuthority(Protocol):
    def reserve(
        self,
        *,
        invocation: ToolGatewayInvocation,
        descriptor: UnifiedToolDescriptor,
        effect_receipt: EffectStartReceipt,
    ) -> ToolBudgetReservationDecision: ...

    def record_dispatch(
        self,
        *,
        invocation: ToolGatewayInvocation,
        reservation: ToolBudgetReservationBinding,
        effect_receipt: EffectStartReceipt,
    ) -> ToolBudgetDispatchBinding: ...

    def settle(
        self,
        *,
        invocation: ToolGatewayInvocation,
        projected_result: ProjectedToolResult,
        measurement_binding: UsageMeasurementBinding,
        reservation: ToolBudgetReservationBinding,
        no_execution_evidence: NoExecutionEvidence | None,
        reconciliation_of: ToolBudgetSettlementBinding | None,
    ) -> ToolBudgetSettlementBinding: ...


class InMemoryToolBudgetAuthority:
    """Strict deterministic B06-shaped authority for gateway unit tests only."""

    def __init__(self) -> None:
        self._reservations: dict[str, ToolBudgetReservationBinding] = {}
        self._dispatches: dict[str, ToolBudgetDispatchBinding] = {}
        self._settlements: dict[str, ToolBudgetSettlementBinding] = {}

    def reserve(
        self,
        *,
        invocation: ToolGatewayInvocation,
        descriptor: UnifiedToolDescriptor,
        effect_receipt: EffectStartReceipt,
    ) -> ToolBudgetReservationDecision:
        payload = {
            "attempt_ref": invocation.attempt_ref,
            "descriptor_sha256": descriptor.descriptor_sha256,
            "effect_receipt_sha256": canonical_sha256(effect_receipt),
        }
        reservation = ToolBudgetReservationBinding(
            reservation_id=_stable_ref(
                "test-b06-reservation",
                invocation.attempt_ref,
            ),
            reservation_sha256=canonical_sha256(payload),
        )
        existing = self._reservations.setdefault(
            invocation.attempt_ref,
            reservation,
        )
        if existing != reservation:
            raise ToolGatewayConflictError("test reservation replay conflicts")
        return ToolBudgetReservationGranted(reservation=existing)

    def record_dispatch(
        self,
        *,
        invocation: ToolGatewayInvocation,
        reservation: ToolBudgetReservationBinding,
        effect_receipt: EffectStartReceipt,
    ) -> ToolBudgetDispatchBinding:
        if self._reservations.get(invocation.attempt_ref) != reservation:
            raise ToolGatewayConflictError("dispatch lacks its reservation")
        values = {
            "reservation_id": reservation.reservation_id,
            "effect_receipt_ref": effect_receipt_ref(effect_receipt),
            "attempt_ref": invocation.attempt_ref,
        }
        dispatch = ToolBudgetDispatchBinding(
            dispatch_ref=_stable_ref(
                "test-b06-dispatch",
                invocation.attempt_ref,
            ),
            dispatch_sha256=canonical_sha256(values),
            effect_receipt_ref=effect_receipt_ref(effect_receipt),
        )
        existing = self._dispatches.setdefault(invocation.attempt_ref, dispatch)
        if existing != dispatch:
            raise ToolGatewayConflictError("test dispatch replay conflicts")
        return existing

    def settle(
        self,
        *,
        invocation: ToolGatewayInvocation,
        projected_result: ProjectedToolResult,
        measurement_binding: UsageMeasurementBinding,
        reservation: ToolBudgetReservationBinding,
        no_execution_evidence: NoExecutionEvidence | None,
        reconciliation_of: ToolBudgetSettlementBinding | None,
    ) -> ToolBudgetSettlementBinding:
        if (
            self._reservations.get(invocation.attempt_ref) != reservation
            or measurement_binding.reservation_id != reservation.reservation_id
            or measurement_binding.result_sha256
            != projected_result.projected_result_sha256
        ):
            raise ToolGatewayConflictError("test settlement binding conflicts")
        if projected_result.result.executed is False:
            if (
                no_execution_evidence is None
                or measurement_binding.no_execution_evidence_ref
                != no_execution_evidence.evidence_ref
            ):
                raise ToolGatewayConflictError(
                    "not-executed settlement lacks durable evidence"
                )
        elif invocation.attempt_ref not in self._dispatches:
            raise ToolGatewayConflictError("executed settlement lacks dispatch")
        unknown = bool(measurement_binding.cumulative_usage.unknown_dimensions())
        if reconciliation_of is not None:
            if (
                reconciliation_of.terminal_state != "unknown_liability"
                or unknown
            ):
                raise ToolGatewayConflictError("invalid reconciliation settlement")
            terminal = "settled"
            responsibility = reconciliation_of.responsibility_receipt_ref
            reconciliation_ref = reconciliation_of.settlement_ref
            progress_ref = reconciliation_of.progress_assessment_ref
        else:
            terminal = (
                "unknown_liability"
                if unknown or not projected_result.result.outcome_known
                else "settled"
            )
            responsibility = measurement_binding.responsibility_receipt_ref
            reconciliation_ref = None
            progress_ref = (
                _stable_ref("test-b06-progress", invocation.attempt_ref)
                if terminal == "unknown_liability"
                else None
            )
        verification_values: dict[str, Any] = {
            "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
            "verifier_ref": "test:b09-usage-verifier",
            "binding_sha256": measurement_binding.binding_sha256,
            "execution_id": measurement_binding.execution_id,
            "generation": measurement_binding.generation,
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "dispatch_ref": measurement_binding.dispatch_ref,
            "dispatch_sha256": measurement_binding.dispatch_sha256,
            "effect_receipt_ref": measurement_binding.effect_receipt_ref,
            "attempt_ref": measurement_binding.attempt_ref,
            "result_ref": measurement_binding.result_ref,
            "result_sha256": measurement_binding.result_sha256,
            "cumulative_usage_sha256": canonical_sha256(
                measurement_binding.cumulative_usage
            ),
            "measurement_provenance_sha256": canonical_sha256(
                measurement_binding.provenance
            ),
            "no_execution_evidence_ref": (
                measurement_binding.no_execution_evidence_ref
            ),
            "responsibility_receipt_ref": responsibility,
        }
        verification = create_with_digests(
            UsageMeasurementBindingVerification, digest_fields=("verification_sha256",),
            **verification_values,
        )
        settlement_ref = _stable_ref(
            "test-b06-settlement",
            invocation.attempt_ref,
            projected_result.projected_result_sha256,
        )
        values: dict[str, Any] = {
            "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
            "reservation_id": reservation.reservation_id,
            "settlement_ref": settlement_ref,
            "settlement_sha256": canonical_sha256(
                {
                    "settlement_ref": settlement_ref,
                    "verification_sha256": verification.verification_sha256,
                }
            ),
            "measurement_verification": verification,
            "terminal_state": terminal,
            "responsibility_receipt_ref": responsibility,
            "reconciliation_of": reconciliation_ref,
            "progress_assessment_ref": progress_ref,
        }
        settlement = create_with_digests(
            ToolBudgetSettlementBinding, digest_fields=("binding_sha256",),
            **values,
        )
        existing = self._settlements.get(invocation.attempt_ref)
        if existing is not None:
            if reconciliation_of is None:
                if existing != settlement:
                    raise ToolGatewayConflictError(
                        "test settlement replay conflicts"
                    )
                return existing
            if existing.settlement_ref != reconciliation_of.settlement_ref:
                raise ToolGatewayConflictError(
                    "reconciliation does not own prior settlement"
                )
        self._settlements[invocation.attempt_ref] = settlement
        return settlement


def _uses_projection_measurement(binding: UsageMeasurementBinding) -> bool:
    return any(
        item.source_kind is MeasurementSourceKind.TOOL_PROJECTION
        for item in binding.provenance
    )


def _projection_measurement_provenance(
    *,
    projected: ProjectedToolResult,
    completed_at_unix_ms: int,
) -> MeasurementProvenance:
    bundle = projected.artifact_bundle
    values = {
        "authority_ref": _TOOL_GATEWAY_AUTHORITY_REF,
        "source_kind": MeasurementSourceKind.TOOL_PROJECTION,
        "source_receipt_ref": bundle.ledger.artifact.artifact_ref,
        "source_receipt_sha256": bundle.ledger.artifact.sha256,
        "attempt_ref": bundle.descriptor.attempt_ref,
        "generation": bundle.descriptor.generation,
        "method_ref": (
            _TOOL_ATTACHMENT_MEASUREMENT_METHOD_REF if projected.canonical_artifact_commits
            else _TOOL_PROJECTION_MEASUREMENT_METHOD_REF
        ),
        "measured_at_unix_ms": completed_at_unix_ms,
        "cumulative": True,
        "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
    }
    return create_with_digests(
        MeasurementProvenance, digest_fields=("provenance_sha256",),
        **values,
    )


def _tool_projection_measurement(
    *,
    outcome: ToolBackendOutcome,
    projected: ProjectedToolResult,
    previous_pair: ToolCallResultPair | None,
) -> tuple[MeasuredBudgetVector, tuple[MeasurementProvenance, ...]]:
    descriptor = projected.artifact_bundle.descriptor
    canonical = canonicalize_artifact_payload(outcome.payload, encoding=outcome.encoding)
    if (
        descriptor.attempt_ref != outcome.attempt_ref
        or descriptor.result_ref != outcome.result_ref
        or projected.canonical_artifact_commits != outcome.canonical_artifact_commits
        or descriptor.artifact.sha256 != hashlib.sha256(canonical).hexdigest()
        or descriptor.artifact.size_bytes != len(canonical)
        or any(
            item.source_kind is MeasurementSourceKind.TOOL_PROJECTION
            for item in outcome.measurement_provenance
        )
    ):
        raise ToolGatewayConflictError("tool projection measurement has foreign source facts")
    previous_bundle = None
    if previous_pair is not None:
        prior_binding = previous_pair.measurement_binding
        if (
            previous_pair.attempt_ref != outcome.attempt_ref
            or previous_pair.reconciliation_of_pair_ref is not None
            or prior_binding is None
            or not _uses_projection_measurement(prior_binding)
        ):
            raise ToolGatewayConflictError("projection measurement lost its previous method")
        previous_bundle = previous_pair.projected_result.artifact_bundle
    usage = add_known_usage(
        outcome.cumulative_usage,
        **tool_projection_logical_usage(
            projected.artifact_bundle, previous_bundle=previous_bundle,
            canonical_artifact_commits=projected.canonical_artifact_commits,
            previous_canonical_artifact_commits=(
                previous_pair.projected_result.canonical_artifact_commits
                if previous_pair is not None else ()
            ),
        ),
    )
    return usage, (
        *outcome.measurement_provenance,
        _projection_measurement_provenance(
            projected=projected,
            completed_at_unix_ms=outcome.completed_at_unix_ms,
        ),
    )


class ToolUsageMeasurementVerifier:
    """B09 authority used both live and by B06's pure proposal verifier."""

    authority_ref = B09_TOOL_USAGE_MEASUREMENT_VERIFIER_REF

    def __init__(self, ledger: DurableToolAttemptLedger) -> None:
        self._ledger = ledger

    def verify_usage_measurement(
        self,
        *,
        measurement_binding: UsageMeasurementBinding | None,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
        view: LifecycleView,
    ) -> UsageMeasurementBindingVerification | None:
        if measurement_binding is None:
            return None
        record = self._ledger.read(measurement_binding.attempt_ref)
        return self.verify_pinned_usage_measurement(
            record=record,
            measurement_binding=measurement_binding,
            cumulative_usage=cumulative_usage,
            usage_receipt_ref=usage_receipt_ref,
            responsibility_receipt_ref=responsibility_receipt_ref,
            disposition=disposition,
            reservation=reservation,
            dispatch=dispatch,
            view=view,
        )

    def verify_pinned_usage_measurement(
        self,
        *,
        record: GatewayAttemptRecord | None,
        measurement_binding: UsageMeasurementBinding,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
        view: LifecycleView,
        pairs: Mapping[str, ToolCallResultPair] | None = None,
    ) -> UsageMeasurementBindingVerification | None:
        """Verify against the exact B03 Attempt snapshot already pinned by its caller."""

        if (
            record is None
            or record.measurement_binding != measurement_binding
            or record.projected_result is None
            or record.backend_outcome is None
        ):
            return None
        durable_result = record.projected_result.result
        no_execution_evidence = record.no_execution_evidence
        durable_binding_responsibility = (
            record.backend_outcome.measurement_responsibility_receipt_ref
        )
        expected_usage = record.backend_outcome.cumulative_usage
        expected_provenance = record.backend_outcome.measurement_provenance
        previous_pair = None
        if record.previous_unknown_pair_ref is not None:
            previous_pair = record.call_result_pair
            if (
                previous_pair is None
                or previous_pair.pair_ref != record.previous_unknown_pair_ref
            ):
                previous_pair = (
                    self._ledger.read_pair(record.previous_unknown_pair_ref)
                    if pairs is None
                    else pairs.get(record.previous_unknown_pair_ref)
                )
            if previous_pair is None or previous_pair.settlement is None:
                return None
            durable_binding_responsibility = (
                previous_pair.settlement.responsibility_receipt_ref
            )
        if _uses_projection_measurement(measurement_binding):
            try:
                expected_usage, expected_provenance = _tool_projection_measurement(
                    outcome=record.backend_outcome,
                    projected=record.projected_result,
                    previous_pair=previous_pair,
                )
            except (TypeError, ValueError, ToolGatewayConflictError):
                return None
        if (
            measurement_binding.responsibility_receipt_ref
            != durable_binding_responsibility
            or measurement_binding.cumulative_usage != expected_usage
            or record.projected_result.lossless_measurement != expected_usage
            or measurement_binding.provenance != expected_provenance
            or measurement_binding.result_ref != record.backend_outcome.result_ref
            or measurement_binding.result_sha256
            != record.projected_result.projected_result_sha256
        ):
            return None
        if durable_result.executed is False:
            if (
                no_execution_evidence is None
                or measurement_binding.no_execution_evidence_ref
                != no_execution_evidence.evidence_ref
            ):
                return None
            if dispatch is not None:
                if no_execution_evidence.evidence_kind in {
                    NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH,
                    NoExecutionEvidenceKind.BACKEND_FAILURE_BEFORE_PHYSICAL_DISPATCH,
                }:
                    # A budget dispatch is bookkeeping, not a physical execution.
                    # This receipt is issued only before the execution CAS wins.
                    if any(item.source_kind not in {MeasurementSourceKind.LOCAL_NO_EXECUTION, MeasurementSourceKind.TOOL_PROJECTION}
                           for item in measurement_binding.provenance):
                        return None
                elif (
                    no_execution_evidence.evidence_kind is not NoExecutionEvidenceKind.BACKEND_CONFIRMED_NOT_STARTED
                    or no_execution_evidence.backend_outcome_sha256 != record.backend_outcome.outcome_sha256
                    or any(item.source_kind is MeasurementSourceKind.LOCAL_NO_EXECUTION
                           for item in measurement_binding.provenance)
                ):
                    return None
        elif (
            no_execution_evidence is not None
            or measurement_binding.no_execution_evidence_ref is not None
        ):
            return None
        reconciliation = record.previous_unknown_pair_ref is not None
        durable_responsibility = durable_binding_responsibility
        expected_disposition = (
            _settlement_disposition(
                durable_result,
                reconciliation=reconciliation,
            )
            if disposition is not None
            else None
        )
        if (
            measurement_binding.execution_id != view.execution_id
            or measurement_binding.generation != view.generation
            or measurement_binding.reservation_id != reservation.reservation_id
            or measurement_binding.reservation_sha256
            != reservation.reservation_sha256
            or measurement_binding.cumulative_usage != cumulative_usage
            or (
                disposition is not None
                and responsibility_receipt_ref != durable_responsibility
            )
            or disposition != expected_disposition
            or usage_receipt_ref
            != measurement_binding.provenance[0].source_receipt_ref
        ):
            return None
        if dispatch is None:
            if (
                measurement_binding.dispatch_ref is not None
                or measurement_binding.no_execution_evidence_ref is None
                or record.no_execution_evidence is None
                or measurement_binding.no_execution_evidence_ref
                != record.no_execution_evidence.evidence_ref
            ):
                return None
        elif (
            measurement_binding.dispatch_ref != dispatch.dispatch_ref
            or measurement_binding.dispatch_sha256 != dispatch.dispatch_sha256
            or measurement_binding.effect_receipt_ref
            != dispatch.effect_authorization_receipt_ref
        ):
            return None
        values: dict[str, Any] = {
            "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
            "verifier_ref": self.authority_ref,
            "binding_sha256": measurement_binding.binding_sha256,
            "execution_id": measurement_binding.execution_id,
            "generation": measurement_binding.generation,
            "reservation_id": measurement_binding.reservation_id,
            "reservation_sha256": measurement_binding.reservation_sha256,
            "dispatch_ref": measurement_binding.dispatch_ref,
            "dispatch_sha256": measurement_binding.dispatch_sha256,
            "effect_receipt_ref": measurement_binding.effect_receipt_ref,
            "attempt_ref": measurement_binding.attempt_ref,
            "result_ref": measurement_binding.result_ref,
            "result_sha256": measurement_binding.result_sha256,
            "cumulative_usage_sha256": canonical_sha256(cumulative_usage),
            "measurement_provenance_sha256": canonical_sha256(
                measurement_binding.provenance
            ),
            "no_execution_evidence_ref": (
                measurement_binding.no_execution_evidence_ref
            ),
            "responsibility_receipt_ref": durable_responsibility,
        }
        return create_with_digests(
            UsageMeasurementBindingVerification, digest_fields=("verification_sha256",),
            **values,
        )


class ToolDispatchBindingVerifier:
    authority_ref = "workbench:v2:tool-dispatch-verifier"

    def __init__(self, ledger: DurableToolAttemptLedger) -> None:
        self._ledger = ledger

    def verify_dispatch_binding(
        self,
        *,
        effect_receipt_ref: str,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> DispatchBindingVerification | None:
        record = self._ledger.read(reservation.subject_ref)
        return self.verify_pinned_dispatch_binding(
            record=record,
            effect_receipt_ref=effect_receipt_ref,
            reservation=reservation,
            view=view,
        )

    def verify_pinned_dispatch_binding(
        self,
        *,
        record: GatewayAttemptRecord | None,
        effect_receipt_ref: str,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> DispatchBindingVerification | None:
        """Verify against the exact B03 Attempt snapshot already pinned by its caller."""

        if record is None or record.reservation is None:
            return None
        receipt = record.b04_effect_receipt
        invocation = record.invocation
        if (
            effect_receipt_ref != effect_receipt_ref_for(record)
            or reservation.reservation_id != record.reservation.reservation_id
            or reservation.reservation_sha256
            != record.reservation.reservation_sha256
            or view.execution_id != invocation.execution_id
            or view.generation != invocation.generation
        ):
            return None
        values: dict[str, Any] = {
            "authority_ref": self.authority_ref,
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "effect_receipt_ref": effect_receipt_ref,
            "authorization_payload_sha256": (
                receipt.authorization_payload_sha256
            ),
            "effect_request_sha256": receipt.request_sha256,
            "effect_kind": "tool",
            "effect_owner_sha256": canonical_sha256(reservation.reserved_by),
            "effect_subject_ref": invocation.step_id,
            "effect_intent_ref": invocation.effect_intent_ref,
            "effect_intent_sha256": invocation.effect_intent_sha256,
            "step_id": invocation.step_id,
            "plan_item_id": invocation.plan_item_id,
            "attempt_ref": invocation.attempt_ref,
            "authorized_generation": invocation.generation,
            "effect_started_sequence": receipt.committed_sequence,
        }
        return DispatchBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class ToolProgressBindingVerifier:
    authority_ref = "workbench:v2:tool-progress-verifier"

    def __init__(self, ledger: DurableToolAttemptLedger) -> None:
        self._ledger = ledger

    def verify_progress_observation(
        self,
        *,
        observation: ProgressObservation,
        view: LifecycleView,
    ) -> ProgressObservationBindingVerification | None:
        record = self._ledger.read(observation.attempt_ref)
        return self.verify_pinned_progress_observation(
            record=record,
            observation=observation,
            view=view,
        )

    def verify_pinned_progress_observation(
        self,
        *,
        record: GatewayAttemptRecord | None,
        observation: ProgressObservation,
        view: LifecycleView,
    ) -> ProgressObservationBindingVerification | None:
        """Verify against the exact B03 Attempt snapshot already pinned by its caller."""

        if record is None or record.projected_result is None:
            return None
        invocation = record.invocation
        result = record.projected_result.result
        verified_evidence = () if result.executed is False else result.artifacts
        if (
            observation.execution_id != invocation.execution_id
            or observation.generation != invocation.generation
            or observation.step_id != invocation.step_id
            or observation.plan_item_id != invocation.plan_item_id
            or observation.receipt_ref != result.receipt_ref
            or observation.verified_evidence_refs != verified_evidence
        ):
            return None
        session = view.current_session
        if session is None or session.lease_id is None:
            return None
        values: dict[str, Any] = {
            "schema_version": "1.0",
            "authority_ref": self.authority_ref,
            "observation_sha256": canonical_sha256(observation),
            "execution_id": invocation.execution_id,
            "generation": invocation.generation,
            "main_agent_owner_sha256": canonical_sha256(
                view.main_agent.identity.as_ref()
            ),
            "b04_head_sequence": view.head_sequence,
            "b04_head_transaction_sha256": view.head_transaction_sha256,
            "session_id": session.session_id,
            "lease_id": session.lease_id,
            "plan_revision_id": invocation.plan_revision_id,
            "step_id": invocation.step_id,
            "plan_item_id": invocation.plan_item_id,
            "attempt_ref": invocation.attempt_ref,
            "receipt_ref": result.receipt_ref,
            "artifact_lineage_sha256": canonical_sha256(
                [item.model_dump(mode="json") for item in verified_evidence]
            ),
        }
        return ProgressObservationBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class B03TaskRoutedToolVerifierPorts:
    """Route B06 verification to the owning canonical TaskExecution ledger.

    B06 and B04 register verifier ports once for the process, while B09 keeps
    one durable Attempt ledger per TaskExecution.  This is only a typed
    dependency for contract tests and a future canonical composer; constructing
    it does not mint production readiness or a reusable authority capability.
    """

    def __init__(
        self,
        *,
        store: TaskExecutionStore,
        lifecycle_reader: object,
        max_cas_retries: int = 16,
    ) -> None:
        if max_cas_retries < 1:
            raise ValueError("tool verifier ledger CAS retries must be positive")
        if (
            type(store) is not TaskExecutionStore
            or type(lifecycle_reader) is not LifecycleController
            or lifecycle_reader.task_store is not store
            or lifecycle_reader.data_root != store.data_root
        ):
            raise ToolGatewayConflictError(
                "tool verifier requires the exact same-root lifecycle authority"
            )
        self._store = store
        self._data_root = store.data_root
        self._lifecycle = lifecycle_reader
        self._max_cas_retries = max_cas_retries

    def _assert_exact_authority(self) -> LifecycleController:
        lifecycle = self._lifecycle
        if (
            type(self._store) is not TaskExecutionStore
            or type(lifecycle) is not LifecycleController
            or lifecycle.task_store is not self._store
            or self._store.data_root != self._data_root
            or lifecycle.data_root != self._data_root
        ):
            raise ToolGatewayConflictError(
                "tool verifier lost its exact same-root lifecycle authority"
            )
        return lifecycle

    def _read_canonical_view(self, execution_id: str) -> LifecycleView:
        lifecycle = self._assert_exact_authority()
        view = LifecycleController.read_lifecycle_view(lifecycle, execution_id)
        if type(view) is not LifecycleView:
            raise ToolGatewayConflictError(
                "canonical lifecycle authority returned a non-canonical view"
            )
        return view

    def _pin_canonical_attempt(
        self,
        *,
        caller_view: object,
        execution_id: str,
        generation: int,
        attempt_ref: str,
    ) -> tuple[
        LifecycleView,
        B03DurableToolAttemptLedger,
        GatewayAttemptRecord,
        Mapping[str, ToolCallResultPair],
    ] | None:
        if type(caller_view) is not LifecycleView or not attempt_ref:
            return None
        canonical = self._read_canonical_view(execution_id)
        if (
            caller_view != canonical
            or canonical.execution_id != execution_id
            or canonical.task_execution.execution_id != execution_id
            or canonical.generation != generation
            or canonical.task_execution.generation != generation
            or canonical.head_sequence != caller_view.head_sequence
            or canonical.head_transaction_sha256
            != caller_view.head_transaction_sha256
            or canonical.task_execution.phase
            is not caller_view.task_execution.phase
            or canonical.task_execution.lifecycle_state
            is not caller_view.task_execution.lifecycle_state
        ):
            return None
        ledger = self.ledger_for_execution(execution_id)
        record, pairs = ledger.read_with_pairs(attempt_ref)
        if (
            record is None
            or record.invocation.execution_id != execution_id
            or record.invocation.attempt_ref != attempt_ref
            or record.invocation.generation != generation
        ):
            return None
        confirmed = self._read_canonical_view(execution_id)
        if confirmed != canonical:
            return None
        return canonical, ledger, record, pairs

    def _canonical_head_remained_pinned(
        self,
        *,
        canonical: LifecycleView,
    ) -> bool:
        # Every B09 Attempt replacement is a B03 transaction.  Re-reading the
        # entire Attempt ledger here duplicated the same fold; the exact B03
        # head already pins both the lifecycle view and the Attempt snapshot.
        current = self._read_canonical_view(canonical.execution_id)
        return current == canonical

    def ledger_for_execution(self, execution_id: str) -> B03DurableToolAttemptLedger:
        if not execution_id:
            raise ToolGatewayConflictError(
                "tool verifier routing requires a TaskExecution"
            )
        self._assert_exact_authority()
        return B03DurableToolAttemptLedger(
            store=self._store,
            execution_id=execution_id,
            max_cas_retries=self._max_cas_retries,
        )

    def verify_dispatch_binding(
        self,
        *,
        effect_receipt_ref: str,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> DispatchBindingVerification | None:
        pinned = self._pin_canonical_attempt(
            caller_view=view,
            execution_id=reservation.execution_id,
            generation=reservation.generation,
            attempt_ref=reservation.subject_ref,
        )
        if pinned is None:
            return None
        canonical, ledger, record, _pairs = pinned
        verification = ToolDispatchBindingVerifier(
            ledger
        ).verify_pinned_dispatch_binding(
            record=record,
            effect_receipt_ref=effect_receipt_ref,
            reservation=reservation,
            view=canonical,
        )
        if verification is None or not self._canonical_head_remained_pinned(
            canonical=canonical,
        ):
            return None
        return verification

    def verify_progress_observation(
        self,
        *,
        observation: ProgressObservation,
        view: LifecycleView,
    ) -> ProgressObservationBindingVerification | None:
        pinned = self._pin_canonical_attempt(
            caller_view=view,
            execution_id=observation.execution_id,
            generation=observation.generation,
            attempt_ref=observation.attempt_ref,
        )
        if pinned is None:
            return None
        canonical, ledger, record, _pairs = pinned
        verification = ToolProgressBindingVerifier(
            ledger
        ).verify_pinned_progress_observation(
            record=record,
            observation=observation,
            view=canonical,
        )
        if verification is None or not self._canonical_head_remained_pinned(
            canonical=canonical,
        ):
            return None
        return verification

    def verify_usage_measurement(
        self,
        *,
        measurement_binding: UsageMeasurementBinding | None,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
        view: LifecycleView,
    ) -> UsageMeasurementBindingVerification | None:
        if (
            measurement_binding is None
            or measurement_binding.execution_id != reservation.execution_id
            or measurement_binding.generation != reservation.generation
            or measurement_binding.attempt_ref != reservation.subject_ref
        ):
            return None
        pinned = self._pin_canonical_attempt(
            caller_view=view,
            execution_id=reservation.execution_id,
            generation=reservation.generation,
            attempt_ref=measurement_binding.attempt_ref,
        )
        if pinned is None:
            return None
        canonical, ledger, record, pairs = pinned
        verification = ToolUsageMeasurementVerifier(
            ledger
        ).verify_pinned_usage_measurement(
            record=record,
            measurement_binding=measurement_binding,
            cumulative_usage=cumulative_usage,
            usage_receipt_ref=usage_receipt_ref,
            responsibility_receipt_ref=responsibility_receipt_ref,
            disposition=disposition,
            reservation=reservation,
            dispatch=dispatch,
            view=canonical,
            pairs=pairs,
        )
        if verification is None or not self._canonical_head_remained_pinned(
            canonical=canonical,
        ):
            return None
        return verification


def effect_receipt_ref_for(record: GatewayAttemptRecord) -> str:
    return effect_receipt_ref(record.b04_effect_receipt)


class B06ToolBudgetAuthority:
    """Production adapter; every mutation is still independently checked by B06."""

    def __init__(
        self,
        *,
        governor: BudgetGovernor,
        view_reader: Callable[[str], LifecycleView],
        limit_resolver: Callable[
            [str, UnifiedToolDescriptor],
            tuple[BudgetPolicySnapshot, ToolAttemptReservationProfile],
        ],
        clock: Callable[[], int] | None = None,
    ) -> None:
        self._governor = governor
        self._view_reader = view_reader
        self._limit_resolver = limit_resolver
        self._clock = clock or (lambda: time.time_ns() // 1_000_000)

    def _binding(self, execution_id: str) -> BudgetMutationBinding:
        view = self._view_reader(execution_id)
        session = view.current_session
        if session is None or session.lease_id is None:
            raise ToolGatewayDormantError("B06 lacks a current Main lease")
        return BudgetMutationBinding(
            execution_id=view.execution_id,
            generation=view.generation,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            lease_id=session.lease_id,
        )

    def reserve(
        self,
        *,
        invocation: ToolGatewayInvocation,
        descriptor: UnifiedToolDescriptor,
        effect_receipt: EffectStartReceipt,
    ) -> ToolBudgetReservationDecision:
        policy, profile = self._limit_resolver(
            invocation.execution_id,
            descriptor,
        )
        management_registry_sha256 = policy.management_tool_registry_sha256
        if (
            management_registry_sha256 is None
            or policy.tool_attempt_profile(descriptor.descriptor_ref) != profile
            or profile.descriptor_ref != descriptor.descriptor_ref
            or profile.descriptor_sha256 != descriptor.descriptor_sha256
            or profile.cost_class_ref != descriptor.cost_class_ref
            or profile.rate_scope_ref != descriptor.rate_scope_ref
            or profile.retry_policy_ref != descriptor.retry_policy_ref
            or profile.timeout_ms != descriptor.timeout_ms
        ):
            raise ToolGatewayConflictError(
                "Tool Attempt profile differs from its frozen descriptor"
            )
        requested = profile.reservation
        authority = ToolAttemptReservationAuthorityBinding.create(
            execution_id=invocation.execution_id,
            generation=invocation.generation,
            attempt_ref=invocation.attempt_ref,
            task_envelope_sha256=invocation.task_envelope_sha256,
            management_registry_sha256=management_registry_sha256,
            descriptor_ref=descriptor.descriptor_ref,
            descriptor_sha256=descriptor.descriptor_sha256,
            cost_class_ref=descriptor.cost_class_ref,
            rate_scope_ref=descriptor.rate_scope_ref,
            retry_policy_ref=descriptor.retry_policy_ref,
            timeout_ms=descriptor.timeout_ms,
            budget_policy_sha256=policy.policy_sha256,
            profile_ref=profile.profile_ref,
            profile_sha256=profile.profile_sha256,
            requested_sha256=canonical_sha256(requested),
            b04_effect_receipt_ref=effect_receipt_ref(effect_receipt),
            b04_effect_receipt_sha256=canonical_sha256(effect_receipt),
        )
        view = self._view_reader(invocation.execution_id)
        budget_owner = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=view.main_agent.identity,
        )
        request = AttemptReservationRequest(
            binding=self._binding(invocation.execution_id),
            reserved_by=budget_owner,
            consumer=budget_owner,
            attempt_id=invocation.attempt_ref,
            requested=requested,
            caller_idempotency_key=invocation.idempotency_key,
            tool_authority=authority,
        )
        try:
            reservation = self._governor.reserve_attempt(request)
        except B06AttemptReservationRejectedError as error:
            failure = error.failure
            if (
                failure.request != request
                or failure.request.tool_authority != authority
                or failure.request_sha256 != canonical_sha256(request)
            ):
                raise ToolGatewayConflictError(
                    "B06 refusal conflicts with the exact Tool Attempt request"
                ) from error
            reason_map = {
                AttemptReservationFailureReason.BUDGET_MODE_CLOSED: (
                    "budget_mode_closed",
                    False,
                ),
                AttemptReservationFailureReason.ROOT_REMAINING_UNKNOWN: (
                    "root_capacity_unknown",
                    False,
                ),
                AttemptReservationFailureReason.INSUFFICIENT_ROOT_REMAINING: (
                    "insufficient_root_capacity",
                    False,
                ),
                AttemptReservationFailureReason.INSUFFICIENT_SOFT_TRANCHE: (
                    "insufficient_soft_capacity",
                    True,
                ),
            }
            mapped = reason_map.get(failure.reason)
            if mapped is None:
                raise ToolGatewayConflictError(
                    "B06 returned an unsupported Attempt refusal reason"
                ) from error
            refusal = ToolBudgetReservationRefusalBinding.create(
                attempt_ref=invocation.attempt_ref,
                refusal_ref=failure.failure_ref,
                reason_code=mapped[0],
                retryable=mapped[1],
                reservation_request_sha256=failure.request_sha256,
                task_envelope_sha256=authority.task_envelope_sha256,
                descriptor_sha256=authority.descriptor_sha256,
                budget_policy_sha256=authority.budget_policy_sha256,
                management_registry_sha256=(
                    authority.management_registry_sha256
                ),
                profile_ref=authority.profile_ref,
                attempt_profile_sha256=authority.profile_sha256,
                b06_failure_sha256=failure.failure_sha256,
            )
            return ToolBudgetReservationRefused(refusal=refusal)
        return ToolBudgetReservationGranted(
            reservation=ToolBudgetReservationBinding(
                reservation_id=reservation.reservation_id,
                reservation_sha256=reservation.reservation_sha256,
            )
        )

    def record_dispatch(
        self,
        *,
        invocation: ToolGatewayInvocation,
        reservation: ToolBudgetReservationBinding,
        effect_receipt: EffectStartReceipt,
    ) -> ToolBudgetDispatchBinding:
        record = self._governor.record_dispatch(
            DispatchAccountingRequest(
                binding=self._binding(invocation.execution_id),
                reservation_id=reservation.reservation_id,
                effect_authorization_receipt_ref=effect_receipt_ref(
                    effect_receipt
                ),
                caller_idempotency_key=invocation.idempotency_key,
            )
        )
        return ToolBudgetDispatchBinding(
            dispatch_ref=record.dispatch_ref,
            dispatch_sha256=record.dispatch_sha256,
            effect_receipt_ref=record.effect_authorization_receipt_ref,
        )

    def settle(
        self,
        *,
        invocation: ToolGatewayInvocation,
        projected_result: ProjectedToolResult,
        measurement_binding: UsageMeasurementBinding,
        reservation: ToolBudgetReservationBinding,
        no_execution_evidence: NoExecutionEvidence | None,
        reconciliation_of: ToolBudgetSettlementBinding | None,
    ) -> ToolBudgetSettlementBinding:
        result = projected_result.result
        progress_required = (
            not result.outcome_known
            or result.executed is False
            or result.effect is False
        )
        progress_ref: str | None = (
            reconciliation_of.progress_assessment_ref
            if reconciliation_of is not None
            else None
        )
        if progress_required and reconciliation_of is None:
            failure = _progress_failure(result.attempt_state)
            observation = ProgressObservation(
                observation_id=_stable_ref(
                    "b09-progress",
                    invocation.attempt_ref,
                    projected_result.projected_result_sha256,
                ),
                execution_id=invocation.execution_id,
                generation=invocation.generation,
                step_id=invocation.step_id,
                plan_item_id=invocation.plan_item_id,
                attempt_ref=invocation.attempt_ref,
                query_intent=invocation.descriptor_ref,
                normalized_query_cluster=invocation.descriptor_ref,
                source_digests=(),
                page_content_digests=(),
                evidence_coverage_refs=(),
                conflict_refs=(),
                unresolved_before=(),
                unresolved_after=(),
                verified_evidence_refs=(
                    () if result.executed is False else result.artifacts
                ),
                failure_class=failure,
                technical_success=result.attempt_state
                is ToolAttemptState.SUCCEEDED,
                executed=result.executed,
                outcome_known=result.outcome_known,
                duplicate_revision_reason=None,
                receipt_ref=result.receipt_ref,
                observed_at_unix_ms=self._clock(),
                verified_by_controller=True,
            )
            assessment = self._governor.record_progress_observation(
                ProgressObservationRequest(
                    binding=self._binding(invocation.execution_id),
                    observation=observation,
                    caller_idempotency_key=invocation.idempotency_key,
                )
            )
            progress_ref = assessment.assessment_id
        disposition = _settlement_disposition(
            result,
            reconciliation=reconciliation_of is not None,
        )
        responsibility = (
            reconciliation_of.responsibility_receipt_ref
            if reconciliation_of is not None
            else measurement_binding.responsibility_receipt_ref
        )
        settlement = self._governor.settle_reservation(
            SettlementRequest(
                binding=self._binding(invocation.execution_id),
                reservation_id=reservation.reservation_id,
                settlement_ref=_stable_ref(
                    "b09-settlement",
                    invocation.attempt_ref,
                    projected_result.projected_result_sha256,
                ),
                disposition=disposition,
                cumulative_usage=measurement_binding.cumulative_usage,
                usage_receipt_ref=measurement_binding.provenance[0]
                .source_receipt_ref,
                measurement_binding=measurement_binding,
                responsibility_receipt_ref=responsibility,
                progress_assessment_ref=progress_ref,
                reconciliation_of=(
                    reconciliation_of.settlement_ref
                    if reconciliation_of is not None
                    else None
                ),
                caller_idempotency_key=invocation.idempotency_key,
            )
        )
        terminal = (
            "unknown_liability"
            if settlement.terminal_state
            is ReservationTerminalState.UNKNOWN_LIABILITY
            else "settled"
        )
        verification = settlement.measurement_verification
        values: dict[str, Any] = {
            "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
            "reservation_id": reservation.reservation_id,
            "settlement_ref": settlement.settlement_ref,
            "settlement_sha256": settlement.settlement_sha256,
            "measurement_verification": verification,
            "terminal_state": terminal,
            "responsibility_receipt_ref": responsibility,
            "reconciliation_of": (
                reconciliation_of.settlement_ref
                if reconciliation_of is not None
                else None
            ),
            "progress_assessment_ref": progress_ref,
        }
        return create_with_digests(
            ToolBudgetSettlementBinding, digest_fields=("binding_sha256",),
            **values,
        )


def _progress_failure(state: ToolAttemptState) -> ProgressFailureClass:
    if state is ToolAttemptState.REJECTED:
        return ProgressFailureClass.POLICY_REJECTED
    if state is ToolAttemptState.CANCELLED:
        return ProgressFailureClass.CANCELLED
    if state is ToolAttemptState.OUTCOME_UNKNOWN:
        return ProgressFailureClass.OUTCOME_UNKNOWN
    if state is ToolAttemptState.SUCCEEDED:
        return ProgressFailureClass.EMPTY_RESULT
    return ProgressFailureClass.PERMANENT


def _settlement_disposition(
    result: Any,
    *,
    reconciliation: bool,
) -> SettlementDisposition:
    if reconciliation:
        return SettlementDisposition.RECONCILED
    if result.attempt_state is ToolAttemptState.OUTCOME_UNKNOWN:
        return SettlementDisposition.OUTCOME_UNKNOWN
    if result.executed is False:
        if result.attempt_state is ToolAttemptState.REJECTED:
            return SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED
        if result.attempt_state is ToolAttemptState.CANCELLED:
            return SettlementDisposition.CANCELLED_NOT_EXECUTED
        return SettlementDisposition.FAILED_NOT_EXECUTED
    if result.effect is False:
        return SettlementDisposition.EXECUTED_NO_EFFECT
    if result.attempt_state is ToolAttemptState.SUCCEEDED:
        return SettlementDisposition.SUCCEEDED
    if result.attempt_state is ToolAttemptState.CANCELLED:
        return SettlementDisposition.CANCELLED
    return SettlementDisposition.FAILED


def _typed_web_gateway_terminal_payload(
    *,
    descriptor_ref: str,
    arguments: Mapping[str, JsonValue],
    status: Literal["rejected", "cancelled", "outcome_unknown"],
    failure_code: str,
    reason_code: str | None,
) -> JsonValue:
    """Keep gateway-owned terminal outcomes valid for the web projector."""

    if descriptor_ref == _WEB_SEARCH_DESCRIPTOR_REF:
        query = arguments.get("query")
        query_sha256 = (
            hashlib.sha256(query.encode("utf-8")).hexdigest()
            if isinstance(query, str)
            else None
        )
        return {
            "schema_version": "1.0",
            "kind": "web_search_snapshot",
            "status": status,
            "evidence_status": "discovery_only",
            "search_snapshot_is_page_body": False,
            "query_sha256": query_sha256,
            "sources": [],
            "novelty": {
                "new_source_identity_refs": [],
                "duplicate_source_identity_refs": [],
                "new_source_count": 0,
                "duplicate_source_count": 0,
                "zero_gain": True,
            },
            "failure_code": failure_code,
            "policy_reason_code": reason_code,
        }
    if descriptor_ref == _WEB_OPEN_DESCRIPTOR_REF:
        url = arguments.get("url")
        requested = url if isinstance(url, str) else "<invalid-url>"
        return {
            "schema_version": "1.0",
            "kind": "web_open_result",
            "status": status,
            "disposition": "policy_rejected"
            if status == "rejected"
            else "network_failed",
            "requested_url_sha256": hashlib.sha256(
                requested.encode("utf-8")
            ).hexdigest(),
            "final_url": None,
            "source_identity_ref": None,
            "normalized_text": "",
            "raw_body_base64": "",
            "transfer_payload_bytes": 0,
            "decompressed_bytes": 0,
            "redirect_body_bytes": 0,
            "failure_stage": "url_policy"
            if status == "rejected"
            else "internal",
            "failure_code": failure_code,
            "policy_reason_code": reason_code,
            "retryable": status == "outcome_unknown",
            "direct_read_limitation": None,
            "direct_read_baseline": False,
        }
    return {"status": status, "reason_code": reason_code}


def _exact_unknown_liability_pair(
    record: GatewayAttemptRecord,
    *,
    ledger: DurableToolAttemptLedger,
    attempt_ref: str,
    allow_terminal_replay: bool,
) -> ToolCallResultPair:
    """Fail closed unless B09 durably closes one exact unknown-liability call."""

    if (
        type(attempt_ref) is not str
        or not attempt_ref
        or record.invocation.attempt_ref != attempt_ref
        or record.phase
        not in (
            {
                GatewayAttemptPhase.OUTCOME_UNKNOWN,
                GatewayAttemptPhase.TERMINAL,
            }
            if allow_terminal_replay
            else {GatewayAttemptPhase.OUTCOME_UNKNOWN}
        )
    ):
        raise ToolGatewayConflictError(
            "unknown-liability terminalization requires its exact open Attempt"
        )
    try:
        exact = (
            record if _is_runtime_accepted_contract(record)
            else GatewayAttemptRecord.model_validate_json(
                canonical_json_bytes(record.model_dump(mode="json"))
            )
        )
    except (TypeError, ValueError, ValidationError) as error:
        raise ToolGatewayConflictError(
            "unknown-liability terminalization requires exact durable B09 facts"
        ) from error
    if exact != record:
        raise ToolGatewayConflictError(
            "unknown-liability terminalization B09 facts changed during validation"
        )

    pair = exact.call_result_pair
    outcome = exact.backend_outcome
    projected = exact.projected_result
    binding = exact.measurement_binding
    reservation = exact.reservation
    if (
        pair is None
        or outcome is None
        or projected is None
        or binding is None
        or reservation is None
        or pair.attempt_ref != attempt_ref
        or pair.call_ref != exact.invocation.call_ref
        or pair.request_sha256 != exact.invocation.request_sha256
        or pair.projected_result != projected
        or pair.measurement_binding != binding
        or pair.no_execution_evidence != exact.no_execution_evidence
        or pair.b04_effect_receipt_ref != effect_receipt_ref_for(exact)
        or pair.b04_effect_receipt_sha256
        != canonical_sha256(exact.b04_effect_receipt)
        or binding.attempt_ref != attempt_ref
        or binding.reservation_id != reservation.reservation_id
        or binding.reservation_sha256 != reservation.reservation_sha256
        or pair.settlement.reservation_id != reservation.reservation_id
        or not pair.settlement.measurement_verification.matches(binding)
    ):
        raise ToolGatewayConflictError(
            "unknown-liability terminalization lacks its exact B09 call/result pair"
        )

    result = projected.result
    settlement = pair.settlement
    verification = settlement.measurement_verification
    expected_usage = outcome.cumulative_usage
    expected_provenance = outcome.measurement_provenance
    if _uses_projection_measurement(binding):
        previous_pair = None
        if exact.previous_unknown_pair_ref is not None:
            previous_pair = ledger.read_pair(exact.previous_unknown_pair_ref)
            if previous_pair is None:
                raise ToolGatewayConflictError(
                    "unknown-liability terminalization lost its previous durable pair"
                )
        try:
            expected_usage, expected_provenance = _tool_projection_measurement(
                outcome=outcome,
                projected=projected,
                previous_pair=previous_pair,
            )
        except (TypeError, ValueError, ToolGatewayConflictError) as error:
            raise ToolGatewayConflictError(
                "unknown-liability terminalization has foreign projection measurement"
            ) from error
    if (
        result.tool_attempt_id != attempt_ref
        or result.attempt_state is not outcome.state
        or result.disposition is not outcome.disposition
        or result.outcome_known != outcome.outcome_known
        or settlement.terminal_state != "unknown_liability"
        or settlement.progress_assessment_ref is None
        or verification.attempt_ref != attempt_ref
        or binding.cumulative_usage != expected_usage
        or binding.cumulative_usage != projected.lossless_measurement
        or binding.provenance != expected_provenance
    ):
        raise ToolGatewayConflictError(
            "tool Attempt is not an exact B06 unknown-liability settlement"
        )

    liability_receipt_ref = settlement.responsibility_receipt_ref
    if liability_receipt_ref is None or any(
        item != liability_receipt_ref
        for item in (
            outcome.measurement_responsibility_receipt_ref,
            binding.responsibility_receipt_ref,
            verification.responsibility_receipt_ref,
        ) + (() if outcome.outcome_known else (
            outcome.receipt_ref, outcome.responsibility_receipt_ref, result.receipt_ref,
        ))
    ):
        raise ToolGatewayConflictError(
            "unknown tool liability lacks one retained responsibility receipt"
        )
    return pair


class UnifiedToolExecutionGateway:
    """Authorization-first, durable, query-before-replay execution gateway."""

    def __init__(
        self,
        *,
        ledger: DurableToolAttemptLedger,
        budget_authority: ToolBudgetAuthority,
        result_projector: ToolResultProjector,
        backends: Mapping[str, ToolExecutionBackend],
        effect_start_verifier: ToolEffectStartVerifier,
        execution_context_factory: ToolExecutionContextFactory | None = None,
        backend_identity_authorities: Mapping[
            str, ToolBackendIdentityAuthority
        ]
        | None = None,
        wall_clock_high_water: ToolWallClockHighWater | None = None,
        clock: Callable[[], int] | None = None,
        fault_injector: Callable[[str], None] | None = None,
        allow_volatile_test_ledger: bool = False,
    ) -> None:
        if not ledger.durable and not allow_volatile_test_ledger:
            raise ToolGatewayDormantError(
                "production tool execution requires a durable Attempt ledger"
            )
        self._ledger = ledger
        self._budget = budget_authority
        self._projector = result_projector
        self._backends = dict(backends)
        self._backend_identity_authorities = dict(
            backend_identity_authorities or {}
        )
        self._effect_start_verifier = effect_start_verifier
        self._clock = clock or (lambda: time.time_ns() // 1_000_000)
        factory_high_water = (
            getattr(execution_context_factory, "wall_clock_high_water", None)
            if execution_context_factory is not None
            else None
        )
        if wall_clock_high_water is None:
            wall_clock_high_water = factory_high_water
        if wall_clock_high_water is None:
            wall_clock_high_water = DetachedToolWallClockHighWater(self._clock)
        if (
            factory_high_water is not None
            and factory_high_water is not wall_clock_high_water
        ):
            raise ToolGatewayDormantError(
                "tool request and execution context use different clock authorities"
            )
        self._wall_clock_high_water = wall_clock_high_water
        self._execution_context_factory = (
            execution_context_factory
            or DetachedToolExecutionContextFactory(
                wall_clock_high_water=wall_clock_high_water
            )
        )
        self._fault_injector = fault_injector
        self._web_dispatch_capability: object | None = None
        web_backends = {
            descriptor_ref
            for descriptor_ref in self._backends
            if descriptor_ref in _WEB_INITIAL_RESEARCH_PAIR
        }
        if web_backends:
            authority = self._backend_identity_authorities.get(
                "workbench.web.execution"
            )
            verifier = getattr(authority, "verify_gateway_binding", None)
            if web_backends != _WEB_INITIAL_RESEARCH_PAIR or not callable(verifier):
                raise ToolGatewayDormantError(
                    "web gateway lacks its complete management composition"
                )
            try:
                dispatch_capability = verifier(
                    gateway=self,
                    ledger=self._ledger,
                    backends=self._backends,
                    authority_map=self._backend_identity_authorities,
                )
            except Exception as error:
                raise ToolGatewayDormantError(
                    "web gateway management composition verification failed"
                ) from error
            if dispatch_capability is None or isinstance(
                dispatch_capability,
                bool,
            ):
                raise ToolGatewayDormantError(
                    "web gateway management composition is foreign"
                )
            self._web_dispatch_capability = dispatch_capability

    def read_attempt(self, attempt_ref: str) -> GatewayAttemptRecord | None:
        return self._ledger.read(attempt_ref)

    def execute(
        self,
        *,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
        invocation: ToolGatewayInvocation,
        effect_receipt: EffectStartReceipt,
        authorization: ToolAuthorizationDecision,
    ) -> ToolCallResultPair:
        descriptor, effect_verification = self._authorize_frozen_call(
            envelope=envelope,
            disclosure=disclosure,
            invocation=invocation,
            effect_receipt=effect_receipt,
            authorization=authorization,
        )
        record = self._ensure_request(
            invocation=invocation,
            descriptor=descriptor,
            envelope=envelope,
            disclosure=disclosure,
            effect_receipt=effect_receipt,
            authorization=authorization,
            effect_verification=effect_verification,
        )
        return self._resume_record(
            record,
            reconcile_unknown=False,
        )

    def reconcile(
        self,
        *,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
        attempt_ref: str,
    ) -> ToolCallResultPair:
        record = self._ledger.read(attempt_ref)
        if record is None:
            raise ToolGatewayConflictError(
                "reconcile requires an existing durable Attempt"
            )
        if (
            envelope != record.frozen_envelope
            or disclosure != record.frozen_disclosure
        ):
            raise ToolGatewayConflictError(
                "recovery cannot replace the frozen tool authority envelope"
            )
        return self._resume_record(
            record,
            reconcile_unknown=True,
        )

    def recover_open_attempts(self, *, reconcile_unknown: bool = True) -> tuple[ToolCallResultPair, ...]:
        """Close existing obligations using only their B03-frozen Attempt facts."""

        pairs: list[ToolCallResultPair] = []
        for record in self._ledger.list_open_attempts():
            pair = self._resume_record(
                record, reconcile_unknown=reconcile_unknown,
                query_inflight=reconcile_unknown,
            )
            current = self._ledger.read(record.invocation.attempt_ref)
            if current is None:
                raise ToolGatewayConflictError(
                    "recovery lost its durable tool Attempt"
                )
            if current.phase is GatewayAttemptPhase.OUTCOME_UNKNOWN:
                pair = self._terminalize_unknown_liability_record(
                    current,
                    expected_pair=pair,
                )
            pairs.append(pair)
        return tuple(pairs)

    def complete_unknown_result(self, pair: ToolCallResultPair) -> ToolCallResultPair:
        """Finish delivery of an unresolved result without inventing its outcome."""
        if pair.settlement is None or pair.settlement.terminal_state != "unknown_liability":
            return pair
        record = self._ledger.read(pair.attempt_ref)
        if record is None:
            raise ToolGatewayConflictError("tool result lost its durable Attempt")
        return self._terminalize_unknown_liability_record(record, expected_pair=pair)

    def _terminalize_unknown_liability_record(
        self,
        record: GatewayAttemptRecord,
        *,
        expected_pair: ToolCallResultPair | None = None,
    ) -> ToolCallResultPair:
        attempt_ref = record.invocation.attempt_ref
        pair = _exact_unknown_liability_pair(
            record,
            ledger=self._ledger,
            attempt_ref=attempt_ref,
            allow_terminal_replay=True,
        )
        if expected_pair is not None and pair != expected_pair:
            raise ToolGatewayConflictError(
                "unknown-liability terminalization changed its durable B09 pair"
            )
        if record.phase is GatewayAttemptPhase.TERMINAL:
            return pair
        if self._attachment_evidence_changed(record):
            if record.backend_request is None:
                raise ToolGatewayConflictError("attachment evidence lacks its original request")
            record = self._create_execution_context(record.backend_request).execution_control().freeze_canonical_attachment_evidence()
        try:
            terminal = self._replace(
                record,
                phase=GatewayAttemptPhase.TERMINAL,
            )
        except ToolGatewayConflictError as conflict:
            current = self._ledger.read(attempt_ref)
            if current is None:
                raise conflict
            replay = _exact_unknown_liability_pair(
                current,
                ledger=self._ledger,
                attempt_ref=attempt_ref,
                allow_terminal_replay=True,
            )
            if (
                current.phase is not GatewayAttemptPhase.TERMINAL
                or replay != pair
            ):
                raise conflict
            return replay
        terminal_pair = _exact_unknown_liability_pair(
            terminal,
            ledger=self._ledger,
            attempt_ref=attempt_ref,
            allow_terminal_replay=True,
        )
        if terminal_pair != pair:
            raise ToolGatewayConflictError(
                "unknown-liability terminalization rewrote its durable B09 pair"
            )
        return terminal_pair

    def _recover_open_attempts_for_b04_startup(
        self,
        *,
        source_head_sha256: str,
    ) -> tuple[ToolCallResultPair, ...]:
        store = self._ledger._store
        execution_id = self._ledger._execution_id
        if not _b09_startup_recovery_writer_is_exact(
            self,
            store=store,
            execution_id=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            raise ToolGatewayDormantError(
                "B09 startup recovery lacks its exact official writer scope"
            )
        with store._b09_startup_recovery_mutation_scope(
            gateway=self,
            execution_id=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            return self.recover_open_attempts()

    def _resume_record(
        self,
        record: GatewayAttemptRecord,
        *,
        reconcile_unknown: bool,
        query_inflight: bool = True,
    ) -> ToolCallResultPair:
        descriptor = self._authorize_frozen_identity(
            record.frozen_envelope,
            record.frozen_disclosure,
            record.invocation,
        )
        if descriptor.descriptor_sha256 != record.descriptor_sha256:
            raise ToolGatewayConflictError(
                "durable Attempt descriptor digest changed"
            )
        while True:
            if record.phase is GatewayAttemptPhase.TERMINAL:
                assert record.call_result_pair is not None
                return record.call_result_pair
            if record.phase is GatewayAttemptPhase.OUTCOME_UNKNOWN:
                assert record.call_result_pair is not None
                if not reconcile_unknown:
                    return record.call_result_pair
                return self._reconcile_unknown(record, descriptor)
            if record.phase is GatewayAttemptPhase.RESULT_COMMITTED:
                return self._finish_result_committed(record)
            if record.phase is GatewayAttemptPhase.REQUESTED:
                record = self._ensure_reservation(record, descriptor)
                continue
            if record.phase is GatewayAttemptPhase.RESERVATION_REFUSED:
                return self._close_reservation_refused(record, descriptor)
            if not record.authorization.allowed:
                return self._close_rejected(record, descriptor)
            backend = self._backend(descriptor)
            execution_context: ToolBackendExecutionContext | None = None
            if (
                record.phase is GatewayAttemptPhase.RESERVED
                and record.backend_request is None
            ):
                record = self._ensure_backend_request(record, descriptor)
                continue
            backend_request = record.backend_request
            if backend_request is None:
                raise ToolGatewayConflictError(
                    "advanced Attempt lacks its backend request"
                )
            queried_before_dispatch = False
            if (
                record.phase is GatewayAttemptPhase.DISPATCH_CLAIMED
                and record.dispatch is None
            ):
                if self._has_unresolved_effect(record, descriptor):
                    return self._close_cancelled_before_physical_dispatch(
                        record=record, descriptor=descriptor,
                        reason_code="tool_previous_outcome_unknown",
                    )
                execution_context = self._create_execution_context(
                    backend_request
                )
                execution_context.assert_request(backend_request)
                try:
                    execution_context.raise_if_cancelled()
                except ToolExecutionCancelled:
                    return self._close_cancelled_before_physical_dispatch(
                        record=record,
                        descriptor=descriptor,
                        reason_code=(
                            execution_context.cancellation_reason_code
                            or ToolExecutionCancelled.code
                        ),
                    )
                self._reverify_record_effect(record)
                try:
                    queried = self._call_backend(
                        descriptor,
                        backend,
                        "query",
                        backend_request,
                        context=execution_context,
                    )
                except GenericPackageHostError:
                    return self._close_backend_failure_before_physical_dispatch(
                        record=record,
                        descriptor=descriptor,
                    )
                queried_before_dispatch = True
                if queried is not None:
                    if queried.executed is not False:
                        raise ToolGatewayConflictError(
                            "pre-dispatch receipt query returned an executed outcome"
                        )
                    return self._commit_outcome(
                        record=record,
                        descriptor=descriptor,
                        outcome=queried,
                        reconciliation_of=None,
                    )
                try:
                    execution_context.raise_if_cancelled()
                except ToolExecutionCancelled:
                    return self._close_cancelled_before_physical_dispatch(
                        record=record,
                        descriptor=descriptor,
                        reason_code=(
                            execution_context.cancellation_reason_code
                            or ToolExecutionCancelled.code
                        ),
                    )
                record = self._record_dispatch(record)
            if record.phase is GatewayAttemptPhase.DISPATCH_CLAIMED:
                self._reverify_record_effect(record)
                if execution_context is None:
                    execution_context = self._create_execution_context(
                        backend_request
                    )
                    execution_context.assert_request(backend_request)
                if not queried_before_dispatch:
                    try:
                        queried = self._call_backend(
                            descriptor,
                            backend,
                            "query",
                            backend_request,
                            context=execution_context,
                        )
                    except GenericPackageHostError:
                        return self._close_backend_failure_before_physical_dispatch(
                            record=record,
                            descriptor=descriptor,
                        )
                    if queried is not None:
                        return self._commit_outcome(
                            record=record,
                            descriptor=descriptor,
                            outcome=queried,
                            reconciliation_of=None,
                        )
                if execution_context.is_cancelled():
                    return self._close_cancelled_before_physical_dispatch(
                        record=record,
                        descriptor=descriptor,
                        reason_code=(execution_context.cancellation_reason_code
                                     or ToolExecutionCancelled.code),
                    )
                record, owns_first_execution = self._claim_physical_execution(
                    record
                )
                if not owns_first_execution:
                    continue
                self._reverify_record_effect(record)
                try:
                    outcome = self._call_backend(
                        descriptor,
                        backend,
                        "execute",
                        backend_request,
                        context=execution_context,
                    )
                except (ToolExecutionCancelled, TimeoutError, OSError) as error:
                    # Cancellation can race the durable physical claim. It does
                    # not supply a backend-confirmed no-execution receipt.
                    outcome = self._unknown_after_claim(
                        record, descriptor,
                        reason_code=(execution_context.cancellation_reason_code
                                     or ("tool_backend_timeout" if isinstance(error, TimeoutError)
                                         else "tool_backend_unavailable")),
                    )
                self._inject_fault("after_backend_execute")
                return self._commit_outcome(
                    record=record,
                    descriptor=descriptor,
                    outcome=outcome,
                    reconciliation_of=None,
                )
            if record.phase is GatewayAttemptPhase.EXECUTING:
                self._reverify_record_effect(record)
                # Cancellation must not depend on the same rejected or unavailable
                # backend receipt that prevented normal result acceptance.
                queried = self._call_backend(
                    descriptor,
                    backend,
                    "query",
                    backend_request,
                ) if query_inflight else None
                outcome = queried or self._unknown_after_claim(
                    record,
                    descriptor,
                )
                return self._commit_outcome(
                    record=record,
                    descriptor=descriptor,
                    outcome=outcome,
                    reconciliation_of=None,
                )
            raise ToolGatewayConflictError(
                "durable Attempt phase has no recovery rule"
            )

    def _has_unresolved_effect(self, record, descriptor) -> bool:
        if (descriptor.effect_class is ToolEffectClass.READ_ONLY
                or descriptor.idempotency_semantics is ToolIdempotencySemantics.IDEMPOTENT):
            return False
        invocation = record.invocation
        return any(
            previous.invocation.attempt_ref != invocation.attempt_ref
            and previous.invocation.descriptor_ref == invocation.descriptor_ref
            and previous.invocation.arguments == invocation.arguments
            and previous.call_result_pair is not None
            and not previous.call_result_pair.projected_result.result.outcome_known
            for previous in self._ledger.list_attempts()
        )

    def _backend(
        self,
        descriptor: UnifiedToolDescriptor,
    ) -> ToolExecutionBackend:
        backend = self._backends.get(descriptor.descriptor_ref)
        if backend is None or backend.descriptor_ref != descriptor.descriptor_ref:
            raise ToolGatewayDormantError(
                "frozen descriptor has no exact managed execution backend"
            )
        authority = self._backend_identity_authorities.get(
            descriptor.origin.execution_authority_ref
        )
        if descriptor.descriptor_ref in _WEB_INITIAL_RESEARCH_PAIR:
            if authority is None:
                raise ToolGatewayDormantError(
                    "web backend lacks its management identity authority"
                )
            if getattr(backend, "_runtime_identity_authority", None) is not authority:
                raise ToolGatewayDormantError(
                    "web backend authority map was replaced"
                )
            try:
                verified = authority.verify_backend_identity(
                    descriptor=descriptor,
                    backend=backend,
                )
            except Exception as error:
                raise ToolGatewayDormantError(
                    "web backend identity verification failed"
                ) from error
            if verified is not True:
                raise ToolGatewayDormantError(
                    "web backend does not match the frozen composition"
                )
        elif authority is not None and authority.verify_backend_identity(
            descriptor=descriptor,
            backend=backend,
        ) is not True:
            raise ToolGatewayDormantError(
                "managed backend identity does not match its descriptor"
            )
        return backend

    def _call_backend(
        self,
        descriptor: UnifiedToolDescriptor,
        backend: ToolExecutionBackend,
        operation: Literal["query", "execute", "reconcile"],
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext | None = None,
    ) -> ToolBackendOutcome | None:
        if context is None:
            context = self._create_execution_context(request)
        context.assert_request(request)
        context.checkpoint_deadline()
        source_record = self._ledger.read(request.attempt_ref)
        backend_error: BaseException | None = None
        try:
            if descriptor.descriptor_ref in _WEB_INITIAL_RESEARCH_PAIR:
                authority = self._backend_identity_authorities.get(
                    descriptor.origin.execution_authority_ref
                )
                if (
                    authority is None
                    or getattr(backend, "_runtime_identity_authority", None)
                    is not authority
                ):
                    raise ToolGatewayDormantError(
                        "web backend authority map changed before dispatch"
                    )
                dispatcher = getattr(authority, "_invoke_gateway_backend", None)
                if not callable(dispatcher):
                    raise ToolGatewayDormantError(
                        "web backend lacks its gateway-bound dispatch authority"
                    )
                return dispatcher(
                    gateway=self,
                    backend=backend,
                    operation=operation,
                    request=request,
                    context=context,
                    dispatch_capability=self._web_dispatch_capability,
                )
            method = getattr(backend, operation)
            return method(request, context=context)
        except Exception as error:
            backend_error = error
            if source_record is not None:
                attachment_scope = (
                    isinstance(error, _ControllerAttachmentDeliveryError)
                    or source_record.attachment_delivery is not None
                )
                if not attachment_scope:
                    # Mapping can fail after the host committed its first delivery.
                    # An unrelated ledger-read failure must not replace the original
                    # non-attachment backend exception.
                    try:
                        latest = self._ledger.read(request.attempt_ref)
                    except Exception:
                        latest = None
                    attachment_scope = latest is not None and latest.attachment_delivery is not None
                if attachment_scope:
                    current = self._latest_attachment_record(source_record)
                    if current.phase in {GatewayAttemptPhase.EXECUTING, GatewayAttemptPhase.OUTCOME_UNKNOWN}:
                        self._reverify_record_effect(current)
                        return self._unknown_after_claim(current, descriptor)
                if isinstance(error, GenericPackageHostError):
                    current = self._ledger.read(request.attempt_ref)
                    if current is None:
                        raise ToolGatewayConflictError(
                            "tool Attempt disappeared after package host failure"
                        ) from error
                    if current.phase in {
                        GatewayAttemptPhase.EXECUTING,
                        GatewayAttemptPhase.OUTCOME_UNKNOWN,
                    }:
                        self._reverify_record_effect(current)
                        return self._unknown_after_claim(
                            current,
                            descriptor,
                            reason_code=GenericPackageHostError.code,
                        )
            raise
        except BaseException as error:
            backend_error = error
            raise
        finally:
            try:
                context.checkpoint_deadline()
            except BaseException:
                if backend_error is None:
                    raise

    def _create_execution_context(
        self,
        request: ToolBackendRequest,
    ) -> ToolBackendExecutionContext:
        factory = self._execution_context_factory
        if (
            getattr(factory, "wall_clock_high_water", None)
            is not self._wall_clock_high_water
        ):
            raise ToolGatewayDormantError(
                "tool execution context clock authority changed"
            )
        context = factory.create(request)
        if (
            getattr(factory, "wall_clock_high_water", None)
            is not self._wall_clock_high_water
        ):
            raise ToolGatewayDormantError(
                "tool execution context clock authority changed during creation"
            )
        context.assert_request(request)
        return context

    def _reverify_record_effect(self, record: GatewayAttemptRecord) -> None:
        self._verify_protected_effect(
            invocation=record.invocation,
            effect_receipt=record.b04_effect_receipt,
            authorization=record.authorization,
            expected=record.effect_start_verification,
        )

    def _reconcile_unknown(
        self,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
    ) -> ToolCallResultPair:
        if record.backend_request is None or record.call_result_pair is None:
            raise ToolGatewayConflictError(
                "unknown Attempt lacks query/responsibility facts"
            )
        backend = self._backend(descriptor)
        self._reverify_record_effect(record)
        outcome = self._call_backend(
            descriptor,
            backend,
            "reconcile",
            record.backend_request,
        )
        record = self._latest_attachment_record(record)
        if outcome is None:
            self._reverify_record_effect(record)
            outcome = self._call_backend(
                descriptor,
                backend,
                "query",
                record.backend_request,
            )
            record = self._latest_attachment_record(record)
        if (
            outcome is None
            or not outcome.outcome_known
            or outcome.cumulative_usage.unknown_dimensions()
            or (record.attachment_delivery is not None and not record.attachment_delivery.complete())
        ):
            return record.call_result_pair
        return self._commit_outcome(
            record=record,
            descriptor=descriptor,
            outcome=outcome,
            reconciliation_of=record.call_result_pair,
        )

    def _latest_attachment_record(self, record):
        current = self._ledger.read(record.invocation.attempt_ref)
        if current is None:
            raise ToolGatewayConflictError("tool Attempt disappeared during attachment delivery")
        if current.record_sha256 == record.record_sha256:
            return record
        excluded = {"attachment_delivery", "record_revision", "record_sha256", "updated_at_unix_ms"}
        if (
            current.record_revision <= record.record_revision
            or current.phase not in {GatewayAttemptPhase.EXECUTING, GatewayAttemptPhase.OUTCOME_UNKNOWN}
            or not _same_attempt_fields(current, record, excluded=excluded)
        ):
            raise ToolGatewayConflictError("backend call changed non-attachment Attempt authority")
        validate_attachment_delivery_successor(record.attachment_delivery, current.attachment_delivery)
        return current

    @staticmethod
    def _attachment_evidence_changed(record):
        delivery = record.attachment_delivery
        if delivery is None or delivery.final_evidence_artifact is not None:
            return False
        outcome = record.backend_outcome
        payload = None if outcome is None else outcome.model_dump(mode="json")["payload"]
        return not isinstance(payload, dict) or payload.get("workbench_attachment_delivery") != attachment_delivery_facts(delivery)

    def _bind_attachment_outcome(self, record, descriptor, outcome):
        delivery = record.attachment_delivery
        if delivery is None:
            return outcome
        commits = delivery.readbacks()
        if any(proof not in commits for proof in outcome.canonical_artifact_commits):
            raise ToolGatewayConflictError("backend returned a foreign attachment proof")
        if outcome.outcome_known and not delivery.complete():
            outcome = self._unknown_after_claim(record, descriptor)
        payload = outcome.model_dump(mode="json")["payload"]
        if len(canonical_json_bytes(payload)) > delivery.canonical_result_max_bytes:
            raise ToolGatewayConflictError("attachment result exceeded its frozen package bound")
        payload = {
            "result": payload,
            "workbench_attachment_delivery": attachment_delivery_facts(delivery),
        }
        values = outcome.model_dump(mode="python", exclude={"outcome_sha256"})
        values.update(payload=payload, canonical_artifact_commits=commits)
        return ToolBackendOutcome.create(**values)

    def _authorize_frozen_call(
        self,
        *,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
        invocation: ToolGatewayInvocation,
        effect_receipt: EffectStartReceipt,
        authorization: ToolAuthorizationDecision,
    ) -> tuple[UnifiedToolDescriptor, ToolEffectStartBindingVerification]:
        descriptor = self._authorize_frozen_identity(
            envelope,
            disclosure,
            invocation,
        )
        if (
            authorization.attempt_ref != invocation.attempt_ref
            or authorization.descriptor_ref != invocation.descriptor_ref
            or authorization.policy_ref != envelope.policy_ref
        ):
            raise ToolGatewayConflictError(
                "tool authorization decision is foreign"
            )
        expected_receipt_ref = effect_receipt_ref(effect_receipt)
        if (
            effect_receipt.kind != "tool"
            or effect_receipt.task_execution_id != invocation.execution_id
            or effect_receipt.authorized_generation != invocation.generation
            or effect_receipt.resulting_generation != invocation.generation
            or effect_receipt.idempotency_key != invocation.idempotency_key
            or effect_receipt.authorization_payload_sha256
            != invocation.effect_authorization_payload_sha256
            or not expected_receipt_ref
        ):
            raise ToolGatewayConflictError(
                "B04 effect-start receipt does not authorize this Attempt"
            )
        descriptor.validate_arguments(invocation.arguments)
        verification = self._verify_protected_effect(
            invocation=invocation,
            effect_receipt=effect_receipt,
            authorization=authorization,
            expected=None,
        )
        return descriptor, verification

    def _verify_protected_effect(
        self,
        *,
        invocation: ToolGatewayInvocation,
        effect_receipt: EffectStartReceipt,
        authorization: ToolAuthorizationDecision,
        expected: ToolEffectStartBindingVerification | None,
    ) -> ToolEffectStartBindingVerification:
        verification = self._effect_start_verifier.verify_tool_effect_start(
            invocation=invocation,
            effect_receipt=effect_receipt,
            authorization=authorization,
        )
        if verification is None or (
            expected is not None and verification != expected
        ):
            raise ToolGatewayConflictError(
                "protected B04/B05 tool effect evidence was not verified"
            )
        return verification

    @staticmethod
    def _authorize_frozen_identity(
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
        invocation: ToolGatewayInvocation,
    ) -> UnifiedToolDescriptor:
        if (
            envelope.execution_id != invocation.execution_id
            or envelope.generation != invocation.generation
            or envelope.envelope_sha256 != invocation.task_envelope_sha256
            or disclosure.execution_id != invocation.execution_id
            or disclosure.generation != invocation.generation
            or disclosure.step_id != invocation.step_id
            or disclosure.envelope_sha256 != envelope.envelope_sha256
            or disclosure.disclosure_sha256
            != invocation.step_disclosure_sha256
        ):
            raise ToolEnvelopeViolation(
                "tool call escaped its task/Step generation envelope"
            )
        descriptor = envelope.descriptor(invocation.descriptor_ref)
        if (
            descriptor is None
            or invocation.descriptor_ref not in disclosure.descriptor_refs
        ):
            raise ToolEnvelopeViolation(
                "tool call was not progressively disclosed"
            )
        if invocation.descriptor_ref in _WEB_INITIAL_RESEARCH_PAIR:
            envelope_refs = frozenset(envelope.descriptor_refs)
            disclosure_refs = frozenset(disclosure.descriptor_refs)
            disclosed_descriptor = next(
                (
                    item
                    for item in disclosure.disclosed_descriptors
                    if item.descriptor_ref == invocation.descriptor_ref
                ),
                None,
            )
            if (
                not _WEB_INITIAL_RESEARCH_PAIR <= envelope_refs
                or not _WEB_INITIAL_RESEARCH_PAIR <= disclosure_refs
                or disclosed_descriptor != descriptor
            ):
                raise ToolEnvelopeViolation(
                    "web dispatch lacks sealed atomic registry provenance"
                )
        if descriptor.health.state is not ToolAvailabilityState.AVAILABLE:
            raise ToolGatewayDormantError("disclosed tool is not healthy")
        return descriptor

    def _ensure_request(
        self,
        *,
        invocation: ToolGatewayInvocation,
        descriptor: UnifiedToolDescriptor,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
        effect_receipt: EffectStartReceipt,
        authorization: ToolAuthorizationDecision,
        effect_verification: ToolEffectStartBindingVerification,
    ) -> GatewayAttemptRecord:
        initial = GatewayAttemptRecord.create(
            invocation=invocation,
            frozen_envelope=envelope,
            frozen_disclosure=disclosure,
            descriptor_sha256=descriptor.descriptor_sha256,
            phase=GatewayAttemptPhase.REQUESTED,
            b04_effect_receipt=effect_receipt,
            authorization=authorization,
            effect_start_verification=effect_verification,
            reservation=None,
            dispatch=None,
            backend_request=None,
            backend_outcome=None,
            no_execution_evidence=None,
            projected_result=None,
            measurement_binding=None,
            call_result_pair=None,
            previous_unknown_pair_ref=None,
            updated_at_unix_ms=self._clock(),
            record_revision=1,
        )
        current = self._ledger.create_if_absent(initial)
        if (
            current.invocation != invocation
            or current.descriptor_sha256 != descriptor.descriptor_sha256
            or current.frozen_envelope != envelope
            or current.frozen_disclosure != disclosure
            or current.b04_effect_receipt != effect_receipt
            or current.authorization != authorization
            or current.effect_start_verification != effect_verification
        ):
            raise ToolGatewayConflictError(
                "Attempt ref or idempotency key was reused for another call"
            )
        if current == initial:
            self._inject_fault("after_request_durable")
        return current

    def _replace(
        self,
        record: GatewayAttemptRecord,
        **updates: Any,
    ) -> GatewayAttemptRecord:
        replacement = record.advance(updated_at_unix_ms=self._clock(), **updates)
        return self._ledger.compare_and_swap(
            expected_sha256=record.record_sha256,
            replacement=replacement,
        )

    def _ensure_reservation(
        self,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
    ) -> GatewayAttemptRecord:
        if record.reservation is not None:
            return record
        decision = self._budget.reserve(
            invocation=record.invocation,
            descriptor=descriptor,
            effect_receipt=record.b04_effect_receipt,
        )
        if isinstance(decision, ToolBudgetReservationRefused):
            refusal = decision.refusal
            if (
                refusal.attempt_ref != record.invocation.attempt_ref
                or refusal.task_envelope_sha256
                != record.invocation.task_envelope_sha256
                or refusal.descriptor_sha256 != descriptor.descriptor_sha256
            ):
                raise ToolGatewayConflictError(
                    "B06 reservation refusal belongs to another Attempt"
                )
            refused = self._replace(
                record,
                phase=GatewayAttemptPhase.RESERVATION_REFUSED,
                reservation_refusal=refusal,
            )
            self._inject_fault("after_reservation_refusal_durable")
            return refused
        if not isinstance(decision, ToolBudgetReservationGranted):
            raise ToolGatewayConflictError(
                "B06 returned an untyped reservation decision"
            )
        reservation = decision.reservation
        reserved = self._replace(
            record,
            phase=GatewayAttemptPhase.RESERVED,
            reservation=reservation,
        )
        self._inject_fault("after_reservation_durable")
        return reserved

    def _close_reservation_refused(
        self,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
    ) -> ToolCallResultPair:
        refusal = record.reservation_refusal
        if (
            record.phase is not GatewayAttemptPhase.RESERVATION_REFUSED
            or refusal is None
        ):
            raise ToolGatewayConflictError(
                "reservation-refused closure lacks its durable B06 decision"
            )
        evidence = self._new_no_execution_evidence(
            record=record,
            evidence_kind=NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED,
            reason_code=refusal.reason_code,
            reservation_refusal_sha256=refusal.refusal_sha256,
        )
        provenance = self._no_execution_provenance(
            record,
            evidence,
            method_ref="durable-budget-reservation-refusal",
        )
        outcome = ToolBackendOutcome.create(
            attempt_ref=record.invocation.attempt_ref,
            result_ref=_stable_ref(
                "b09-tool-result",
                record.invocation.attempt_ref,
                "budget-reservation-refused",
            ),
            state=ToolAttemptState.REJECTED,
            disposition=ToolExecutionDisposition.NOT_EXECUTED,
            executed=False,
            effect=False,
            effect_ref=None,
            outcome_known=True,
            retryable=refusal.retryable,
            retry_after_unix_ms=(self._clock() if refusal.retryable else None),
            receipt_ref=None,
            responsibility_receipt_ref=None,
            measurement_responsibility_receipt_ref=None,
            payload=_typed_web_gateway_terminal_payload(
                descriptor_ref=descriptor.descriptor_ref,
                arguments=record.invocation.arguments,
                status="rejected",
                failure_code="llm.tool_budget.reservation_refused",
                reason_code=refusal.reason_code,
            ),
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=MeasuredBudgetVector.known_zero(),
            measurement_provenance=(provenance,),
            error=ErrorEnvelope(
                code="llm.tool_budget.reservation_refused",
                message="tool execution was not started because budget was refused",
                retryable=refusal.retryable,
                details={"reason_code": refusal.reason_code},
                cause_ref=refusal.refusal_ref,
            ),
            completed_at_unix_ms=self._clock(),
        )
        return self._commit_refusal_outcome(
            record=record,
            descriptor=descriptor,
            outcome=outcome,
            evidence=evidence,
        )

    def _ensure_backend_request(
        self,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
    ) -> GatewayAttemptRecord:
        if record.backend_request is not None:
            return record
        assert record.reservation is not None
        if record.phase is not GatewayAttemptPhase.RESERVED:
            raise ToolGatewayConflictError(
                "backend request can only freeze from a reservation"
            )
        trusted_now = self._wall_clock_high_water.observed_wall_clock_high_water(
            record.invocation.execution_id
        )
        if type(trusted_now) is not int or trusted_now < 0:
            raise ToolGatewayDormantError(
                "tool deadline authority returned an invalid observation"
            )
        backend_request = ToolBackendRequest.create(
            execution_id=record.invocation.execution_id,
            generation=record.invocation.generation,
            step_id=record.invocation.step_id,
            attempt_ref=record.invocation.attempt_ref,
            call_ref=record.invocation.call_ref,
            descriptor_ref=record.invocation.descriptor_ref,
            descriptor_sha256=descriptor.descriptor_sha256,
            arguments=record.invocation.model_dump(mode="json")["arguments"],
            source_artifacts=record.invocation.source_artifacts,
            idempotency_key=record.invocation.idempotency_key,
            effect_receipt_ref=effect_receipt_ref_for(record),
            effect_receipt_sha256=canonical_sha256(
                record.b04_effect_receipt
            ),
            timeout_ms=descriptor.timeout_ms,
            deadline_unix_ms=trusted_now + descriptor.timeout_ms,
        )
        claimed = self._replace(
            record,
            phase=GatewayAttemptPhase.DISPATCH_CLAIMED,
            backend_request=backend_request,
        )
        self._inject_fault("after_dispatch_claim_durable")
        return claimed

    def _record_dispatch(
        self,
        record: GatewayAttemptRecord,
    ) -> GatewayAttemptRecord:
        if record.dispatch is not None:
            return record
        if (
            record.phase is not GatewayAttemptPhase.DISPATCH_CLAIMED
            or record.backend_request is None
            or record.reservation is None
        ):
            raise ToolGatewayConflictError(
                "tool dispatch lacks its frozen request and reservation"
            )
        dispatch = self._budget.record_dispatch(
            invocation=record.invocation,
            reservation=record.reservation,
            effect_receipt=record.b04_effect_receipt,
        )
        dispatched = self._replace(record, dispatch=dispatch)
        self._inject_fault("after_dispatch_durable")
        return dispatched

    def _claim_physical_execution(
        self,
        record: GatewayAttemptRecord,
    ) -> tuple[GatewayAttemptRecord, bool]:
        if record.phase is GatewayAttemptPhase.EXECUTING:
            return record, False
        if record.phase is not GatewayAttemptPhase.DISPATCH_CLAIMED:
            raise ToolGatewayConflictError("Attempt is not dispatch-claimable")
        claimed = self._replace(record, phase=GatewayAttemptPhase.EXECUTING)
        self._inject_fault("after_executing_claim")
        return claimed, True

    def _close_rejected(
        self,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
    ) -> ToolCallResultPair:
        assert record.reservation is not None
        evidence = self._new_no_execution_evidence(
            record=record,
            evidence_kind=NoExecutionEvidenceKind.POLICY_REJECTED,
            reason_code=record.authorization.reason_code,
        )
        usage = MeasuredBudgetVector.known_zero()
        provenance = self._no_execution_provenance(
            record,
            evidence,
            method_ref="durable-policy-rejection",
        )
        error = ErrorEnvelope(
            code=record.authorization.reason_code,
            message="tool execution was rejected by controller policy",
            retryable=False,
            details={
                "decision_receipt_ref": (
                    record.authorization.decision_receipt_ref
                )
            },
            cause_ref=None,
        )
        outcome = ToolBackendOutcome.create(
            attempt_ref=record.invocation.attempt_ref,
            result_ref=_stable_ref(
                "b09-tool-result",
                record.invocation.attempt_ref,
                "rejected",
            ),
            state=ToolAttemptState.REJECTED,
            disposition=ToolExecutionDisposition.NOT_EXECUTED,
            executed=False,
            effect=False,
            effect_ref=None,
            outcome_known=True,
            retryable=False,
            retry_after_unix_ms=None,
            receipt_ref=None,
            responsibility_receipt_ref=None,
            measurement_responsibility_receipt_ref=None,
            payload=_typed_web_gateway_terminal_payload(
                descriptor_ref=descriptor.descriptor_ref,
                arguments=record.invocation.arguments,
                status="rejected",
                failure_code="llm.web_tool.policy_rejected",
                reason_code=record.authorization.reason_code,
            ),
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=usage,
            measurement_provenance=(provenance,),
            error=error,
            completed_at_unix_ms=self._clock(),
        )
        return self._commit_outcome(
            record=self._replace(
                record,
                no_execution_evidence=evidence,
            ),
            descriptor=descriptor,
            outcome=outcome,
            reconciliation_of=None,
        )

    def _close_cancelled_before_physical_dispatch(
        self,
        *,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
        reason_code: str,
    ) -> ToolCallResultPair:
        assert record.reservation is not None
        if record.phase is not GatewayAttemptPhase.DISPATCH_CLAIMED:
            raise ToolGatewayConflictError("no-execution receipt requires an unclaimed physical execution")
        deadline_elapsed = reason_code == "tool_deadline_elapsed"
        error_code = {
            "tool_deadline_elapsed": "llm.tool_deadline_elapsed",
            "tool_previous_outcome_unknown": "llm.tool_previous_outcome_unknown",
        }.get(reason_code, ToolExecutionCancelled.code)
        evidence = self._new_no_execution_evidence(
            record=record,
            evidence_kind=(
                NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH
            ),
            reason_code=reason_code,
        )
        provenance = self._no_execution_provenance(
            record,
            evidence,
            method_ref="durable-pre-dispatch-cancellation",
        )
        payload: JsonValue
        if descriptor.descriptor_ref in _WEB_INITIAL_RESEARCH_PAIR:
            payload = _typed_web_gateway_terminal_payload(
                descriptor_ref=descriptor.descriptor_ref,
                arguments=record.invocation.arguments,
                status="cancelled",
                failure_code=ToolExecutionCancelled.code,
                reason_code=reason_code,
            )
        else:
            payload = {
                "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
                "status": "cancelled",
                "failure_code": ToolExecutionCancelled.code,
                "reason_code": reason_code,
            }
        outcome = ToolBackendOutcome.create(
            attempt_ref=record.invocation.attempt_ref,
            result_ref=_stable_ref(
                "b09-tool-result",
                record.invocation.attempt_ref,
                "cancelled-before-physical-dispatch",
            ),
            state=ToolAttemptState.CANCELLED,
            disposition=ToolExecutionDisposition.NOT_EXECUTED,
            executed=False,
            effect=False,
            effect_ref=None,
            outcome_known=True,
            retryable=deadline_elapsed,
            retry_after_unix_ms=self._clock() if deadline_elapsed else None,
            receipt_ref=None,
            responsibility_receipt_ref=None,
            measurement_responsibility_receipt_ref=None,
            payload=payload,
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=MeasuredBudgetVector.known_zero(),
            measurement_provenance=(provenance,),
            error=ErrorEnvelope(
                code=error_code,
                message="Tool execution did not start: " + reason_code,
                retryable=deadline_elapsed,
                details={"reason_code": reason_code, "stage": "before_execution"},
                cause_ref=None,
            ),
            completed_at_unix_ms=self._clock(),
        )
        return self._commit_outcome(
            record=self._replace(record, no_execution_evidence=evidence),
            descriptor=descriptor,
            outcome=outcome,
            reconciliation_of=None,
        )

    def _close_backend_failure_before_physical_dispatch(
        self,
        *,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
    ) -> ToolCallResultPair:
        assert record.reservation is not None
        if record.phase is not GatewayAttemptPhase.DISPATCH_CLAIMED:
            raise ToolGatewayConflictError(
                "pre-dispatch backend failure requires an unclaimed physical execution"
            )
        reason_code = GenericPackageHostError.code
        evidence = self._new_no_execution_evidence(
            record=record,
            evidence_kind=(
                NoExecutionEvidenceKind.BACKEND_FAILURE_BEFORE_PHYSICAL_DISPATCH
            ),
            reason_code=reason_code,
        )
        provenance = self._no_execution_provenance(
            record,
            evidence,
            method_ref="durable-pre-dispatch-backend-failure",
        )
        outcome = ToolBackendOutcome.create(
            attempt_ref=record.invocation.attempt_ref,
            result_ref=_stable_ref(
                "b09-tool-result",
                record.invocation.attempt_ref,
                "backend-failure-before-physical-dispatch",
            ),
            state=ToolAttemptState.FAILED,
            disposition=ToolExecutionDisposition.NOT_EXECUTED,
            executed=False,
            effect=False,
            effect_ref=None,
            outcome_known=True,
            retryable=False,
            retry_after_unix_ms=None,
            receipt_ref=None,
            responsibility_receipt_ref=None,
            measurement_responsibility_receipt_ref=None,
            payload={
                "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
                "status": "failed",
                "failure_code": reason_code,
                "reason_code": reason_code,
            },
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=MeasuredBudgetVector.known_zero(),
            measurement_provenance=(provenance,),
            error=ErrorEnvelope(
                code=reason_code,
                message="Tool backend failed before physical execution was claimed.",
                retryable=False,
                details={
                    "reason_code": reason_code,
                    "stage": "before_physical_dispatch",
                },
                cause_ref=None,
            ),
            completed_at_unix_ms=self._clock(),
        )
        return self._commit_outcome(
            record=self._replace(record, no_execution_evidence=evidence),
            descriptor=descriptor,
            outcome=outcome,
            reconciliation_of=None,
        )

    def _new_no_execution_evidence(
        self,
        *,
        record: GatewayAttemptRecord,
        evidence_kind: NoExecutionEvidenceKind,
        reason_code: str,
        backend_outcome_sha256: str | None = None,
        reservation_refusal_sha256: str | None = None,
    ) -> NoExecutionEvidence:
        evidence_values: dict[str, Any] = {
            "evidence_ref": _stable_ref(
                "b09-no-execution",
                record.invocation.attempt_ref,
                evidence_kind.value,
                reason_code,
                backend_outcome_sha256 or "gateway",
                reservation_refusal_sha256 or "reservation",
            ),
            "attempt_ref": record.invocation.attempt_ref,
            "evidence_kind": evidence_kind,
            "reason_code": reason_code,
            "authorization_decision_sha256": (
                record.authorization.decision_sha256
            ),
            "b04_effect_receipt_ref": effect_receipt_ref_for(record),
            "backend_outcome_sha256": backend_outcome_sha256,
            "reservation_refusal_sha256": reservation_refusal_sha256,
            "created_at_unix_ms": self._clock(),
        }
        return NoExecutionEvidence(
            **evidence_values,
            evidence_sha256=canonical_sha256(evidence_values),
        )

    def _commit_refusal_outcome(
        self,
        *,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
        outcome: ToolBackendOutcome,
        evidence: NoExecutionEvidence,
    ) -> ToolCallResultPair:
        refusal = record.reservation_refusal
        if (
            refusal is None
            or evidence is None
            or outcome.attempt_ref != record.invocation.attempt_ref
            or outcome.executed is not False
            or outcome.effect is not False
            or evidence.evidence_kind
            is not NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED
            or evidence.reservation_refusal_sha256 != refusal.refusal_sha256
        ):
            raise ToolGatewayConflictError(
                "budget-refused outcome lacks its exact no-execution proof"
            )
        _assert_no_execution_evidence_matches_outcome(
            record,
            outcome,
            no_execution_evidence=evidence,
        )
        _validate_outcome_provenance_origin(
            record=record,
            descriptor=descriptor,
            outcome=outcome,
            no_execution_evidence=evidence,
        )
        canonical = CanonicalToolOutcome.create(
            attempt_ref=outcome.attempt_ref,
            result_ref=outcome.result_ref,
            attempt_state=outcome.state,
            disposition=outcome.disposition,
            executed=outcome.executed,
            effect=outcome.effect,
            effect_ref=outcome.effect_ref,
            outcome_known=outcome.outcome_known,
            idempotency_key=record.invocation.idempotency_key,
            retryable=outcome.retryable,
            retry_after_unix_ms=outcome.retry_after_unix_ms,
            receipt_ref=outcome.receipt_ref,
            responsibility_receipt_ref=None,
            payload=outcome.model_dump(mode="json")["payload"],
            media_type=outcome.media_type,
            encoding=outcome.encoding,
            cumulative_usage=outcome.cumulative_usage,
            measurement_provenance=outcome.measurement_provenance,
            error=outcome.error,
            completed_at_unix_ms=outcome.completed_at_unix_ms,
            canonical_artifact_commits=outcome.canonical_artifact_commits,
        )
        projected = self._projector.project(
            execution_id=record.invocation.execution_id,
            owner=record.invocation.owner,
            generation=record.invocation.generation,
            created_sequence=record.b04_effect_receipt.committed_sequence,
            call_ref=record.invocation.call_ref,
            descriptor=descriptor,
            outcome=canonical,
            include_projection_usage=False,
        )
        self._inject_fault("after_canonical_artifact")
        prepared = self._replace(
            record,
            phase=GatewayAttemptPhase.RESULT_COMMITTED,
            backend_outcome=outcome,
            no_execution_evidence=evidence,
            projected_result=projected,
        )
        self._inject_fault("after_result_committed")
        return self._finish_result_committed(prepared)

    def _unknown_after_claim(
        self,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
        *,
        reason_code: str | None = None,
    ) -> ToolBackendOutcome:
        receipt_ref = _stable_ref(
            "b09-tool-responsibility",
            record.invocation.attempt_ref,
            descriptor.descriptor_sha256,
        )
        usage = MeasuredBudgetVector.unknown_all()
        provenance_values: dict[str, Any] = {
            "schema_version": "1.0",
            "authority_ref": descriptor.origin.execution_authority_ref,
            "source_kind": _source_kind(descriptor),
            "source_receipt_ref": receipt_ref,
            "source_receipt_sha256": canonical_sha256(
                {
                    "attempt_ref": record.invocation.attempt_ref,
                    "state": "outcome_unknown",
                }
            ),
            "attempt_ref": record.invocation.attempt_ref,
            "generation": record.invocation.generation,
            "method_ref": "query-after-durable-execution-claim",
            "measured_at_unix_ms": self._clock(),
            "cumulative": True,
        }
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            **provenance_values,
        )
        return ToolBackendOutcome.create(
            attempt_ref=record.invocation.attempt_ref,
            result_ref=_stable_ref(
                "b09-tool-result",
                record.invocation.attempt_ref,
                "outcome-unknown",
            ),
            state=ToolAttemptState.OUTCOME_UNKNOWN,
            disposition=ToolExecutionDisposition.OUTCOME_UNKNOWN,
            executed=None,
            effect=None,
            effect_ref=None,
            outcome_known=False,
            retryable=True,
            retry_after_unix_ms=self._clock() + 1_000,
            receipt_ref=receipt_ref,
            responsibility_receipt_ref=receipt_ref,
            measurement_responsibility_receipt_ref=receipt_ref,
            payload=_typed_web_gateway_terminal_payload(
                descriptor_ref=descriptor.descriptor_ref,
                arguments=record.invocation.arguments,
                status="outcome_unknown",
                failure_code="llm.web_tool.outcome_unknown",
                reason_code=reason_code,
            ),
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=usage,
            measurement_provenance=(provenance,),
            error=ErrorEnvelope(
                code="llm.tool_outcome_unknown",
                message=("Tool execution result is unknown; verify the result before repeating an effect."
                         + (" Reason: " + reason_code if reason_code else "")),
                retryable=True,
                details={"descriptor_ref": descriptor.descriptor_ref},
                cause_ref=None,
            ),
            completed_at_unix_ms=self._clock(),
        )

    def _commit_outcome(
        self,
        *,
        record: GatewayAttemptRecord,
        descriptor: UnifiedToolDescriptor,
        outcome: ToolBackendOutcome,
        reconciliation_of: ToolCallResultPair | None,
    ) -> ToolCallResultPair:
        record = self._latest_attachment_record(record)
        outcome = self._bind_attachment_outcome(record, descriptor, outcome)
        if outcome.attempt_ref != record.invocation.attempt_ref:
            raise ToolGatewayConflictError("backend closed another Attempt")
        no_execution_evidence = record.no_execution_evidence
        if outcome.executed is False and no_execution_evidence is None:
            outcome_reason_code = _backend_no_execution_reason_code(outcome)
            if (
                outcome_reason_code is None
                or outcome.state is ToolAttemptState.REJECTED
                or not outcome.outcome_known
            ):
                raise ToolGatewayConflictError(
                    "backend not-executed outcome lacks a typed failure proof"
                )
            no_execution_evidence = self._new_no_execution_evidence(
                record=record,
                evidence_kind=(
                    NoExecutionEvidenceKind.BACKEND_CONFIRMED_NOT_STARTED
                ),
                reason_code=outcome_reason_code,
                backend_outcome_sha256=outcome.outcome_sha256,
            )
        _assert_no_execution_evidence_matches_outcome(
            record,
            outcome,
            no_execution_evidence=no_execution_evidence,
        )
        _validate_outcome_provenance_origin(
            record=record,
            descriptor=descriptor,
            outcome=outcome,
            no_execution_evidence=no_execution_evidence,
        )
        canonical = CanonicalToolOutcome.create(
            attempt_ref=outcome.attempt_ref,
            result_ref=outcome.result_ref,
            attempt_state=outcome.state,
            disposition=outcome.disposition,
            executed=outcome.executed,
            effect=outcome.effect,
            effect_ref=outcome.effect_ref,
            outcome_known=outcome.outcome_known,
            idempotency_key=record.invocation.idempotency_key,
            retryable=outcome.retryable,
            retry_after_unix_ms=outcome.retry_after_unix_ms,
            receipt_ref=outcome.receipt_ref,
            responsibility_receipt_ref=(
                outcome.responsibility_receipt_ref
            ),
            payload=outcome.model_dump(mode="json")["payload"],
            media_type=outcome.media_type,
            encoding=outcome.encoding,
            cumulative_usage=outcome.cumulative_usage,
            measurement_provenance=outcome.measurement_provenance,
            error=outcome.error,
            completed_at_unix_ms=outcome.completed_at_unix_ms,
            canonical_artifact_commits=outcome.canonical_artifact_commits,
        )
        projection_usage_enabled = (
            reconciliation_of is None
            or (
                reconciliation_of.measurement_binding is not None
                and _uses_projection_measurement(reconciliation_of.measurement_binding)
            )
        )
        projected = self._projector.project(
            execution_id=record.invocation.execution_id,
            owner=record.invocation.owner,
            generation=record.invocation.generation,
            created_sequence=record.b04_effect_receipt.committed_sequence,
            call_ref=record.invocation.call_ref,
            descriptor=descriptor,
            outcome=canonical,
            previous_bundle=(
                reconciliation_of.projected_result.artifact_bundle
                if reconciliation_of is not None and projection_usage_enabled
                else None
            ),
            previous_canonical_artifact_commits=(
                reconciliation_of.projected_result.canonical_artifact_commits
                if reconciliation_of is not None and projection_usage_enabled else ()
            ),
            include_projection_usage=projection_usage_enabled,
        )
        self._inject_fault("after_canonical_artifact")
        binding = self._measurement_binding(
            record=record,
            projected=projected,
            outcome=outcome,
            no_execution_evidence=no_execution_evidence,
            previous_pair=reconciliation_of,
        )
        prepared = self._replace(
            record,
            phase=GatewayAttemptPhase.RESULT_COMMITTED,
            backend_outcome=outcome,
            no_execution_evidence=no_execution_evidence,
            projected_result=projected,
            measurement_binding=binding,
            previous_unknown_pair_ref=(
                reconciliation_of.pair_ref
                if reconciliation_of is not None
                else record.previous_unknown_pair_ref
            ),
        )
        self._inject_fault("after_result_committed")
        return self._finish_result_committed(prepared)

    def _finish_result_committed(
        self,
        record: GatewayAttemptRecord,
    ) -> ToolCallResultPair:
        projected = record.projected_result
        binding = record.measurement_binding
        outcome = record.backend_outcome
        if record.reservation_refusal is not None:
            if (
                record.phase is not GatewayAttemptPhase.RESULT_COMMITTED
                or projected is None
                or outcome is None
                or binding is not None
            ):
                raise ToolGatewayConflictError(
                    "refused result is missing its durable closure facts"
                )
            self._assert_atomic_web_terminal_authority(record)
            accounting = ToolReservationRefusedAccounting(
                refusal=record.reservation_refusal
            )
            pair_values: dict[str, Any] = {
                "call_ref": record.invocation.call_ref,
                "attempt_ref": record.invocation.attempt_ref,
                "request_sha256": record.invocation.request_sha256,
                "projected_result": projected,
                "b04_effect_receipt_ref": effect_receipt_ref_for(record),
                "b04_effect_receipt_sha256": canonical_sha256(
                    record.b04_effect_receipt
                ),
                "accounting": accounting,
                "no_execution_evidence": record.no_execution_evidence,
                "reconciliation_of_pair_ref": None,
                "pair_ref": _stable_ref(
                    "b09-call-result-pair",
                    record.invocation.call_ref,
                    projected.projected_result_sha256,
                ),
            }
            pair = ToolCallResultPair(
                **pair_values,
                pair_sha256=canonical_sha256(pair_values),
            )
            terminal = self._replace(
                record,
                phase=GatewayAttemptPhase.TERMINAL,
                call_result_pair=pair,
            )
            self._inject_fault("after_pair_durable")
            assert terminal.call_result_pair is not None
            return terminal.call_result_pair
        if (
            record.phase is not GatewayAttemptPhase.RESULT_COMMITTED
            or record.reservation is None
            or projected is None
            or binding is None
            or outcome is None
        ):
            raise ToolGatewayConflictError(
                "result-committed Attempt is missing durable closure facts"
            )
        self._assert_atomic_web_terminal_authority(record)
        reconciliation_of: ToolCallResultPair | None = None
        if record.previous_unknown_pair_ref is not None:
            if (
                record.call_result_pair is None
                or record.call_result_pair.pair_ref
                != record.previous_unknown_pair_ref
            ):
                raise ToolGatewayConflictError(
                    "reconciliation lost its previous unknown pair"
                )
            reconciliation_of = record.call_result_pair
        settlement = self._budget.settle(
            invocation=record.invocation,
            projected_result=projected,
            measurement_binding=binding,
            reservation=record.reservation,
            no_execution_evidence=record.no_execution_evidence,
            reconciliation_of=(
                reconciliation_of.settlement
                if reconciliation_of is not None
                else None
            ),
        )
        self._inject_fault("after_settlement")
        accounting = ToolSettledAccounting(
            measurement_binding=binding,
            settlement=settlement,
        )
        pair_values: dict[str, Any] = {
            "call_ref": record.invocation.call_ref,
            "attempt_ref": record.invocation.attempt_ref,
            "request_sha256": record.invocation.request_sha256,
            "projected_result": projected,
            "b04_effect_receipt_ref": effect_receipt_ref_for(record),
            "b04_effect_receipt_sha256": canonical_sha256(
                record.b04_effect_receipt
            ),
            "accounting": accounting,
            "no_execution_evidence": record.no_execution_evidence,
            "reconciliation_of_pair_ref": (
                reconciliation_of.pair_ref
                if reconciliation_of is not None
                else None
            ),
            "pair_ref": _stable_ref(
                "b09-call-result-pair",
                record.invocation.call_ref,
                projected.projected_result_sha256,
            ),
        }
        pair = ToolCallResultPair(
            **pair_values,
            pair_sha256=canonical_sha256(pair_values),
        )
        phase = (
            GatewayAttemptPhase.OUTCOME_UNKNOWN
            if settlement.terminal_state == "unknown_liability"
            else GatewayAttemptPhase.TERMINAL
        )
        terminal = self._replace(
            record,
            phase=phase,
            call_result_pair=pair,
        )
        self._inject_fault("after_pair_durable")
        assert terminal.call_result_pair is not None
        return terminal.call_result_pair

    @staticmethod
    def _assert_atomic_web_terminal_authority(record: GatewayAttemptRecord) -> None:
        descriptor_ref = record.invocation.descriptor_ref
        if descriptor_ref not in _WEB_INITIAL_RESEARCH_PAIR:
            return
        envelope_refs = frozenset(record.frozen_envelope.descriptor_refs)
        disclosure_refs = frozenset(record.frozen_disclosure.descriptor_refs)
        envelope_descriptor = record.frozen_envelope.descriptor(descriptor_ref)
        disclosure_descriptor = next(
            (
                item
                for item in record.frozen_disclosure.disclosed_descriptors
                if item.descriptor_ref == descriptor_ref
            ),
            None,
        )
        if (
            not _WEB_INITIAL_RESEARCH_PAIR <= envelope_refs
            or not _WEB_INITIAL_RESEARCH_PAIR <= disclosure_refs
            or envelope_descriptor is None
            or disclosure_descriptor != envelope_descriptor
            or envelope_descriptor.descriptor_sha256 != record.descriptor_sha256
        ):
            raise ToolGatewayConflictError(
                "web terminal closure lost sealed atomic registry provenance"
            )

    def _measurement_binding(
        self,
        *,
        record: GatewayAttemptRecord,
        projected: ProjectedToolResult,
        outcome: ToolBackendOutcome,
        no_execution_evidence: NoExecutionEvidence | None,
        previous_pair: ToolCallResultPair | None = None,
    ) -> UsageMeasurementBinding:
        assert record.reservation is not None
        no_execution = no_execution_evidence
        usage = outcome.cumulative_usage
        provenance = outcome.measurement_provenance
        if previous_pair is None or (
            previous_pair.measurement_binding is not None
            and _uses_projection_measurement(previous_pair.measurement_binding)
        ):
            usage, provenance = _tool_projection_measurement(
                outcome=outcome,
                projected=projected,
                previous_pair=previous_pair,
            )
        if projected.lossless_measurement != usage:
            raise ToolGatewayConflictError("tool result and budget measurement disagree")
        values: dict[str, Any] = {
            "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
            "authority_ref": _TOOL_GATEWAY_AUTHORITY_REF,
            "execution_id": record.invocation.execution_id,
            "generation": record.invocation.generation,
            "reservation_id": record.reservation.reservation_id,
            "reservation_sha256": record.reservation.reservation_sha256,
            "dispatch_ref": (
                record.dispatch.dispatch_ref if record.dispatch is not None else None
            ),
            "dispatch_sha256": (
                record.dispatch.dispatch_sha256 if record.dispatch is not None else None
            ),
            "effect_receipt_ref": effect_receipt_ref_for(record),
            "effect_receipt_sha256": canonical_sha256(
                record.b04_effect_receipt
            ),
            "attempt_ref": record.invocation.attempt_ref,
            "result_ref": outcome.result_ref,
            "result_sha256": projected.projected_result_sha256,
            "cumulative_usage": usage,
            "provenance": provenance,
            "no_execution_evidence_ref": (
                no_execution.evidence_ref if no_execution is not None else None
            ),
            "no_execution_evidence_sha256": (
                no_execution.evidence_sha256 if no_execution is not None else None
            ),
            "responsibility_receipt_ref": (
                previous_pair.settlement.responsibility_receipt_ref
                if previous_pair is not None
                else outcome.measurement_responsibility_receipt_ref
            ),
        }
        return create_with_digests(
            UsageMeasurementBinding, digest_fields=("binding_sha256",),
            **values,
        )

    def _no_execution_provenance(
        self,
        record: GatewayAttemptRecord,
        evidence: NoExecutionEvidence,
        *,
        method_ref: str,
    ) -> MeasurementProvenance:
        values: dict[str, Any] = {
            "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
            "authority_ref": _TOOL_GATEWAY_AUTHORITY_REF,
            "source_kind": MeasurementSourceKind.LOCAL_NO_EXECUTION,
            "source_receipt_ref": evidence.evidence_ref,
            "source_receipt_sha256": evidence.evidence_sha256,
            "attempt_ref": record.invocation.attempt_ref,
            "generation": record.invocation.generation,
            "method_ref": method_ref,
            "measured_at_unix_ms": self._clock(),
            "cumulative": True,
        }
        return create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            **values,
        )

    def _inject_fault(self, stage: str) -> None:
        if self._fault_injector is not None:
            self._fault_injector(stage)


def _b09_startup_recovery_writer_is_exact(
    gateway: object,
    *,
    store: object,
    execution_id: str,
    source_head_sha256: str,
) -> bool:
    from ..admission import _b04_b09_gateway_recovery_is_current

    ledger = getattr(gateway, "_ledger", None)
    if (
        type(gateway) is not UnifiedToolExecutionGateway
        or type(store) is not TaskExecutionStore
        or type(ledger) is not B03DurableToolAttemptLedger
        or ledger._store is not store
        or ledger._execution_id != execution_id
        or not _b04_b09_gateway_recovery_is_current(gateway, execution_id)
    ):
        return False
    head = store.load_head(execution_id)
    return bool(
        head.transaction_sha256 == source_head_sha256
        and ledger.list_open_attempts()
    )


def tool_terminal_cursor_binding(pair: ToolCallResultPair) -> object:
    """Build the neutral B05-A3 binding without making Steps import Tools."""

    from ..steps import (
        ToolReservationRefusalCursorBinding,
        ToolTerminalCursorBinding,
        ToolTerminalReservationRefusedAccounting,
        ToolTerminalSettledAccounting,
    )

    projected = pair.projected_result
    bundle = projected.artifact_bundle
    if pair.reservation_refusal is not None:
        refusal = pair.reservation_refusal
        accounting: object = ToolTerminalReservationRefusedAccounting(
            refusal=ToolReservationRefusalCursorBinding.model_validate(
                refusal.model_dump(mode="python")
            )
        )
    else:
        measurement = pair.measurement_binding
        settlement = pair.settlement
        if measurement is None or settlement is None:
            raise ToolGatewayConflictError(
                "settled pair lacks its exact accounting facts"
            )
        accounting = ToolTerminalSettledAccounting(
            measurement_binding=measurement,
            measurement_verification=settlement.measurement_verification,
            settlement=settlement,
        )
    values: dict[str, Any] = {
        "schema_version": TOOL_GATEWAY_SCHEMA_VERSION,
        "attempt_ref": pair.attempt_ref,
        "result": projected.result,
        "result_envelope_sha256": canonical_sha256(projected.result),
        "projected_result_sha256": projected.projected_result_sha256,
        "canonical_artifact": bundle.descriptor.artifact,
        "model_projection_artifact": bundle.model.artifact,
        "ledger_projection_artifact": bundle.ledger.artifact,
        "ui_projection_artifact": bundle.ui_diagnostic.artifact,
        "b04_effect_receipt_ref": pair.b04_effect_receipt_ref,
        "b04_effect_receipt_sha256": pair.b04_effect_receipt_sha256,
        "accounting": accounting,
        "call_result_pair_ref": pair.pair_ref,
        "call_result_pair_sha256": pair.pair_sha256,
    }
    return ToolTerminalCursorBinding(
        **values,
        binding_sha256=canonical_sha256(values),
    )


class B05ToolExecutionPortAdapter:
    """B05 port over the unified gateway; model inputs never choose authority."""

    def __init__(
        self,
        *,
        gateway: UnifiedToolExecutionGateway,
        envelope: TaskToolEnvelope,
        disclosure: StepToolDisclosure,
        call_factory: StepToolCallFactory,
    ) -> None:
        self._gateway = gateway
        self._envelope = envelope
        self._disclosure = disclosure
        self._call_factory = call_factory

    def reconcile(self, *, attempt_id: str) -> object:
        from ..steps import (
            ProviderReconcileState,
            ToolInvocationRequest,
            ToolReconcileResult,
        )

        record = self._gateway.read_attempt(attempt_id)
        if record is None:
            return ToolReconcileResult(
                state=ProviderReconcileState.NOT_STARTED,
                result=None,
            )
        pair = self._gateway.reconcile(
            envelope=self._envelope,
            disclosure=self._disclosure,
            attempt_ref=attempt_id,
        )
        pair = self._gateway.complete_unknown_result(pair)
        request = ToolInvocationRequest(
            step_id=record.invocation.step_id,
            tool_ref=record.invocation.descriptor_ref,
            arguments=record.invocation.model_dump(mode="json")["arguments"],
        )
        result = self._step_result(
            pair=pair,
            request_sha256=canonical_sha256(request),
        )
        state = (
            ProviderReconcileState.COMPLETED
            if result.state == "completed"
            else ProviderReconcileState.OUTCOME_UNKNOWN
        )
        return ToolReconcileResult(state=state, result=result)

    def dispatch_claimed(
        self,
        *,
        request: object,
        attempt_id: str,
        claim: EffectStartReceipt,
    ) -> object:
        invocation, authorization = self._call_factory.prepare_call(
            request=request,
            attempt_ref=attempt_id,
            effect_receipt=claim,
            envelope=self._envelope,
            disclosure=self._disclosure,
        )
        pair = self._gateway.execute(
            envelope=self._envelope,
            disclosure=self._disclosure,
            invocation=invocation,
            effect_receipt=claim,
            authorization=authorization,
        )
        pair = self._gateway.complete_unknown_result(pair)
        return self._step_result(
            pair=pair,
            request_sha256=canonical_sha256(request),
        )

    @staticmethod
    def _step_result(
        *,
        pair: ToolCallResultPair,
        request_sha256: str,
    ) -> object:
        from ..steps import ToolExecutionResult

        completed = pair.projected_result.result.outcome_known
        return ToolExecutionResult(
            attempt_id=pair.attempt_ref,
            request_sha256=request_sha256,
            state="completed" if completed else "outcome_unknown",
            receipt_ref=pair.b04_effect_receipt_ref,
            result_sha256=pair.pair_sha256,
            terminal_binding=tool_terminal_cursor_binding(pair),
        )


def _source_kind(descriptor: UnifiedToolDescriptor) -> MeasurementSourceKind:
    source = descriptor.origin.source_kind.value
    if source == "tool_package":
        return MeasurementSourceKind.PACKAGE_HOST_RECEIPT
    if source == "mcp":
        return MeasurementSourceKind.MCP_RECEIPT
    return MeasurementSourceKind.TOOL_RECEIPT


def _validate_outcome_provenance_origin(
    *,
    record: GatewayAttemptRecord,
    descriptor: UnifiedToolDescriptor,
    outcome: ToolBackendOutcome,
    no_execution_evidence: NoExecutionEvidence | None,
) -> None:
    provenance = outcome.measurement_provenance
    local = tuple(
        item
        for item in provenance
        if item.source_kind is MeasurementSourceKind.LOCAL_NO_EXECUTION
    )
    if local:
        evidence = no_execution_evidence
        terminal = (
            None
            if evidence is None
            else _LOCAL_NO_EXECUTION_TERMINALS.get(evidence.evidence_kind)
        )
        if (
            len(local) != len(provenance)
            or len(local) != 1
            or evidence is None
            or evidence.attempt_ref != outcome.attempt_ref
            or outcome.disposition is not ToolExecutionDisposition.NOT_EXECUTED
            or outcome.executed is not False
            or outcome.effect is not False
            or outcome.effect_ref is not None
            or not outcome.outcome_known
            or local[0].authority_ref != _TOOL_GATEWAY_AUTHORITY_REF
            or local[0].source_receipt_ref != evidence.evidence_ref
            or local[0].source_receipt_sha256 != evidence.evidence_sha256
            or terminal is None
            or outcome.state is not terminal[0]
            or local[0].method_ref != terminal[1]
        ):
            raise ToolGatewayConflictError(
                "local no-execution provenance was not issued by this gateway"
            )
        return
    expected_source_kind = _source_kind(descriptor)
    expected_authority_ref = descriptor.origin.execution_authority_ref
    if any(
        item.source_kind is not expected_source_kind
        or item.authority_ref != expected_authority_ref
        for item in provenance
    ):
        raise ToolGatewayConflictError(
            "tool outcome provenance differs from its frozen descriptor origin"
        )


def _assert_no_execution_evidence_matches_outcome(
    record: GatewayAttemptRecord,
    outcome: ToolBackendOutcome,
    *,
    no_execution_evidence: NoExecutionEvidence | None,
) -> None:
    evidence = no_execution_evidence
    if (outcome.executed is False) != (evidence is not None):
        raise ToolGatewayConflictError(
            "no-execution evidence does not match backend execution fact"
        )
    if evidence is None:
        return
    if (
        evidence.attempt_ref != outcome.attempt_ref
        or evidence.authorization_decision_sha256
        != record.authorization.decision_sha256
        or evidence.b04_effect_receipt_ref != effect_receipt_ref_for(record)
    ):
        raise ToolGatewayConflictError(
            "no-execution evidence is not bound to its exact outcome"
        )
    if evidence.evidence_kind is NoExecutionEvidenceKind.POLICY_REJECTED:
        valid = bool(
            not record.authorization.allowed
            and evidence.reason_code == record.authorization.reason_code
            and outcome.error is not None
            and outcome.error.code == evidence.reason_code
            and outcome.state is ToolAttemptState.REJECTED
            and evidence.backend_outcome_sha256 is None
        )
    elif (
        evidence.evidence_kind
        is NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED
    ):
        refusal = record.reservation_refusal
        valid = bool(
            record.authorization.allowed
            and record.reservation is None
            and refusal is not None
            and evidence.reason_code == refusal.reason_code
            and evidence.reservation_refusal_sha256
            == refusal.refusal_sha256
            and outcome.state is ToolAttemptState.REJECTED
            and outcome.error is not None
            and outcome.error.code == "llm.tool_budget.reservation_refused"
            and outcome.error.cause_ref == refusal.refusal_ref
            and evidence.backend_outcome_sha256 is None
        )
    elif (
        evidence.evidence_kind
        is NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH
    ):
        valid = bool(
            record.authorization.allowed
            and outcome.state is ToolAttemptState.CANCELLED
            and (outcome.error is None or outcome.error.code in {
                ToolExecutionCancelled.code, "llm.tool_deadline_elapsed",
                "llm.tool_previous_outcome_unknown",
            })
            and isinstance(outcome.payload, Mapping)
            and outcome.payload.get("failure_code")
            == ToolExecutionCancelled.code
            and (
                outcome.payload.get("reason_code")
                or outcome.payload.get("policy_reason_code")
            )
            == evidence.reason_code
            and evidence.backend_outcome_sha256 is None
        )
    elif (
        evidence.evidence_kind
        is NoExecutionEvidenceKind.BACKEND_FAILURE_BEFORE_PHYSICAL_DISPATCH
    ):
        valid = bool(
            record.authorization.allowed
            and outcome.state is ToolAttemptState.FAILED
            and outcome.disposition is ToolExecutionDisposition.NOT_EXECUTED
            and outcome.outcome_known
            and outcome.error is not None
            and outcome.error.code == GenericPackageHostError.code
            and isinstance(outcome.payload, Mapping)
            and outcome.payload.get("failure_code") == evidence.reason_code
            and outcome.payload.get("reason_code") == evidence.reason_code
            and evidence.reason_code == GenericPackageHostError.code
            and evidence.backend_outcome_sha256 is None
        )
    else:
        valid = bool(
            record.authorization.allowed
            and outcome.state in {
                ToolAttemptState.CANCELLED,
                ToolAttemptState.FAILED,
            }
            and _backend_no_execution_reason_code(outcome)
            == evidence.reason_code
            and evidence.backend_outcome_sha256 == outcome.outcome_sha256
        )
    if not valid:
        raise ToolGatewayConflictError(
            "no-execution reason cannot be reinterpreted for this outcome"
        )


def _backend_no_execution_reason_code(
    outcome: ToolBackendOutcome,
) -> str | None:
    if outcome.error is not None:
        return outcome.error.code
    if outcome.state is not ToolAttemptState.CANCELLED:
        return None
    payload = outcome.payload
    if not isinstance(payload, Mapping):
        return None
    code = payload.get("failure_code")
    return code if isinstance(code, str) and code else None


def compose_b09_b06_verifier_ports(
    *,
    ledger: DurableToolAttemptLedger | None = None,
    store: TaskExecutionStore | None = None,
    lifecycle_reader: object | None = None,
) -> dict[str, object]:
    """Build typed verifier ports without granting production readiness.

    The routed form requires the exact canonical B04 controller and store.  It
    remains a contract/test composition dependency until the unique v2
    production composer and ContextAuthority exist.
    """

    if ledger is not None:
        if store is not None:
            raise ValueError("compose exactly one tool verification source")
        raise ToolGatewayDormantError(
            "single-ledger verifier composition is test-only; construct its "
            "typed verifier directly"
        )
    if store is None:
        raise ValueError("task-routed tool verification requires the Task store")
    if lifecycle_reader is None:
        raise ValueError(
            "task-routed tool verification requires the lifecycle reader"
        )
    router = B03TaskRoutedToolVerifierPorts(
        store=store,
        lifecycle_reader=lifecycle_reader,
    )
    return {
        "dispatch_binding_verifier": router,
        "progress_binding_verifier": router,
        "usage_measurement_verifier": router,
    }


__all__ = [
    "B03DurableToolAttemptLedger",
    "B03TaskRoutedToolVerifierPorts",
    "B04ToolEffectStartVerifier",
    "B06ToolBudgetAuthority",
    "B05ToolExecutionPortAdapter",
    "DurableToolAttemptLedger",
    "GatewayAttemptPhase",
    "GatewayAttemptRecord",
    "InMemoryToolAttemptLedger",
    "InMemoryToolBudgetAuthority",
    "NoExecutionEvidence",
    "NoExecutionEvidenceKind",
    "ToolAuthorizationDecision",
    "ToolBackendOutcome",
    "ToolBackendRequest",
    "ToolBudgetAuthority",
    "ToolBudgetDispatchBinding",
    "ToolBudgetReservationBinding",
    "ToolCallResultPair",
    "ToolDispatchBindingVerifier",
    "ToolExecutionBackend",
    "ToolEffectStartBindingVerification",
    "ToolEffectStartVerifier",
    "ToolGatewayConflictError",
    "ToolGatewayDormantError",
    "ToolGatewayError",
    "ToolGatewayInjectedCrash",
    "ToolGatewayInvocation",
    "StepToolCallFactory",
    "ToolProgressBindingVerifier",
    "ToolUsageMeasurementVerifier",
    "UnifiedToolExecutionGateway",
    "compose_b09_b06_verifier_ports",
    "effect_receipt_ref",
    "tool_terminal_cursor_binding",
]
