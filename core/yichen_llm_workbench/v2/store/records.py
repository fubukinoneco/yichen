from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
import hashlib
import json
from typing import Any, Literal, TypeAlias

from pydantic import (
    Field,
    JsonValue,
    TypeAdapter,
    ValidationInfo,
    field_validator,
    model_validator,
)

from ..contracts import (
    ArtifactRef,
    ChildResultRecord,
    FinalLedgerRecord,
    RequiredTrue,
    WorkbenchV2Contract,
    _freeze_json_containers,
    _is_runtime_accepted_contract,
    canonical_json_bytes,
    canonical_sha256,
)
from ..identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from ..timing_diagnostics import record_probe_metric
from .events import LedgerEvent, LIFECYCLE_COMMAND_COMMITTED_EVENT


STORE_SCHEMA_VERSION: Literal["2.0"] = "2.0"
ZERO_SHA256 = "0" * 64
DEFAULT_MAX_TRANSACTION_BYTES = 2 * 1024 * 1024
DEFAULT_MAX_CHECKPOINT_BYTES = 512 * 1024
DEFAULT_MAX_ARTIFACT_BYTES = 64 * 1024 * 1024
_TRANSACTION_BEFORE_EVENTS = ("committed_at_unix_ms",)
_TRANSACTION_AFTER_EVENTS = (
    "generation", "idempotency_key", "idempotency_payload_sha256", "ledger_id",
    "ledger_kind", "previous_transaction_sha256", "schema_version", "sequence",
)


class RecoveryDisposition(StrEnum):
    CLEAN = "clean"
    HEAD_REBUILT = "head_rebuilt"
    ORPHAN_ADOPTED = "orphan_adopted"
    TAIL_REPAIRED = "tail_repaired"


class LedgerHead(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    ledger_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    ledger_kind: str = Field(
        min_length=1,
        max_length=64,
        pattern=r"^[a-z][a-z0-9_]*$",
    )
    sequence: int = Field(ge=0)
    transaction_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_head(self) -> "LedgerHead":
        if (self.sequence == 0) != (self.transaction_sha256 is None):
            raise ValueError("empty ledger head and transaction digest must agree")
        return self


def _transaction_digest_payload(payload: dict[str, Any]) -> dict[str, Any]:
    copied = dict(payload)
    copied.pop("transaction_sha256", None)
    return copied


@dataclass(frozen=True, slots=True)
class _PreparedLedgerEvents:
    events: tuple[LedgerEvent, ...]
    idempotency_payload_sha256: str
    encoded: bytes


@dataclass(slots=True)
class _TransactionCreationContext:
    target: "LedgerTransaction"
    prepared_events: _PreparedLedgerEvents
    encoded: bytes | None = None


@dataclass(frozen=True, slots=True)
class _PreparedLedgerTransaction:
    transaction: "LedgerTransaction"
    encoded: bytes
    idempotency_payload_sha256: str
    transaction_sha256: str


def _prepare_ledger_events(
    events: tuple[LedgerEvent, ...],
) -> _PreparedLedgerEvents:
    if not isinstance(events, tuple):
        events = TypeAdapter(tuple[LedgerEvent, ...]).validate_python(events, strict=True)
    accepted = tuple(
        event
        if type(event) is LedgerEvent and _is_runtime_accepted_contract(event)
        else LedgerEvent.model_validate(
            event.model_dump(mode="python")
            if isinstance(event, LedgerEvent)
            else event
        )
        for event in events
    )
    wire = _freeze_json_containers([event.model_dump(mode="json") for event in accepted])
    encoded = canonical_json_bytes(wire)
    return _PreparedLedgerEvents(
        events=accepted,
        idempotency_payload_sha256=hashlib.sha256(encoded).hexdigest(),
        encoded=encoded,
    )


def _transaction_envelope(metadata: dict[str, Any], events: bytes) -> tuple[bytes, ...]:
    if set(metadata) != set(_TRANSACTION_BEFORE_EVENTS + _TRANSACTION_AFTER_EVENTS):
        raise ValueError("transaction metadata fields do not match the fixed wire version")
    # Each object is ordered explicitly; strip only its known outer braces.
    before, after = (
        json.dumps(
            {name: metadata[name] for name in names}, ensure_ascii=False,
            separators=(",", ":"), allow_nan=False,
        ).encode("utf-8")
        for names in (_TRANSACTION_BEFORE_EVENTS, _TRANSACTION_AFTER_EVENTS)
    )
    record_probe_metric("store.transaction-envelope-group-encodings", units=2)
    record_probe_metric("store.transaction-envelope-group-output-bytes", units=len(before) + len(after))
    return before[:-1], b',"events":', events, b",", after[1:-1]


class LedgerTransaction(WorkbenchV2Contract):
    schema_version: Literal["2.0", "2.1"]
    ledger_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    ledger_kind: str = Field(
        min_length=1,
        max_length=64,
        pattern=r"^[a-z][a-z0-9_]*$",
    )
    sequence: int = Field(ge=1)
    previous_transaction_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    generation: int = Field(ge=0)
    idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=r"^[!-~]{1,200}$",
    )
    idempotency_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    events: tuple[LedgerEvent, ...] = Field(min_length=1, max_length=2_048)
    committed_at_unix_ms: int = Field(ge=0)
    transaction_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_transaction(self, info: ValidationInfo) -> "LedgerTransaction":
        if self.sequence == 1:
            if self.previous_transaction_sha256 is not None:
                raise ValueError("first ledger transaction cannot have a predecessor")
        elif self.previous_transaction_sha256 is None:
            raise ValueError("non-first ledger transaction requires a predecessor")

        event_ids = [event.event_id for event in self.events]
        if len(set(event_ids)) != len(event_ids):
            raise ValueError("event IDs must be unique within a transaction")
        commands = sum(event.event_type == LIFECYCLE_COMMAND_COMMITTED_EVENT for event in self.events)
        if (self.schema_version == "2.1" and commands != 1) or (self.schema_version == "2.0" and commands):
            raise ValueError("transaction version does not authorize its lifecycle command facts")
        preparation = info.context
        if (
            isinstance(preparation, _TransactionCreationContext)
            and preparation.target is self
            and len(self.events) == len(preparation.prepared_events.events)
            and all(
                event is accepted
                for event, accepted in zip(
                    self.events, preparation.prepared_events.events
                )
            )
        ):
            metadata = self.model_dump(mode="json", exclude={"events", "transaction_sha256"})
            events_sha256 = preparation.prepared_events.idempotency_payload_sha256
        else:
            preparation = None
            wire = self.model_dump(mode="json")
            events_sha256 = canonical_sha256(wire["events"])
        if events_sha256 != self.idempotency_payload_sha256:
            raise ValueError("transaction idempotency payload digest does not match")
        if preparation is not None:
            fragments = _transaction_envelope(metadata, preparation.prepared_events.encoded)
            digest = hashlib.sha256()
            for fragment in (*fragments, b"}"):
                digest.update(fragment)
            transaction_sha256 = digest.hexdigest()
            object.__setattr__(self, "transaction_sha256", transaction_sha256)
            preparation.encoded = b"".join((*fragments,
                b',"transaction_sha256":"', transaction_sha256.encode("ascii"), b'"}',
            ))
            record_probe_metric("store.prepared-transaction-output-bytes", units=len(preparation.encoded))
        else:
            payload = _transaction_digest_payload(wire)
            if canonical_sha256(payload) != self.transaction_sha256:
                raise ValueError("ledger transaction digest does not match")
        return self

    @classmethod
    def create(
        cls,
        *,
        ledger_id: str,
        ledger_kind: str,
        sequence: int,
        previous_transaction_sha256: str | None,
        generation: int,
        idempotency_key: str,
        idempotency_payload_sha256: str,
        events: tuple[LedgerEvent, ...],
        committed_at_unix_ms: int,
    ) -> "LedgerTransaction":
        prepared_events = _prepare_ledger_events(events)
        return _create_ledger_transaction(
            cls,
            prepared_events=prepared_events,
            ledger_id=ledger_id,
            ledger_kind=ledger_kind,
            sequence=sequence,
            previous_transaction_sha256=previous_transaction_sha256,
            generation=generation,
            idempotency_key=idempotency_key,
            idempotency_payload_sha256=idempotency_payload_sha256,
            committed_at_unix_ms=committed_at_unix_ms,
        )[0]

    def encoded(self) -> bytes:
        return canonical_json_bytes(self)


def _create_ledger_transaction(
    transaction_type: type[LedgerTransaction],
    *,
    prepared_events: _PreparedLedgerEvents,
    ledger_id: str,
    ledger_kind: str,
    sequence: int,
    previous_transaction_sha256: str | None,
    generation: int,
    idempotency_key: str,
    idempotency_payload_sha256: str,
    committed_at_unix_ms: int,
) -> tuple[LedgerTransaction, bytes]:
    # Only generated digest fields use this target-bound context. Field and
    # transaction-shape checks run; accepted events retain their validation.
    target = transaction_type.__new__(transaction_type)
    context = _TransactionCreationContext(target, prepared_events)
    payload: dict[str, Any] = {
        "schema_version": ("2.1" if any(
            event.event_type == LIFECYCLE_COMMAND_COMMITTED_EVENT
            for event in prepared_events.events
        ) else STORE_SCHEMA_VERSION),
        "ledger_id": ledger_id,
        "ledger_kind": ledger_kind,
        "sequence": sequence,
        "previous_transaction_sha256": previous_transaction_sha256,
        "generation": generation,
        "idempotency_key": idempotency_key,
        "idempotency_payload_sha256": idempotency_payload_sha256,
        "events": prepared_events.events,
        "committed_at_unix_ms": committed_at_unix_ms,
        "transaction_sha256": ZERO_SHA256,
    }
    transaction = transaction_type.__pydantic_validator__.validate_python(
        payload, self_instance=target, context=context,
    )
    if context.encoded is None:
        raise ValueError("transaction preparation lost its accepted event binding")
    return transaction, context.encoded


def _prepare_ledger_transaction(
    *,
    prepared_events: _PreparedLedgerEvents,
    ledger_id: str,
    ledger_kind: str,
    sequence: int,
    previous_transaction_sha256: str | None,
    generation: int,
    idempotency_key: str,
    committed_at_unix_ms: int,
) -> _PreparedLedgerTransaction:
    transaction, encoded = _create_ledger_transaction(
        LedgerTransaction,
        prepared_events=prepared_events,
        ledger_id=ledger_id,
        ledger_kind=ledger_kind,
        sequence=sequence,
        previous_transaction_sha256=previous_transaction_sha256,
        generation=generation,
        idempotency_key=idempotency_key,
        idempotency_payload_sha256=prepared_events.idempotency_payload_sha256,
        committed_at_unix_ms=committed_at_unix_ms,
    )
    return _PreparedLedgerTransaction(
        transaction=transaction,
        encoded=encoded,
        idempotency_payload_sha256=transaction.idempotency_payload_sha256,
        transaction_sha256=transaction.transaction_sha256,
    )


class RetainedHistoryInventory(WorkbenchV2Contract):
    """One frozen auxiliary inventory retired with a completed task."""

    root_kind: str = Field(
        min_length=1,
        max_length=64,
        pattern=r"^[a-z][a-z0-9_]*$",
    )
    item_keys: tuple[str, ...] = Field(max_length=16_384)
    retained: bool
    inventory_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_inventory(self) -> "RetainedHistoryInventory":
        if self.item_keys != tuple(sorted(set(self.item_keys))):
            raise ValueError("retained history keys must be sorted and unique")
        if any(
            len(item) != 64
            or any(character not in "0123456789abcdef" for character in item)
            for item in self.item_keys
        ):
            raise ValueError("retained history item key is not a canonical digest")
        if self.inventory_sha256 != canonical_sha256(list(self.item_keys)):
            raise ValueError("retained history inventory digest does not match")
        return self


class RetainedTaskHistoryManifest(WorkbenchV2Contract):
    """Immutable binding for a read-only post-finalization task history."""

    schema_version: Literal["2.0"] = STORE_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    execution_sha256: str = Field(pattern=SHA256_PATTERN)
    final_record_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    task_ledger_sequence: int = Field(ge=1)
    task_ledger_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    task_generation: int = Field(ge=0)
    auxiliary_inventory: tuple[RetainedHistoryInventory, ...] = Field(
        min_length=5,
        max_length=5,
    )
    history_ready: RequiredTrue
    retained_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_manifest(self) -> "RetainedTaskHistoryManifest":
        if self.execution_sha256 != hashlib.sha256(
            self.task_execution_id.encode("utf-8")
        ).hexdigest():
            raise ValueError("retained history execution digest does not match")
        roots = [item.root_kind for item in self.auxiliary_inventory]
        expected_roots = (
            "v2_effect_queue",
            "v2_provider_attempts",
            "v2_child_runtime",
            "v2_child_completion_delivery",
            "v2_child_consume_authorizations",
        )
        if tuple(roots) != expected_roots:
            raise ValueError("retained history roots are incomplete or unordered")
        if tuple(item.retained for item in self.auxiliary_inventory) != (
            False,
            True,
            True,
            True,
            True,
        ):
            raise ValueError("retained history root dispositions are invalid")
        return self

    def validate_against_final_record(
        self,
        record: FinalLedgerRecord,
    ) -> "RetainedTaskHistoryManifest":
        if (
            self.task_execution_id != record.task_execution_id
            or self.final_record_id != record.final_record_id
            or self.final_record_sha256 != canonical_sha256(record)
            or self.task_ledger_sequence != record.last_ledger_sequence
            or self.retained_at_unix_ms < record.finalized_at_unix_ms
        ):
            raise ValueError("retained history manifest is not bound to FinalLedger")
        return self


class CheckpointRecord(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    ledger_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sequence: int = Field(ge=0)
    transaction_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    checkpoint_kind: str = Field(
        min_length=1,
        max_length=96,
        pattern=r"^[a-z][a-z0-9_]*$",
    )
    payload: dict[str, JsonValue]
    payload_sha256: str = Field(pattern=SHA256_PATTERN)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    created_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_checkpoint(self) -> "CheckpointRecord":
        if (self.sequence == 0) != (self.transaction_sha256 is None):
            raise ValueError("checkpoint ledger position is invalid")
        if canonical_sha256(self.payload) != self.payload_sha256:
            raise ValueError("checkpoint payload digest does not match")
        artifact_ids = [item.artifact_ref for item in self.artifact_refs]
        if len(set(artifact_ids)) != len(artifact_ids):
            raise ValueError("checkpoint artifact references must be unique")
        return self


class RecoveryReport(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    ledger_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    disposition: RecoveryDisposition
    previous_head_sequence: int = Field(ge=0)
    recovered_head: LedgerHead
    adopted_orphan_sequences: tuple[int, ...] = Field(default=())
    quarantined_tail_files: tuple[str, ...] = Field(default=())


class QuarantineRecord(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    quarantine_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    ledger_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reason_code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    detail: str = Field(min_length=1, max_length=2_048)
    quarantined_at_unix_ms: int = Field(ge=0)

    @field_validator("detail")
    @classmethod
    def validate_detail(cls, value: str) -> str:
        if value != value.strip() or not value:
            raise ValueError("quarantine detail must be trimmed and non-blank")
        return value


class TaskIdentityPublicationEvidence(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    ledger_sequence: int = Field(ge=1)
    transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    task_snapshot_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    main_agent_snapshot_payload_sha256: str = Field(pattern=SHA256_PATTERN)


class ChildAssignmentPublicationEvidence(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    ledger_sequence: int = Field(ge=1)
    transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    assignment_snapshot_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    child_identity_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    child_name_lease_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    parent_main_agent_payload_sha256: str = Field(pattern=SHA256_PATTERN)


class UnpublishedChildCompensationFact(WorkbenchV2Contract):
    """B08 fact authorizing return of an unpublished Child identity/name."""

    schema_version: Literal["2.0"]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    spawn_intent_sha256: str = Field(pattern=SHA256_PATTERN)
    identity_reservation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    identity_reservation_sha256: str = Field(pattern=SHA256_PATTERN)
    name_lease_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    name_lease_sha256: str = Field(pattern=SHA256_PATTERN)
    budget_disposition: Literal["not_reserved", "compensated"]
    budget_reservation_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    budget_reservation_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    budget_compensation_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    budget_state_sha256: str = Field(pattern=SHA256_PATTERN)
    budget_state_revision: int = Field(ge=0)
    compensation_reason: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    no_assignment_predecessor_sequence: int = Field(ge=1)
    no_assignment_predecessor_sha256: str = Field(pattern=SHA256_PATTERN)
    compensated_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_budget_disposition(self) -> "UnpublishedChildCompensationFact":
        reservation_fields = (
            self.budget_reservation_id,
            self.budget_reservation_sha256,
        )
        if self.budget_disposition == "compensated":
            if any(value is None for value in reservation_fields):
                raise ValueError(
                    "compensated Child tranche requires its exact reservation"
                )
        elif any(value is not None for value in reservation_fields):
            raise ValueError("not-reserved Child tranche cannot name a reservation")
        return self


class UnpublishedChildCompensationEvidence(UnpublishedChildCompensationFact):
    ledger_sequence: int = Field(ge=2)
    transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    event_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    assignment_absent: Literal[True] = True

    @model_validator(mode="after")
    def validate_ledger_fence(self) -> "UnpublishedChildCompensationEvidence":
        if self.ledger_sequence != self.no_assignment_predecessor_sequence + 1:
            raise ValueError(
                "unpublished Child compensation must immediately follow its absence fence"
            )
        return self


IdentityPublicationEvidence: TypeAlias = (
    TaskIdentityPublicationEvidence | ChildAssignmentPublicationEvidence
)


class TaskLedgerSeal(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    ledger_sequence: int = Field(ge=1)
    transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    sealed_at_unix_ms: int = Field(ge=0)


class ChildResultLedgerEvidence(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    child_result: ChildResultRecord
    ledger_sequence: int = Field(ge=1)
    transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    event_payload_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_result_fence(self) -> "ChildResultLedgerEvidence":
        if self.child_result.committed_sequence != self.ledger_sequence:
            raise ValueError("child result evidence sequence does not match its fact")
        return self


__all__ = [
    "CheckpointRecord",
    "ChildAssignmentPublicationEvidence",
    "ChildResultLedgerEvidence",
    "DEFAULT_MAX_ARTIFACT_BYTES",
    "DEFAULT_MAX_CHECKPOINT_BYTES",
    "DEFAULT_MAX_TRANSACTION_BYTES",
    "IdentityPublicationEvidence",
    "LedgerHead",
    "LedgerTransaction",
    "QuarantineRecord",
    "RecoveryDisposition",
    "RecoveryReport",
    "STORE_SCHEMA_VERSION",
    "TaskIdentityPublicationEvidence",
    "TaskLedgerSeal",
    "UnpublishedChildCompensationEvidence",
    "UnpublishedChildCompensationFact",
    "ZERO_SHA256",
]
