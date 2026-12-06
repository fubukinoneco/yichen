from __future__ import annotations

import hashlib
from dataclasses import dataclass
from typing import Literal, Protocol

from pydantic import Field, model_validator

from .accepted_domain_payload import accepted_domain_payload, remember_domain_payload
from .contracts import WorkbenchV2Contract, canonical_json_bytes, canonical_sha256
from .identity_contracts import (
    REFERENCE_PATTERN,
    SHA256_PATTERN,
    AgentIdentityRef,
)
from .lifecycle import DomainEventRecord
from .store.events import LedgerEvent
from .store.store import (
    IdempotencyConflictError,
    ImmutableJsonLedger,
    LedgerConflictError,
    LedgerCorruptionError,
    StoreError,
    TaskExecutionStore,
    _PinnedDirectoryAuthority,
    _StartupAuthorityGate,
)


COMPLETION_ENQUEUED_EVENT = "b08.completion.enqueued"
COMPLETION_NOTIFIED_EVENT = "b08.completion.notified"


class CompletionEnvelope(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    envelope_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    parent_main_agent: AgentIdentityRef
    child_identity: AgentIdentityRef
    child_result_record_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    child_result_sha256: str = Field(pattern=SHA256_PATTERN)
    enqueued_at_unix_ms: int = Field(ge=0)


class CompletionNotificationReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    envelope_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    delivery_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    notified_at_unix_ms: int = Field(ge=0)


class CompletionOutboxItem(WorkbenchV2Contract):
    envelope: CompletionEnvelope
    notification: CompletionNotificationReceipt | None = None

    @model_validator(mode="after")
    def validate_item(self) -> "CompletionOutboxItem":
        if self.notification is not None and (
            self.notification.envelope_id != self.envelope.envelope_id
            or self.notification.assignment_id != self.envelope.assignment_id
        ):
            raise ValueError("completion notification closes another envelope")
        return self


class CompletionOutboxProjection(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    items: tuple[CompletionOutboxItem, ...] = Field(default=(), max_length=100_000)

    @model_validator(mode="after")
    def validate_projection(self) -> "CompletionOutboxProjection":
        envelope_ids = [item.envelope.envelope_id for item in self.items]
        assignment_ids = [item.envelope.assignment_id for item in self.items]
        if len(set(envelope_ids)) != len(envelope_ids):
            raise ValueError("completion envelope IDs must be unique")
        if len(set(assignment_ids)) != len(assignment_ids):
            raise ValueError("completion outbox is assignment-idempotent")
        return self

    @property
    def pending(self) -> tuple[CompletionEnvelope, ...]:
        return tuple(
            item.envelope for item in self.items if item.notification is None
        )


class CompletionNotifier(Protocol):
    def notify(self, envelope: CompletionEnvelope) -> CompletionNotificationReceipt: ...

    def verify_notification(
        self,
        envelope: CompletionEnvelope,
        receipt: CompletionNotificationReceipt,
    ) -> bool: ...


class CompletionNotifierError(RuntimeError):
    code = "llm.workbench.v2.completion_notifier_error"


class CompletionNotifierBindingError(CompletionNotifierError):
    code = "llm.workbench.v2.completion_notifier_binding_invalid"


class CompletionNotifierConflictError(CompletionNotifierError):
    code = "llm.workbench.v2.completion_notifier_conflict"


class CompletionNotifierCorruptionError(CompletionNotifierError):
    code = "llm.workbench.v2.completion_notifier_corrupt"


class _CompletionDeliveryFact(WorkbenchV2Contract):
    envelope: CompletionEnvelope
    receipt: CompletionNotificationReceipt
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> "_CompletionDeliveryFact":
        if (
            self.receipt.envelope_id != self.envelope.envelope_id
            or self.receipt.assignment_id != self.envelope.assignment_id
        ):
            raise ValueError("completion delivery closes another envelope")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("completion delivery fact digest does not match")
        return self


class DurableCompletionNotifier:
    """Durable local acceptance of the canonical parent inbox notification."""

    _ledger_kind = "b08_completion_delivery"
    _event_type = "b08.completion.delivery_accepted"

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        current_time_authority: object,
        _production_lifecycle: object,
        _production_composition_capability: object,
    ) -> None:
        if type(task_store) is not TaskExecutionStore:
            raise CompletionNotifierBindingError(
                "completion notifier requires the canonical Task store"
            )
        try:
            _production_lifecycle._validate_child_controller_composition_capability(
                _production_composition_capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise CompletionNotifierBindingError(
                "completion notifier lacks its production composition authority"
            ) from exc
        if (
            getattr(_production_lifecycle, "task_store", None) is not task_store
            or not getattr(
                _production_composition_capability,
                "_production",
                False,
            )
            or not callable(
                getattr(current_time_authority, "read_current_time_unix_ms", None)
            )
        ):
            raise CompletionNotifierBindingError(
                "completion notifier dependencies do not share one authority"
            )
        self.task_store = task_store
        self.data_root = task_store.data_root
        self._time = current_time_authority
        self._lifecycle = _production_lifecycle
        self._capability = _production_composition_capability
        self._root = self.data_root / "v2_child_completion_delivery"
        self._items_root = self._root / "items"
        self._locks_root = self._root / ".locks"
        task_lock_root = self.data_root / "task_state_v2" / ".locks"
        with _PinnedDirectoryAuthority(
            (self._root, self._items_root, self._locks_root, task_lock_root),
            create=True,
        ):
            pass
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            task_lock_root,
            authority_paths=(self._root, self._items_root, self._locks_root),
        )
        self._startup_gate.initialize_empty_root()

    def _assert_binding(self) -> None:
        try:
            self._lifecycle._validate_child_controller_composition_capability(
                self._capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise CompletionNotifierBindingError(
                "completion notifier production authority changed"
            ) from exc
        if (
            self._lifecycle.task_store is not self.task_store
            or self.task_store.data_root != self.data_root
            or not getattr(self._capability, "_production", False)
        ):
            raise CompletionNotifierBindingError(
                "completion notifier canonical root changed"
            )

    def _storage_authority(self) -> _PinnedDirectoryAuthority:
        return _PinnedDirectoryAuthority(
            (self.data_root, self._root, self._items_root, self._locks_root),
            create=True,
        )

    @staticmethod
    def _key(envelope_id: str) -> str:
        return hashlib.sha256(envelope_id.encode("utf-8")).hexdigest()

    def _ledger(self, envelope_id: str) -> ImmutableJsonLedger:
        key = self._key(envelope_id)
        return ImmutableJsonLedger(
            self._items_root / key,
            ledger_id=f"b08-completion-delivery:{key}",
            ledger_kind=self._ledger_kind,
            writer_lock_path=self._locks_root / f"{key}.lock",
            trusted_runtime_root=self.data_root,
        )

    def _read(self, envelope_id: str) -> _CompletionDeliveryFact | None:
        with self._startup_gate.fresh_runtime_fence(), self._storage_authority():
            try:
                transactions = self._ledger(envelope_id).read_transactions()
            except StoreError as exc:
                raise CompletionNotifierCorruptionError(
                    "completion delivery ledger cannot be recovered"
                ) from exc
            if not transactions:
                return None
            if len(transactions) != 1:
                raise CompletionNotifierCorruptionError(
                    "completion delivery ledger has multiple facts"
                )
            transaction = transactions[0]
            if (
                transaction.ledger_kind != self._ledger_kind
                or len(transaction.events) != 1
                or transaction.events[0].event_type != self._event_type
            ):
                raise CompletionNotifierCorruptionError(
                    "completion delivery ledger shape is invalid"
                )
            try:
                return _decode_outbox_event(_CompletionDeliveryFact, transaction.events[0])
            except (TypeError, ValueError) as exc:
                raise CompletionNotifierCorruptionError(
                    "completion delivery fact is invalid"
                ) from exc

    def _verify_enqueued(self, envelope: CompletionEnvelope) -> None:
        try:
            state = _read_completion_outbox_state(
                self.task_store, envelope.task_execution_id,
            )
        except (StoreError, TypeError, ValueError) as exc:
            raise CompletionNotifierCorruptionError(
                "canonical completion outbox cannot be read"
            ) from exc
        item = state.items.get(envelope.envelope_id)
        if (
            state.envelope_counts.get(envelope.envelope_id) != 1
            or item is None or item.envelope != envelope
        ):
            raise CompletionNotifierConflictError(
                "notification lacks one exact canonical completion envelope"
            )

    def notify(self, envelope: CompletionEnvelope) -> CompletionNotificationReceipt:
        if type(envelope) is not CompletionEnvelope:
            raise CompletionNotifierConflictError(
                "completion notifier requires an exact envelope"
            )
        self._assert_binding()
        self._verify_enqueued(envelope)
        existing = self._read(envelope.envelope_id)
        if existing is not None:
            if existing.envelope != envelope:
                raise CompletionNotifierConflictError(
                    "completion envelope id was reused"
                )
            return existing.receipt
        now = int(
            self._time.read_current_time_unix_ms(
                envelope.task_execution_id
            )
        )
        receipt = CompletionNotificationReceipt(
            envelope_id=envelope.envelope_id,
            assignment_id=envelope.assignment_id,
            delivery_receipt_ref=(
                "b08-completion-delivery-"
                f"{canonical_sha256(envelope)[:48]}"
            ),
            notified_at_unix_ms=max(now, envelope.enqueued_at_unix_ms),
        )
        values = {"envelope": envelope, "receipt": receipt}
        fact = _CompletionDeliveryFact(
            **values,
            fact_sha256=canonical_sha256(
                {
                    key: value.model_dump(mode="json")
                    for key, value in values.items()
                }
            ),
        )
        key = self._key(envelope.envelope_id)
        with self._startup_gate.fresh_runtime_fence(), self._storage_authority():
            ledger = self._ledger(envelope.envelope_id)
            head = ledger.load_head()
            event = LedgerEvent.create(
                event_id=f"b08-completion-delivery-{key[:40]}",
                event_type=self._event_type,
                task_execution_id=envelope.task_execution_id,
                payload=fact.model_dump(mode="json"),
                artifact_refs=(),
                occurred_at_unix_ms=receipt.notified_at_unix_ms,
            )
            try:
                ledger.commit(
                    (event,),
                    expected_sequence=head.sequence,
                    expected_generation=head.generation,
                    new_generation=1 if head.generation == 0 else None,
                    idempotency_key=f"b08-completion-delivery-{key[:40]}",
                    committed_at_unix_ms=receipt.notified_at_unix_ms,
                )
            except IdempotencyConflictError as exc:
                raise CompletionNotifierConflictError(
                    "completion delivery idempotency changed"
                ) from exc
            except LedgerConflictError:
                recovered = self._read(envelope.envelope_id)
                if recovered is not None and recovered == fact:
                    return recovered.receipt
                raise CompletionNotifierConflictError(
                    "completion delivery writer lost its durable fence"
                )
            except (LedgerCorruptionError, StoreError) as exc:
                raise CompletionNotifierCorruptionError(
                    "completion delivery fact could not be committed"
                ) from exc
        recovered = self._read(envelope.envelope_id)
        if recovered != fact:
            raise CompletionNotifierCorruptionError(
                "completion delivery commit did not become durable"
            )
        return recovered.receipt

    def verify_notification(
        self,
        envelope: CompletionEnvelope,
        receipt: CompletionNotificationReceipt,
    ) -> bool:
        try:
            self._assert_binding()
            fact = self._read(envelope.envelope_id)
            return bool(
                fact is not None
                and fact.envelope == envelope
                and fact.receipt == receipt
            )
        except (CompletionNotifierError, StoreError, TypeError, ValueError):
            return False


def _decode_outbox_event(model_type, event):
    lineage = model_type
    accepted = accepted_domain_payload(event, lineage)
    if accepted is not None:
        return accepted.body
    value = model_type.model_validate_json(canonical_json_bytes(event.payload))
    remember_domain_payload(event, lineage=lineage, envelope=None, body=value)
    return value


@dataclass(frozen=True, slots=True)
class _CompletionOutboxState:
    projection: CompletionOutboxProjection
    items: dict[str, CompletionOutboxItem]
    assignment_index: dict[str, str]
    envelope_counts: dict[str, int]


def _fold_completion_outbox_state(
    *,
    execution_id: str,
    events: tuple[DomainEventRecord, ...],
    previous: _CompletionOutboxState | None = None,
) -> _CompletionOutboxState:
    items = previous.items.copy() if previous is not None else {}
    assignment_index = previous.assignment_index.copy() if previous is not None else {}
    envelope_counts = previous.envelope_counts.copy() if previous is not None else {}
    for event in events:
        if event.event_type == COMPLETION_ENQUEUED_EVENT:
            envelope = _decode_outbox_event(CompletionEnvelope, event)
            if envelope.task_execution_id != execution_id:
                raise ValueError("completion envelope belongs to another task")
            existing_id = assignment_index.get(envelope.assignment_id)
            if existing_id is not None and existing_id != envelope.envelope_id:
                raise ValueError("assignment has multiple completion envelopes")
            existing = items.get(envelope.envelope_id)
            if existing is not None and existing.envelope != envelope:
                raise ValueError("completion envelope was rewritten")
            if existing is None:
                items[envelope.envelope_id] = CompletionOutboxItem(envelope=envelope)
                assignment_index[envelope.assignment_id] = envelope.envelope_id
            envelope_counts[envelope.envelope_id] = envelope_counts.get(envelope.envelope_id, 0) + 1
        elif event.event_type == COMPLETION_NOTIFIED_EVENT:
            receipt = _decode_outbox_event(CompletionNotificationReceipt, event)
            item = items.get(receipt.envelope_id)
            if item is None:
                raise ValueError("completion notification lacks an envelope")
            if item.notification is not None and item.notification != receipt:
                raise ValueError("completion notification was rewritten")
            items[receipt.envelope_id] = item.model_copy(
                update={"notification": receipt}
            )
    projection = CompletionOutboxProjection(
        task_execution_id=execution_id,
        items=tuple(items[key] for key in sorted(items)),
    )
    return _CompletionOutboxState(projection, items, assignment_index, envelope_counts)


def fold_completion_outbox(
    *, execution_id: str, events: tuple[DomainEventRecord, ...],
) -> CompletionOutboxProjection:
    return _fold_completion_outbox_state(execution_id=execution_id, events=events).projection


def _read_completion_outbox_state(task_store, execution_id: str) -> _CompletionOutboxState:
    transactions = task_store.read_transactions(execution_id)
    head = transactions[-1] if transactions else None

    def advance(previous):
        length, digest, state = previous if previous is not None else (0, None, None)
        if length > len(transactions) or (
            length and transactions[length - 1].transaction_sha256 != digest
        ):
            length, state = 0, None
        events = tuple(event for transaction in transactions[length:] for event in transaction.events)
        return (
            head.sequence if head is not None else 0,
            head.transaction_sha256 if head is not None else None,
            _fold_completion_outbox_state(execution_id=execution_id, events=events, previous=state),
        )

    return task_store._project_live_value(
        execution_id, "completion.outbox", _fold_completion_outbox_state,
        head_sequence=head.sequence if head is not None else 0,
        head_transaction_sha256=head.transaction_sha256 if head is not None else "",
        builder=advance,
    )[2]


def read_completion_outbox(task_store, execution_id: str) -> CompletionOutboxProjection:
    return _read_completion_outbox_state(task_store, execution_id).projection


__all__ = [
    "COMPLETION_ENQUEUED_EVENT",
    "COMPLETION_NOTIFIED_EVENT",
    "CompletionEnvelope",
    "CompletionNotificationReceipt",
    "CompletionNotifier",
    "CompletionNotifierBindingError",
    "CompletionNotifierConflictError",
    "CompletionNotifierCorruptionError",
    "DurableCompletionNotifier",
    "CompletionOutboxItem",
    "CompletionOutboxProjection",
    "fold_completion_outbox",
    "read_completion_outbox",
]
