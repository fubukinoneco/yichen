from __future__ import annotations

import hashlib
import secrets
import threading
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Literal

from pydantic import Field, model_validator

from ..contracts import (
    ChildResourceState,
    TaskLifecycleState,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
    _thaw_json_containers,
)
from ..identity_contracts import (
    CHILD_NAME_CATEGORIES,
    REFERENCE_PATTERN,
    SHA256_PATTERN,
    AgentIdentity,
    AgentIdentityRef,
    AgentKind,
    AgentNameCategory,
    AgentNameSnapshot,
    NameLease,
    NameLeaseKind,
    NameLeaseReleaseReason,
    NameLeaseState,
    validate_hlc_wire,
)
from .events import (
    HLC_ADVANCED_EVENT,
    IDENTITY_PUBLISHED_EVENT,
    IDENTITY_RESERVED_EVENT,
    NAME_LEASE_RELEASED_EVENT,
    NAME_LEASE_RELEASE_FAILED_EVENT,
    STARTUP_NAME_OCCUPANCY_RETIRED_EVENT,
    LedgerEvent,
)
from .records import (
    ChildAssignmentPublicationEvidence,
    IdentityPublicationEvidence,
    LedgerTransaction,
    STORE_SCHEMA_VERSION,
    TaskIdentityPublicationEvidence,
    UnpublishedChildCompensationEvidence,
)
from .store import (
    FaultInjector,
    ImmutableJsonLedger,
    LedgerConflictError,
    LedgerCorruptionError,
    StoreError,
    StoreUnavailableError,
    _StartupAuthorityGate,
    _atomic_write_bytes,
    _canonical_data_root,
    _now_ms,
)


class IdentityAllocatorError(StoreError):
    code = "llm.workbench.v2.identity_allocator_error"


class HlcStateCorruptError(IdentityAllocatorError):
    code = "llm.workbench.v2.hlc_high_water_corrupt"


class NamePoolExhaustedError(IdentityAllocatorError):
    code = "agent_name_pool_exhausted"

    retryable = True


class NameLeaseConflictError(IdentityAllocatorError):
    code = "llm.workbench.v2.name_lease_conflict"


class NameLeaseReleaseBlockedError(IdentityAllocatorError):
    code = "llm.workbench.v2.name_lease_release_blocked"


class IdentityReservation(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    reservation_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reservation_key_sha256: str = Field(pattern=SHA256_PATTERN)
    # B04 supplies the lowercase SHA-256 of its authenticated admission scope.
    # This is deliberately not the caller's raw idempotency key.
    scoped_external_idempotency_key: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    external_idempotency_scope_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    main_task_execution_index_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    lease_kind: NameLeaseKind
    identity: AgentIdentity
    name_lease: NameLease
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    parent_main_agent: AgentIdentityRef | None = None
    assignment_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    child_slot_index: int | None = Field(default=None, ge=0)
    reserved_sequence: int = Field(ge=1)
    reserved_at_unix_ms: int = Field(ge=0)
    published_to_task_ledger: bool
    published_task_ledger_sequence: int | None = Field(default=None, ge=1)
    published_allocator_sequence: int | None = Field(default=None, ge=1)
    publication_evidence: IdentityPublicationEvidence | None = None

    @model_validator(mode="after")
    def validate_reservation(self) -> "IdentityReservation":
        if self.identity.as_ref() != self.name_lease.agent:
            raise ValueError(
                "identity reservation and name lease must name the same Agent"
            )
        if self.lease_kind is not self.name_lease.lease_kind:
            raise ValueError("identity reservation and name lease kinds must match")
        if self.task_execution_id != self.name_lease.task_execution_id:
            raise ValueError("identity reservation belongs to another TaskExecution")
        if self.reserved_sequence != self.name_lease.reserved_sequence:
            raise ValueError("identity reservation sequence must match its name lease")
        if self.reserved_at_unix_ms != self.name_lease.reserved_at_unix_ms:
            raise ValueError("identity reservation time must match its name lease")
        if self.lease_kind is NameLeaseKind.MAIN:
            if self.identity.agent_kind is not AgentKind.MAIN:
                raise ValueError("main reservation requires a MainAgent identity")
            if (
                self.parent_main_agent is not None
                or self.assignment_id is not None
                or self.child_slot_index is not None
            ):
                raise ValueError("main reservation cannot carry child identity fields")
            if (
                self.scoped_external_idempotency_key is None
                or self.external_idempotency_scope_sha256 is None
                or self.main_task_execution_index_sha256 is None
            ):
                raise ValueError(
                    "main reservation requires both durable admission indexes"
                )
        else:
            if self.identity.agent_kind is not AgentKind.CHILD:
                raise ValueError("child reservation requires a ChildAgent identity")
            if (
                self.parent_main_agent is None
                or self.assignment_id is None
                or self.child_slot_index is None
            ):
                raise ValueError(
                    "child reservation requires parent, assignment, and slot identities"
                )
            if (
                self.parent_main_agent != self.name_lease.parent_main_agent
                or self.assignment_id != self.name_lease.assignment_id
            ):
                raise ValueError("child reservation key must match its name lease")
            if (
                self.scoped_external_idempotency_key is not None
                or self.external_idempotency_scope_sha256 is not None
                or self.main_task_execution_index_sha256 is not None
            ):
                raise ValueError(
                    "child reservation cannot carry Main admission indexes"
                )
        publication_fields = (
            self.published_task_ledger_sequence,
            self.published_allocator_sequence,
            self.publication_evidence,
        )
        if self.published_to_task_ledger:
            if any(value is None for value in publication_fields):
                raise ValueError(
                    "published reservation requires sequences and publication evidence"
                )
            assert self.published_allocator_sequence is not None
            assert self.publication_evidence is not None
            if self.published_allocator_sequence <= self.reserved_sequence:
                raise ValueError("reservation publication must follow allocation")
            if (
                self.publication_evidence.task_execution_id != self.task_execution_id
                or self.publication_evidence.ledger_sequence
                != self.published_task_ledger_sequence
            ):
                raise ValueError(
                    "publication evidence does not match its reservation fence"
                )
            if self.lease_kind is NameLeaseKind.MAIN and not isinstance(
                self.publication_evidence,
                TaskIdentityPublicationEvidence,
            ):
                raise ValueError("Main reservation requires Task identity evidence")
            if self.lease_kind is NameLeaseKind.CHILD:
                if not isinstance(
                    self.publication_evidence,
                    ChildAssignmentPublicationEvidence,
                ):
                    raise ValueError(
                        "Child reservation requires ChildAssignment publication evidence"
                    )
                if self.publication_evidence.assignment_id != self.assignment_id:
                    raise ValueError(
                        "ChildAssignment publication evidence binds another assignment"
                    )
        elif any(value is not None for value in publication_fields):
            raise ValueError(
                "unpublished reservation cannot claim publication evidence"
            )
        return self


class NameReleaseFailure(WorkbenchV2Contract):
    lease_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    error_code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    recorded_sequence: int = Field(ge=1)
    recorded_at_unix_ms: int = Field(ge=0)


class NameLeaseReleaseFact(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    released_lease: NameLease
    final_record_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    cleanup_continuation_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cleanup_last_sequence: int | None = Field(default=None, ge=1)
    child_result_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    child_result_payload_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    child_result_transaction_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    child_result_ledger_sequence: int | None = Field(default=None, ge=1)

    @model_validator(mode="after")
    def validate_release_evidence(self) -> "NameLeaseReleaseFact":
        lease = self.released_lease
        if lease.state is not NameLeaseState.RELEASED:
            raise ValueError("release fact requires a released name lease")
        if lease.lease_kind is NameLeaseKind.MAIN:
            if (
                lease.release_reason
                is not NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE
                or self.final_record_id is None
                or self.final_record_sha256 is None
                or self.cleanup_continuation_id is None
                or self.cleanup_last_sequence is None
                or self.child_result_ref is not None
                or self.child_result_payload_sha256 is not None
                or self.child_result_transaction_sha256 is not None
                or self.child_result_ledger_sequence is not None
            ):
                raise ValueError("MainAgent name release evidence is incomplete")
        elif (
            lease.release_reason
            is not NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED
            or self.child_result_ref is None
            or self.child_result_payload_sha256 is None
            or self.child_result_transaction_sha256 is None
            or self.child_result_ledger_sequence is None
            or self.final_record_id is not None
            or self.final_record_sha256 is not None
            or self.cleanup_continuation_id is not None
            or self.cleanup_last_sequence is not None
        ):
            raise ValueError("ChildAgent name release evidence is incomplete")
        return self


UNPUBLISHED_CHILD_COMPENSATED_EVENT = "identity.child_unpublished_compensated"


class UnpublishedChildIdentityCompensationFact(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    reservation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    evidence: UnpublishedChildCompensationEvidence
    name_returned_to_pool: Literal[True] = True
    returned_sequence: int = Field(ge=1)
    returned_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_compensation(self) -> "UnpublishedChildIdentityCompensationFact":
        if self.reservation_id != self.evidence.identity_reservation_id:
            raise ValueError("unpublished Child compensation binds another reservation")
        return self


class StartupNameOccupancyRetirementFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    task_execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    main_agent: AgentIdentityRef
    source_authority_sha256: str = Field(pattern=SHA256_PATTERN)
    stopped_head_sha256: str = Field(pattern=SHA256_PATTERN)
    reservation_ids: tuple[str, ...] = Field(min_length=1)
    retired_sequence: int = Field(ge=1)
    retired_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_references(self):
        if tuple(sorted(set(self.reservation_ids))) != self.reservation_ids:
            raise ValueError("name occupancy retirement references must be sorted and unique")
        return self


class IdentityAllocatorProjection(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    agent_authority_namespace: str = Field(min_length=1, max_length=192)
    last_sequence: int = Field(ge=0)
    last_transaction_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    durable_hlc_high_water: str | None = None
    reservations: tuple[IdentityReservation, ...] = ()
    name_leases: tuple[NameLease, ...] = ()
    unpublished_child_compensations: tuple[
        UnpublishedChildIdentityCompensationFact, ...
    ] = ()
    release_failures: tuple[NameReleaseFailure, ...] = ()
    startup_name_retirements: tuple[StartupNameOccupancyRetirementFact, ...] = ()

    @model_validator(mode="after")
    def validate_projection(self) -> "IdentityAllocatorProjection":
        if (self.last_sequence == 0) != (self.last_transaction_sha256 is None):
            raise ValueError("allocator projection watermark is invalid")
        if self.durable_hlc_high_water is not None:
            validate_hlc_wire(self.durable_hlc_high_water)
        reservation_ids = [item.reservation_id for item in self.reservations]
        if len(set(reservation_ids)) != len(reservation_ids):
            raise ValueError("allocator reservation IDs must be unique")
        reservation_keys = [item.reservation_key_sha256 for item in self.reservations]
        if len(set(reservation_keys)) != len(reservation_keys):
            raise ValueError("allocator reservation keys must be unique")
        external_indexes = [
            item.external_idempotency_scope_sha256
            for item in self.reservations
            if item.external_idempotency_scope_sha256 is not None
        ]
        if len(set(external_indexes)) != len(external_indexes):
            raise ValueError("Main external idempotency indexes must be unique")
        scoped_external_keys = [
            item.scoped_external_idempotency_key
            for item in self.reservations
            if item.scoped_external_idempotency_key is not None
        ]
        if len(set(scoped_external_keys)) != len(scoped_external_keys):
            raise ValueError("Main scoped external idempotency keys must be unique")
        task_indexes = [
            item.main_task_execution_index_sha256
            for item in self.reservations
            if item.main_task_execution_index_sha256 is not None
        ]
        if len(set(task_indexes)) != len(task_indexes):
            raise ValueError("Main TaskExecution indexes must be unique")
        child_assignment_indexes = [
            (
                item.task_execution_id,
                item.parent_main_agent,
                item.assignment_id,
            )
            for item in self.reservations
            if item.lease_kind is NameLeaseKind.CHILD
        ]
        if len(set(child_assignment_indexes)) != len(child_assignment_indexes):
            raise ValueError("Child assignment identity indexes must be unique")
        lease_ids = [item.lease_id for item in self.name_leases]
        if len(set(lease_ids)) != len(lease_ids):
            raise ValueError("allocator name lease IDs must be unique")
        compensated_ids = [
            item.reservation_id for item in self.unpublished_child_compensations
        ]
        if len(set(compensated_ids)) != len(compensated_ids):
            raise ValueError("unpublished Child compensations must be unique")
        for reservation in self.reservations:
            if (
                reservation.identity.agent_authority_namespace
                != self.agent_authority_namespace
            ):
                raise ValueError("allocator reservation belongs to another authority")
        for lease in self.name_leases:
            if lease.agent.agent_authority_namespace != self.agent_authority_namespace:
                raise ValueError("allocator lease belongs to another authority")
        reservation_ids = set(reservation_ids)
        if any(
            item.reservation_id not in reservation_ids
            for item in self.unpublished_child_compensations
        ):
            raise ValueError("unpublished Child compensation lacks its reservation")
        return self

    def reservation_by_key(self, key_sha256: str) -> IdentityReservation | None:
        return next(
            (
                item
                for item in self.reservations
                if item.reservation_key_sha256 == key_sha256
            ),
            None,
        )

    def reservation_by_id(self, reservation_id: str) -> IdentityReservation | None:
        return next(
            (
                item
                for item in self.reservations
                if item.reservation_id == reservation_id
            ),
            None,
        )

    def main_reservation_by_external_index(
        self,
        key_sha256: str,
    ) -> IdentityReservation | None:
        return next(
            (
                item
                for item in self.reservations
                if item.external_idempotency_scope_sha256 == key_sha256
            ),
            None,
        )

    def main_reservation_by_task_index(
        self,
        key_sha256: str,
    ) -> IdentityReservation | None:
        return next(
            (
                item
                for item in self.reservations
                if item.main_task_execution_index_sha256 == key_sha256
            ),
            None,
        )

    def lease_by_id(self, lease_id: str) -> NameLease | None:
        return next(
            (item for item in self.name_leases if item.lease_id == lease_id), None
        )

    def unpublished_compensation_by_reservation(
        self,
        reservation_id: str,
    ) -> UnpublishedChildIdentityCompensationFact | None:
        return next(
            (
                item
                for item in self.unpublished_child_compensations
                if item.reservation_id == reservation_id
            ),
            None,
        )

    def child_reservation_for_assignment(
        self,
        *,
        task_execution_id: str,
        parent_main_agent: AgentIdentityRef,
        assignment_id: str,
        slot_index: int | None = None,
    ) -> IdentityReservation | None:
        matches = tuple(
            item
            for item in self.reservations
            if item.lease_kind is NameLeaseKind.CHILD
            and item.task_execution_id == task_execution_id
            and item.parent_main_agent == parent_main_agent
            and item.assignment_id == assignment_id
        )
        if len(matches) > 1:
            raise LedgerCorruptionError(
                "Child assignment identity reservation is ambiguous"
            )
        if not matches:
            return None
        match = matches[0]
        if slot_index is not None and match.child_slot_index != slot_index:
            return None
        return match


def _physical_from_datetime(value: datetime) -> str:
    if value.tzinfo is None or value.utcoffset() is None:
        raise ValueError("HLC wall clock datetime must be timezone-aware")
    utc = value.astimezone(timezone.utc)
    return utc.strftime("%Y%m%dT%H%M%S%fZ")


def _physical_from_epoch_microseconds(value: int) -> str:
    if type(value) is not int or value < 0:
        raise ValueError("HLC wall clock microseconds must be a non-negative integer")
    seconds, micros = divmod(value, 1_000_000)
    return _physical_from_datetime(
        datetime.fromtimestamp(seconds, tz=timezone.utc).replace(microsecond=micros)
    )


def normalize_wall_clock(value: datetime | int | str) -> str:
    if isinstance(value, datetime):
        physical = _physical_from_datetime(value)
    elif type(value) is int:
        physical = _physical_from_epoch_microseconds(value)
    elif isinstance(value, str):
        physical = value
    else:
        raise TypeError("unsupported HLC wall clock type")
    try:
        validate_hlc_wire(f"{physical}-000000")
    except ValueError as exc:
        raise ValueError("HLC wall clock is not canonical UTC microseconds") from exc
    return physical


def _advance_physical(physical: str) -> str:
    try:
        instant = datetime.strptime(physical, "%Y%m%dT%H%M%S%fZ").replace(
            tzinfo=timezone.utc
        )
        return _physical_from_datetime(instant + timedelta(microseconds=1))
    except (OverflowError, ValueError) as exc:
        raise HlcStateCorruptError("HLC physical range is exhausted") from exc


def next_hlc(
    durable_high_water: str | None,
    wall_clock: datetime | int | str,
) -> str:
    wall_physical = normalize_wall_clock(wall_clock)
    if durable_high_water is None:
        return f"{wall_physical}-000000"
    try:
        validate_hlc_wire(durable_high_water)
    except ValueError as exc:
        raise HlcStateCorruptError() from exc
    high_physical, logical_text = durable_high_water.rsplit("-", 1)
    logical = int(logical_text)
    if wall_physical > high_physical:
        return f"{wall_physical}-000000"
    if logical < 999_999:
        return f"{high_physical}-{logical + 1:06d}"
    return f"{_advance_physical(high_physical)}-000000"


def _reservation_key(parts: tuple[str, ...]) -> str:
    return canonical_sha256(list(parts))


def _is_canonical_scoped_external_key(value: object) -> bool:
    return (
        type(value) is str
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def _plain_payload(event: LedgerEvent) -> dict:
    payload = _thaw_json_containers(event.payload)
    if not isinstance(payload, dict):
        raise LedgerCorruptionError("allocator event payload is not an object")
    return payload


def _wire_validate(model_type, payload: dict):
    return model_type.model_validate_json(canonical_json_bytes(payload))


def _names_collide(left: AgentNameSnapshot, right: AgentNameSnapshot) -> bool:
    return (
        left.name_ref == right.name_ref
        or left.english_name_key == right.english_name_key
        or left.zh_cn.casefold() == right.zh_cn.casefold()
        or left.en.casefold() == right.en.casefold()
    )


@dataclass(frozen=True, slots=True)
class _AllocatorFoldState:
    projection: IdentityAllocatorProjection
    reservations: dict[str, IdentityReservation]
    leases: dict[str, NameLease]
    unpublished_compensations: dict[str, UnpublishedChildIdentityCompensationFact]
    release_failures: dict[str, NameReleaseFailure]
    release_facts: dict[str, NameLeaseReleaseFact]
    issued_agent_ids: set[str]
    reservation_keys: set[str]
    scoped_external_keys: set[str]
    external_indexes: set[str]
    task_indexes: set[str]
    child_indexes: set[tuple]
    active_names: dict[tuple[str, str], str]
    startup_name_retirements: dict[str, StartupNameOccupancyRetirementFact]


def _name_keys(name: AgentNameSnapshot) -> set[tuple[str, str]]:
    return {
        ("ref", name.name_ref),
        ("key", name.english_name_key),
        ("zh", name.zh_cn.casefold()),
        ("en", name.en.casefold()),
    }


def _fold_allocator_state(
    *,
    namespace: str,
    transactions: tuple[LedgerTransaction, ...],
    previous: _AllocatorFoldState | None = None,
) -> _AllocatorFoldState:
    prior = previous.projection if previous is not None else None
    high_water = prior.durable_hlc_high_water if prior is not None else None
    reservations = previous.reservations.copy() if previous is not None else {}
    leases = previous.leases.copy() if previous is not None else {}
    unpublished_compensations = (
        previous.unpublished_compensations.copy() if previous is not None else {}
    )
    release_failures = previous.release_failures.copy() if previous is not None else {}
    release_facts = previous.release_facts.copy() if previous is not None else {}
    issued_agent_ids = previous.issued_agent_ids.copy() if previous is not None else set()
    reservation_keys = previous.reservation_keys.copy() if previous is not None else set()
    scoped_external_keys = previous.scoped_external_keys.copy() if previous is not None else set()
    external_indexes = previous.external_indexes.copy() if previous is not None else set()
    task_indexes = previous.task_indexes.copy() if previous is not None else set()
    child_indexes = previous.child_indexes.copy() if previous is not None else set()
    active_names = previous.active_names.copy() if previous is not None else {}
    startup_name_retirements = previous.startup_name_retirements.copy() if previous is not None else {}
    previous_digest = prior.last_transaction_sha256 if prior is not None else None
    previous_sequence = prior.last_sequence if prior is not None else 0

    for transaction in transactions:
        if transaction.ledger_id != namespace or transaction.ledger_kind != "identity":
            raise LedgerCorruptionError(
                "allocator projection received a foreign ledger"
            )
        if (
            transaction.sequence != previous_sequence + 1
            or transaction.previous_transaction_sha256 != previous_digest
        ):
            raise LedgerCorruptionError("allocator projection cannot cross a fact gap")
        advanced_in_transaction: str | None = None
        reservation_events = 0
        for event in transaction.events:
            payload = _plain_payload(event)
            try:
                if event.event_type == HLC_ADVANCED_EVENT:
                    if (
                        event.task_execution_id is not None
                        or event.agent_owner is not None
                    ):
                        raise ValueError(
                            "HLC advance cannot claim an Agent or task owner"
                        )
                    if set(payload) != {"hlc_wire"} or not isinstance(
                        payload.get("hlc_wire"), str
                    ):
                        raise ValueError("HLC event payload is invalid")
                    candidate = validate_hlc_wire(payload["hlc_wire"])
                    if advanced_in_transaction is not None:
                        raise ValueError("transaction advances HLC more than once")
                    if high_water is not None and candidate <= high_water:
                        raise ValueError("HLC high-water did not advance")
                    high_water = candidate
                    advanced_in_transaction = candidate
                elif event.event_type == IDENTITY_RESERVED_EVENT:
                    reservation_events += 1
                    if reservation_events > 1:
                        raise ValueError(
                            "transaction reserves more than one Agent identity"
                        )
                    reservation = _wire_validate(IdentityReservation, payload)
                    if reservation.task_execution_id in startup_name_retirements:
                        raise ValueError("retired Task cannot allocate another Agent identity")
                    if reservation.reserved_sequence != transaction.sequence:
                        raise ValueError(
                            "reservation sequence does not match its transaction"
                        )
                    if reservation.reservation_id in reservations:
                        raise ValueError("reservation ID is duplicated")
                    if reservation.reservation_key_sha256 in reservation_keys:
                        raise ValueError("reservation key is duplicated")
                    if reservation.scoped_external_idempotency_key in scoped_external_keys:
                        raise ValueError(
                            "Main scoped external idempotency key is duplicated"
                        )
                    if (
                        reservation.external_idempotency_scope_sha256 is not None
                        and reservation.external_idempotency_scope_sha256 in external_indexes
                    ):
                        raise ValueError(
                            "Main external idempotency index is duplicated"
                        )
                    if reservation.main_task_execution_index_sha256 in task_indexes:
                        raise ValueError("Main TaskExecution index is duplicated")
                    child_index = (
                        reservation.task_execution_id,
                        reservation.parent_main_agent,
                        reservation.assignment_id,
                    )
                    if reservation.lease_kind is NameLeaseKind.CHILD and child_index in child_indexes:
                        raise ValueError("Child assignment identity index is duplicated")
                    if reservation.identity.durable_hlc_time != advanced_in_transaction:
                        raise ValueError(
                            "reservation lacks its own committed HLC advance"
                        )
                    if (
                        event.task_execution_id != reservation.task_execution_id
                        or event.agent_owner != reservation.identity.as_ref()
                    ):
                        raise ValueError("reservation event ownership is invalid")
                    if reservation.identity.agent_id in issued_agent_ids:
                        raise ValueError("Agent ID is duplicated in allocator history")
                    if reservation.name_lease.lease_id in leases:
                        raise ValueError("name lease ID is duplicated")
                    name_keys = _name_keys(reservation.name_lease.name_snapshot)
                    if name_keys.intersection(active_names):
                        raise ValueError("two live Agents hold the same name")
                    reservations[reservation.reservation_id] = reservation
                    leases[reservation.name_lease.lease_id] = reservation.name_lease
                    issued_agent_ids.add(reservation.identity.agent_id)
                    reservation_keys.add(reservation.reservation_key_sha256)
                    if reservation.scoped_external_idempotency_key is not None:
                        scoped_external_keys.add(reservation.scoped_external_idempotency_key)
                    if reservation.external_idempotency_scope_sha256 is not None:
                        external_indexes.add(reservation.external_idempotency_scope_sha256)
                    if reservation.main_task_execution_index_sha256 is not None:
                        task_indexes.add(reservation.main_task_execution_index_sha256)
                    if reservation.lease_kind is NameLeaseKind.CHILD:
                        child_indexes.add(child_index)
                    active_names.update(
                        (key, reservation.name_lease.lease_id) for key in name_keys
                    )
                elif event.event_type == IDENTITY_PUBLISHED_EVENT:
                    task_publication_fields = {
                        "reservation_id",
                        "task_execution_id",
                        "ledger_sequence",
                        "transaction_sha256",
                        "task_snapshot_payload_sha256",
                        "main_agent_snapshot_payload_sha256",
                    }
                    child_publication_fields = {
                        "reservation_id",
                        "task_execution_id",
                        "assignment_id",
                        "ledger_sequence",
                        "transaction_sha256",
                        "assignment_snapshot_payload_sha256",
                        "child_identity_payload_sha256",
                        "child_name_lease_payload_sha256",
                        "parent_main_agent_payload_sha256",
                    }
                    payload_fields = frozenset(payload)
                    if (
                        payload_fields
                        not in {
                            frozenset(task_publication_fields),
                            frozenset(child_publication_fields),
                        }
                        or not isinstance(payload.get("reservation_id"), str)
                    ):
                        raise ValueError("identity publication payload is invalid")
                    if payload_fields == task_publication_fields:
                        evidence: IdentityPublicationEvidence = _wire_validate(
                            TaskIdentityPublicationEvidence,
                            {
                                "schema_version": STORE_SCHEMA_VERSION,
                                **{
                                    key: value
                                    for key, value in payload.items()
                                    if key != "reservation_id"
                                },
                            },
                        )
                    else:
                        evidence = _wire_validate(
                            ChildAssignmentPublicationEvidence,
                            {
                                "schema_version": STORE_SCHEMA_VERSION,
                                **{
                                    key: value
                                    for key, value in payload.items()
                                    if key != "reservation_id"
                                },
                            },
                        )
                    reservation = reservations.get(payload["reservation_id"])
                    if reservation is None:
                        raise ValueError("identity publication has no reservation")
                    if evidence.task_execution_id != reservation.task_execution_id:
                        raise ValueError(
                            "identity publication task evidence is foreign"
                        )
                    if reservation.lease_kind is NameLeaseKind.MAIN and not isinstance(
                        evidence,
                        TaskIdentityPublicationEvidence,
                    ):
                        raise ValueError("Main reservation has Child publication evidence")
                    if reservation.lease_kind is NameLeaseKind.CHILD:
                        if not isinstance(evidence, ChildAssignmentPublicationEvidence):
                            raise ValueError(
                                "Child reservation lacks ChildAssignment publication evidence"
                            )
                        if evidence.assignment_id != reservation.assignment_id:
                            raise ValueError(
                                "Child publication evidence binds another assignment"
                            )
                    if (
                        event.task_execution_id != reservation.task_execution_id
                        or event.agent_owner != reservation.identity.as_ref()
                    ):
                        raise ValueError("identity publication ownership is invalid")
                    if reservation.published_to_task_ledger:
                        if reservation.publication_evidence != evidence:
                            raise ValueError("identity publication replay conflicts")
                        continue
                    published = reservation.model_copy(
                        update={
                            "published_to_task_ledger": True,
                            "published_task_ledger_sequence": evidence.ledger_sequence,
                            "published_allocator_sequence": transaction.sequence,
                            "publication_evidence": evidence,
                        }
                    )
                    reservations[reservation.reservation_id] = published
                elif event.event_type == UNPUBLISHED_CHILD_COMPENSATED_EVENT:
                    fact = _wire_validate(
                        UnpublishedChildIdentityCompensationFact,
                        payload,
                    )
                    reservation = reservations.get(fact.reservation_id)
                    if reservation is None:
                        raise ValueError(
                            "unpublished Child compensation has no reservation"
                        )
                    if (
                        reservation.lease_kind is not NameLeaseKind.CHILD
                        or reservation.published_to_task_ledger
                        or fact.reservation_id in unpublished_compensations
                        or fact.evidence.task_execution_id
                        != reservation.task_execution_id
                        or fact.evidence.assignment_id != reservation.assignment_id
                        or fact.evidence.identity_reservation_sha256
                        != canonical_sha256(reservation)
                        or fact.evidence.name_lease_id
                        != reservation.name_lease.lease_id
                        or fact.evidence.name_lease_sha256
                        != canonical_sha256(reservation.name_lease)
                        or fact.returned_sequence != transaction.sequence
                        or event.task_execution_id != reservation.task_execution_id
                        or event.agent_owner != reservation.identity.as_ref()
                    ):
                        raise ValueError(
                            "unpublished Child compensation evidence is invalid"
                        )
                    unpublished_compensations[fact.reservation_id] = fact
                    for key in _name_keys(reservation.name_lease.name_snapshot):
                        if active_names.get(key) == reservation.name_lease.lease_id:
                            active_names.pop(key)
                elif event.event_type == NAME_LEASE_RELEASED_EVENT:
                    release_fact = _wire_validate(NameLeaseReleaseFact, payload)
                    lease = release_fact.released_lease
                    current = leases.get(lease.lease_id)
                    if current is None or current.state is NameLeaseState.RELEASED:
                        raise ValueError("name release has no reserved lease")
                    if (
                        event.task_execution_id != lease.task_execution_id
                        or event.agent_owner != lease.agent
                    ):
                        raise ValueError("name release ownership is invalid")
                    if lease.released_sequence != transaction.sequence:
                        raise ValueError(
                            "name release sequence does not match transaction"
                        )
                    expected = current.model_copy(
                        update={
                            "state": NameLeaseState.RELEASED,
                            "released_at_unix_ms": lease.released_at_unix_ms,
                            "released_sequence": lease.released_sequence,
                            "release_reason": lease.release_reason,
                        }
                    )
                    if lease != expected:
                        raise ValueError("name release rewrites immutable lease facts")
                    leases[lease.lease_id] = lease
                    release_facts[lease.lease_id] = release_fact
                    for key in _name_keys(lease.name_snapshot):
                        if active_names.get(key) == lease.lease_id:
                            active_names.pop(key)
                    release_failures.pop(lease.lease_id, None)
                elif event.event_type == STARTUP_NAME_OCCUPANCY_RETIRED_EVENT:
                    retirement = _wire_validate(StartupNameOccupancyRetirementFact, payload)
                    task_reservations = tuple(sorted(
                        (item for item in reservations.values() if item.task_execution_id == retirement.task_execution_id),
                        key=lambda item: item.reservation_id,
                    ))
                    mains = tuple(item for item in task_reservations if item.lease_kind is NameLeaseKind.MAIN)
                    if (retirement.task_execution_id in startup_name_retirements
                            or retirement.retired_sequence != transaction.sequence
                            or event.task_execution_id != retirement.task_execution_id
                            or event.agent_owner != retirement.main_agent
                            or len(mains) != 1 or mains[0].identity.as_ref() != retirement.main_agent
                            or retirement.reservation_ids != tuple(item.reservation_id for item in task_reservations)
                            or any(item.lease_kind is NameLeaseKind.CHILD and item.parent_main_agent != retirement.main_agent
                                   for item in task_reservations)):
                        raise ValueError("startup name retirement does not own the complete Task identity set")
                    startup_name_retirements[retirement.task_execution_id] = retirement
                    for reservation in task_reservations:
                        for key in _name_keys(reservation.name_lease.name_snapshot):
                            if active_names.get(key) == reservation.name_lease.lease_id:
                                active_names.pop(key)
                elif event.event_type == NAME_LEASE_RELEASE_FAILED_EVENT:
                    failure = _wire_validate(NameReleaseFailure, payload)
                    current = leases.get(failure.lease_id)
                    if current is None or current.state is not NameLeaseState.RESERVED:
                        raise ValueError("release failure has no reserved lease")
                    if (
                        event.task_execution_id != current.task_execution_id
                        or event.agent_owner != current.agent
                    ):
                        raise ValueError("release failure ownership is invalid")
                    if failure.recorded_sequence != transaction.sequence:
                        raise ValueError(
                            "release failure sequence does not match transaction"
                        )
                    release_failures[failure.lease_id] = failure
                else:
                    raise ValueError("unsupported allocator event type")
            except (TypeError, ValueError) as exc:
                raise LedgerCorruptionError(
                    f"allocator event {event.event_type} is invalid"
                ) from exc
        previous_sequence = transaction.sequence
        previous_digest = transaction.transaction_sha256

    projection = IdentityAllocatorProjection(
        schema_version=STORE_SCHEMA_VERSION,
        agent_authority_namespace=namespace,
        last_sequence=previous_sequence,
        last_transaction_sha256=previous_digest,
        durable_hlc_high_water=high_water,
        reservations=tuple(reservations[key] for key in sorted(reservations)),
        name_leases=tuple(leases[key] for key in sorted(leases)),
        unpublished_child_compensations=tuple(
            unpublished_compensations[key]
            for key in sorted(unpublished_compensations)
        ),
        release_failures=tuple(
            release_failures[key] for key in sorted(release_failures)
        ),
        startup_name_retirements=tuple(startup_name_retirements[key] for key in sorted(startup_name_retirements)),
    )
    return _AllocatorFoldState(
        projection, reservations, leases, unpublished_compensations,
        release_failures, release_facts, issued_agent_ids, reservation_keys, scoped_external_keys,
        external_indexes, task_indexes, child_indexes, active_names, startup_name_retirements,
    )


def fold_allocator_projection(
    *, namespace: str, transactions: tuple[LedgerTransaction, ...],
) -> IdentityAllocatorProjection:
    return _fold_allocator_state(namespace=namespace, transactions=transactions).projection


class IdentityAllocator:
    """Global single-writer HLC and bilingual name lease authority."""

    def __init__(
        self,
        data_root: Path | str,
        *,
        fault_injector: FaultInjector | None = None,
        name_selector: Callable[[tuple[AgentNameSnapshot, ...]], AgentNameSnapshot]
        | None = None,
    ) -> None:
        self.data_root = _canonical_data_root(data_root)
        self.root = self.data_root / "identity_allocator"
        self.namespace_root = self.root / "namespaces"
        self.fault_injector = fault_injector
        self.name_selector = name_selector
        self._lock = threading.RLock()
        self.namespace_root.mkdir(parents=True, exist_ok=True)
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            self.data_root / "task_state_v2" / ".locks",
            authority_paths=(self.root,),
        )
        self._startup_gate.initialize_empty_root()

    @staticmethod
    def namespace_hash(namespace: str) -> str:
        return hashlib.sha256(namespace.encode("utf-8")).hexdigest()

    def _partition_path(self, namespace: str) -> Path:
        return self.namespace_root / self.namespace_hash(namespace)

    def _ledger(self, namespace: str) -> ImmutableJsonLedger:
        return ImmutableJsonLedger(
            self._partition_path(namespace),
            ledger_id=namespace,
            ledger_kind="identity",
            require_valid_head_for_tail_repair=True,
            fault_injector=self.fault_injector,
            trusted_runtime_root=self.data_root,
        )

    def _fold_state(self, namespace: str) -> _AllocatorFoldState:
        ledger = self._ledger(namespace)
        transactions = ledger.read_transactions()

        def advance(previous):
            length = previous.projection.last_sequence if previous is not None else 0
            if previous is not None and (
                length > len(transactions)
                or (length and transactions[length - 1].transaction_sha256
                    != previous.projection.last_transaction_sha256)
            ):
                previous, length = None, 0
            return _fold_allocator_state(
                namespace=namespace, transactions=transactions[length:], previous=previous,
            )

        return ledger._project_live_value(
            "identity.projection", _fold_allocator_state,
            transactions=transactions, builder=advance,
        )

    def _fold_projection(self, namespace: str) -> IdentityAllocatorProjection:
        return self._fold_state(namespace).projection

    def _rebuild_projection_unfenced(
        self,
        namespace: str,
    ) -> IdentityAllocatorProjection:
        projection = self._fold_projection(namespace)
        try:
            _atomic_write_bytes(
                self._partition_path(namespace) / "name_leases_projection.json",
                canonical_json_bytes(projection),
                fault_injector=self.fault_injector,
                stage="identity_projection",
            )
        except Exception:
            # The projection is disposable. Durable allocation decisions have
            # already been derived from the immutable authority ledger.
            pass
        return projection

    def rebuild_projection(self, namespace: str) -> IdentityAllocatorProjection:
        with self._startup_gate.runtime_fence():
            return self._rebuild_projection_unfenced(namespace)

    def load_projection(self, namespace: str) -> IdentityAllocatorProjection:
        # The disposable disk projection is never authority. The epoch-owned
        # state is derived only from the exact accepted namespace ledger.
        with self._startup_gate.runtime_fence():
            return self._fold_projection(namespace)

    def allocate_hlc(
        self,
        namespace: str,
        *,
        wall_clock: datetime | int | str,
        idempotency_key: str,
        committed_at_unix_ms: int | None = None,
    ) -> str:
        with self._startup_gate.runtime_fence():
            last_conflict: LedgerConflictError | None = None
            for _attempt in range(4):
                try:
                    return self._allocate_hlc_once(
                        namespace,
                        wall_clock=wall_clock,
                        idempotency_key=idempotency_key,
                        committed_at_unix_ms=committed_at_unix_ms,
                    )
                except LedgerConflictError as exc:
                    last_conflict = exc
            assert last_conflict is not None
            raise last_conflict

    def _allocate_hlc_once(
        self,
        namespace: str,
        *,
        wall_clock: datetime | int | str,
        idempotency_key: str,
        committed_at_unix_ms: int | None,
    ) -> str:
        with self._lock:
            ledger = self._ledger(namespace)
            # Accept the complete committed prefix before an idempotent replay;
            # a matching old operation must not conceal later HLC corruption.
            projection = self._fold_projection(namespace)
            transactions = ledger.read_transactions()
            transaction = ledger._transaction_indexes(transactions)[0].get(idempotency_key)
            if transaction is not None:
                if (
                    len(transaction.events) != 1
                    or transaction.events[0].event_type != HLC_ADVANCED_EVENT
                ):
                    raise LedgerCorruptionError(
                        "HLC idempotency key is bound to another operation"
                    )
                event = transaction.events[0]
                return _plain_payload(event)["hlc_wire"]
            candidate = next_hlc(projection.durable_hlc_high_water, wall_clock)
            at = _now_ms() if committed_at_unix_ms is None else committed_at_unix_ms
            event = LedgerEvent.create(
                event_id=f"hlc-{hashlib.sha256(idempotency_key.encode()).hexdigest()[:40]}",
                event_type=HLC_ADVANCED_EVENT,
                payload={"hlc_wire": candidate},
                occurred_at_unix_ms=at,
            )
            transaction = ledger.commit(
                (event,),
                expected_sequence=projection.last_sequence,
                expected_generation=0,
                idempotency_key=idempotency_key,
                committed_at_unix_ms=at,
            )
            durable_event = transaction.events[0]
            durable_candidate = _plain_payload(durable_event)["hlc_wire"]
            try:
                self._rebuild_projection_unfenced(namespace)
            except StoreUnavailableError:
                pass
            return durable_candidate

    @staticmethod
    def _name_collides(
        candidate: AgentNameSnapshot,
        leases: tuple[NameLease, ...],
    ) -> bool:
        for lease in leases:
            if lease.state is not NameLeaseState.RESERVED:
                continue
            existing = lease.name_snapshot
            if _names_collide(existing, candidate):
                return True
        return False

    def _select_name(
        self,
        candidates: Iterable[AgentNameSnapshot],
        *,
        lease_kind: NameLeaseKind,
        projection: IdentityAllocatorProjection,
    ) -> AgentNameSnapshot:
        unique: dict[str, AgentNameSnapshot] = {}
        for candidate in candidates:
            if lease_kind is NameLeaseKind.MAIN:
                if candidate.category is not AgentNameCategory.CONSTELLATION:
                    continue
            elif candidate.category not in CHILD_NAME_CATEGORIES:
                continue
            unique[candidate.name_ref] = candidate
        retired_reservations = {reservation_id for item in projection.startup_name_retirements
                                for reservation_id in item.reservation_ids}
        excluded_leases = {item.evidence.name_lease_id for item in projection.unpublished_child_compensations}
        excluded_leases.update(item.name_lease.lease_id for item in projection.reservations
                               if item.reservation_id in retired_reservations)
        occupying_leases = tuple(lease for lease in projection.name_leases
                                 if lease.state is NameLeaseState.RESERVED and lease.lease_id not in excluded_leases)
        available = tuple(
            unique[key]
            for key in sorted(unique)
            if not self._name_collides(
                unique[key],
                occupying_leases,
            )
        )
        if not available:
            raise NamePoolExhaustedError()
        selected = (
            self.name_selector(available)
            if self.name_selector is not None
            else secrets.choice(available)
        )
        if selected not in available:
            raise ValueError("name selector returned an unavailable catalog entry")
        return selected

    def _retire_task_name_occupancy_for_startup(
        self, execution_id: str, *, source_head_sha256: str,
        stopped_head_sha256: str, lifecycle,
    ) -> StartupNameOccupancyRetirementFact:
        from ..lifecycle import LifecycleController

        if type(lifecycle) is not LifecycleController or lifecycle.task_store.data_root != self.data_root:
            raise NameLeaseConflictError("startup name retirement requires its same-root lifecycle owner")
        with self._startup_gate.recovery_mutation_fence(
            operation="identity.startup.retire_names", target_ref=execution_id,
            source_head_sha256=source_head_sha256,
        ), self._lock:
            view = lifecycle.read_lifecycle_view(execution_id)
            if (view.head_transaction_sha256 != stopped_head_sha256
                    or not ((view.cancel_intent_recorded and view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING)
                            or view.task_execution.lifecycle_state in {TaskLifecycleState.FINALIZING, TaskLifecycleState.TERMINAL})):
                raise NameLeaseConflictError("startup name retirement requires a durably stopped Task")
            namespace = view.main_agent.identity.agent_authority_namespace
            projection = self._fold_projection(namespace)
            reservations = tuple(sorted(
                (item for item in projection.reservations if item.task_execution_id == execution_id),
                key=lambda item: item.reservation_id,
            ))
            mains = tuple(item for item in reservations if item.lease_kind is NameLeaseKind.MAIN)
            if (len(mains) != 1 or mains[0].identity != view.main_agent.identity
                    or mains[0].name_lease.lease_id != view.main_agent.name_lease.lease_id
                    or any(item.lease_kind is NameLeaseKind.CHILD
                           and item.parent_main_agent != view.main_agent.identity.as_ref() for item in reservations)):
                raise NameLeaseConflictError("startup name retirement has foreign identity ownership")
            existing = next((item for item in projection.startup_name_retirements
                             if item.task_execution_id == execution_id), None)
            if existing is not None:
                if existing.reservation_ids != tuple(item.reservation_id for item in reservations):
                    raise LedgerCorruptionError("retired Task identity set changed")
                return existing
            fact = StartupNameOccupancyRetirementFact(
                task_execution_id=execution_id, main_agent=view.main_agent.identity.as_ref(),
                source_authority_sha256=source_head_sha256, stopped_head_sha256=stopped_head_sha256,
                reservation_ids=tuple(item.reservation_id for item in reservations),
                retired_sequence=projection.last_sequence + 1,
                retired_at_unix_ms=view.task_execution.updated_at_unix_ms,
            )
            identity = "startup-name-retirement-" + hashlib.sha256(execution_id.encode("utf-8")).hexdigest()[:48]
            event = LedgerEvent.create(
                event_id=identity, event_type=STARTUP_NAME_OCCUPANCY_RETIRED_EVENT,
                payload=fact.model_dump(mode="json"), task_execution_id=execution_id,
                agent_owner=fact.main_agent, occurred_at_unix_ms=fact.retired_at_unix_ms,
            )
            self._ledger(namespace).commit(
                (event,), expected_sequence=projection.last_sequence, expected_generation=0,
                idempotency_key=identity, committed_at_unix_ms=fact.retired_at_unix_ms,
            )
            self._rebuild_projection_unfenced(namespace)
            return fact

    def reserve_main(
        self,
        *,
        namespace: str,
        task_execution_id: str,
        scoped_external_idempotency_key: str,
        catalog: Iterable[AgentNameSnapshot],
        wall_clock: datetime | int | str,
        reserved_at_unix_ms: int | None = None,
    ) -> IdentityReservation:
        """Reserve from a B04-authenticated scope digest, never a raw caller key."""
        with self._startup_gate.runtime_fence():
            return self._reserve_main_unfenced(
                namespace=namespace,
                task_execution_id=task_execution_id,
                scoped_external_idempotency_key=scoped_external_idempotency_key,
                catalog=catalog,
                wall_clock=wall_clock,
                reserved_at_unix_ms=reserved_at_unix_ms,
            )

    def _reserve_main_for_startup(
        self,
        *,
        namespace: str,
        task_execution_id: str,
        scoped_external_idempotency_key: str,
        catalog: Iterable[AgentNameSnapshot],
        wall_clock: datetime | int | str,
        source_head_sha256: str,
        reserved_at_unix_ms: int | None = None,
    ) -> IdentityReservation:
        with self._startup_gate.recovery_mutation_fence(
            operation="identity.admission.reserve",
            target_ref=task_execution_id,
            source_head_sha256=source_head_sha256,
        ):
            return self._reserve_main_unfenced(
                namespace=namespace,
                task_execution_id=task_execution_id,
                scoped_external_idempotency_key=scoped_external_idempotency_key,
                catalog=catalog,
                wall_clock=wall_clock,
                reserved_at_unix_ms=reserved_at_unix_ms,
            )

    def _reserve_main_unfenced(
        self,
        *,
        namespace: str,
        task_execution_id: str,
        scoped_external_idempotency_key: str,
        catalog: Iterable[AgentNameSnapshot],
        wall_clock: datetime | int | str,
        reserved_at_unix_ms: int | None,
    ) -> IdentityReservation:
        if not _is_canonical_scoped_external_key(scoped_external_idempotency_key):
            raise NameLeaseConflictError(
                "Main reservation requires a canonical scoped external idempotency digest"
            )
        external_index_sha256 = _reservation_key(
            ("main_external", namespace, scoped_external_idempotency_key)
        )
        task_index_sha256 = _reservation_key(
            ("main_task", namespace, task_execution_id)
        )
        return self._reserve(
            namespace=namespace,
            task_execution_id=task_execution_id,
            reservation_key_sha256=external_index_sha256,
            scoped_external_idempotency_key=scoped_external_idempotency_key,
            external_idempotency_scope_sha256=external_index_sha256,
            main_task_execution_index_sha256=task_index_sha256,
            lease_kind=NameLeaseKind.MAIN,
            catalog=catalog,
            wall_clock=wall_clock,
            reserved_at_unix_ms=reserved_at_unix_ms,
        )

    def reserve_child(
        self,
        *,
        namespace: str,
        task_execution_id: str,
        parent_main_agent: AgentIdentityRef,
        assignment_id: str,
        slot_index: int,
        catalog: Iterable[AgentNameSnapshot],
        wall_clock: datetime | int | str,
        reserved_at_unix_ms: int | None = None,
    ) -> IdentityReservation:
        with self._startup_gate.runtime_fence():
            if parent_main_agent.agent_authority_namespace != namespace:
                raise NameLeaseConflictError(
                    "child parent belongs to another authority"
                )
            if type(slot_index) is not int or slot_index < 0:
                raise NameLeaseConflictError(
                    "child slot index must be a non-negative integer"
                )
            key_sha256 = _reservation_key(
                (
                    "child",
                    namespace,
                    task_execution_id,
                    parent_main_agent.agent_id,
                    assignment_id,
                )
            )
            return self._reserve(
                namespace=namespace,
                task_execution_id=task_execution_id,
                reservation_key_sha256=key_sha256,
                lease_kind=NameLeaseKind.CHILD,
                catalog=catalog,
                wall_clock=wall_clock,
                reserved_at_unix_ms=reserved_at_unix_ms,
                parent_main_agent=parent_main_agent,
                assignment_id=assignment_id,
                child_slot_index=slot_index,
            )

    def _reserve(
        self,
        *,
        namespace: str,
        task_execution_id: str,
        reservation_key_sha256: str,
        scoped_external_idempotency_key: str | None = None,
        external_idempotency_scope_sha256: str | None = None,
        main_task_execution_index_sha256: str | None = None,
        lease_kind: NameLeaseKind,
        catalog: Iterable[AgentNameSnapshot],
        wall_clock: datetime | int | str,
        reserved_at_unix_ms: int | None,
        parent_main_agent: AgentIdentityRef | None = None,
        assignment_id: str | None = None,
        child_slot_index: int | None = None,
    ) -> IdentityReservation:
        catalog_entries = tuple(catalog)
        last_conflict: LedgerConflictError | None = None
        for _attempt in range(4):
            try:
                return self._reserve_once(
                    namespace=namespace,
                    task_execution_id=task_execution_id,
                    reservation_key_sha256=reservation_key_sha256,
                    scoped_external_idempotency_key=(scoped_external_idempotency_key),
                    external_idempotency_scope_sha256=(
                        external_idempotency_scope_sha256
                    ),
                    main_task_execution_index_sha256=(main_task_execution_index_sha256),
                    lease_kind=lease_kind,
                    catalog=catalog_entries,
                    wall_clock=wall_clock,
                    reserved_at_unix_ms=reserved_at_unix_ms,
                    parent_main_agent=parent_main_agent,
                    assignment_id=assignment_id,
                    child_slot_index=child_slot_index,
                )
            except LedgerConflictError as exc:
                last_conflict = exc
        assert last_conflict is not None
        raise last_conflict

    def _reserve_once(
        self,
        *,
        namespace: str,
        task_execution_id: str,
        reservation_key_sha256: str,
        scoped_external_idempotency_key: str | None,
        external_idempotency_scope_sha256: str | None,
        main_task_execution_index_sha256: str | None,
        lease_kind: NameLeaseKind,
        catalog: tuple[AgentNameSnapshot, ...],
        wall_clock: datetime | int | str,
        reserved_at_unix_ms: int | None,
        parent_main_agent: AgentIdentityRef | None = None,
        assignment_id: str | None = None,
        child_slot_index: int | None = None,
    ) -> IdentityReservation:
        with self._lock:
            projection = self._fold_projection(namespace)
            if lease_kind is NameLeaseKind.MAIN:
                assert external_idempotency_scope_sha256 is not None
                assert main_task_execution_index_sha256 is not None
                assert scoped_external_idempotency_key is not None
                by_external = projection.main_reservation_by_external_index(
                    external_idempotency_scope_sha256
                )
                by_task = projection.main_reservation_by_task_index(
                    main_task_execution_index_sha256
                )
                if by_external is not None or by_task is not None:
                    if (
                        by_external is not None
                        and by_task is not None
                        and by_external.reservation_id == by_task.reservation_id
                    ):
                        return by_external
                    if by_external is not None and (
                        by_external.task_execution_id != task_execution_id
                        or by_external.main_task_execution_index_sha256
                        != main_task_execution_index_sha256
                    ):
                        raise NameLeaseConflictError(
                            "scoped external idempotency key is bound to another task"
                        )
                    raise NameLeaseConflictError(
                        "TaskExecution is bound to another Main reservation"
                    )
            existing = projection.reservation_by_key(reservation_key_sha256)
            if existing is not None:
                if (
                    lease_kind is NameLeaseKind.CHILD
                    and existing.child_slot_index != child_slot_index
                ):
                    raise NameLeaseConflictError(
                        "Child assignment is already bound to another slot"
                    )
                return existing

            if any(item.task_execution_id == task_execution_id for item in projection.startup_name_retirements):
                raise NameLeaseConflictError("retired Task cannot allocate another Agent identity")
            selected = self._select_name(
                catalog,
                lease_kind=lease_kind,
                projection=projection,
            )
            hlc = next_hlc(projection.durable_hlc_high_water, wall_clock)
            sequence = projection.last_sequence + 1
            at = _now_ms() if reserved_at_unix_ms is None else reserved_at_unix_ms
            identity = AgentIdentity(
                agent_authority_namespace=namespace,
                agent_id=f"{selected.english_name_key}@{hlc}",
                agent_kind=(
                    AgentKind.MAIN
                    if lease_kind is NameLeaseKind.MAIN
                    else AgentKind.CHILD
                ),
                english_name_key=selected.english_name_key,
                durable_hlc_time=hlc,
            )
            reservation_id = f"reservation-{reservation_key_sha256[:48]}"
            lease_id = f"name-lease-{reservation_key_sha256[:48]}"
            lease = NameLease(
                lease_id=lease_id,
                lease_kind=lease_kind,
                agent=identity.as_ref(),
                name_snapshot=selected,
                task_execution_id=task_execution_id,
                parent_main_agent=parent_main_agent,
                assignment_id=assignment_id,
                state=NameLeaseState.RESERVED,
                reserved_at_unix_ms=at,
                reserved_sequence=sequence,
                released_at_unix_ms=None,
                released_sequence=None,
                release_reason=None,
            )
            reservation = IdentityReservation(
                schema_version=STORE_SCHEMA_VERSION,
                reservation_id=reservation_id,
                reservation_key_sha256=reservation_key_sha256,
                scoped_external_idempotency_key=scoped_external_idempotency_key,
                external_idempotency_scope_sha256=(external_idempotency_scope_sha256),
                main_task_execution_index_sha256=main_task_execution_index_sha256,
                lease_kind=lease_kind,
                identity=identity,
                name_lease=lease,
                task_execution_id=task_execution_id,
                parent_main_agent=parent_main_agent,
                assignment_id=assignment_id,
                child_slot_index=child_slot_index,
                reserved_sequence=sequence,
                reserved_at_unix_ms=at,
                published_to_task_ledger=False,
                published_task_ledger_sequence=None,
                published_allocator_sequence=None,
                publication_evidence=None,
            )
            events = (
                LedgerEvent.create(
                    event_id=f"hlc-{reservation_key_sha256[:48]}",
                    event_type=HLC_ADVANCED_EVENT,
                    payload={"hlc_wire": hlc},
                    occurred_at_unix_ms=at,
                ),
                LedgerEvent.create(
                    event_id=f"reserve-{reservation_key_sha256[:48]}",
                    event_type=IDENTITY_RESERVED_EVENT,
                    payload=reservation.model_dump(mode="json"),
                    task_execution_id=task_execution_id,
                    agent_owner=identity.as_ref(),
                    occurred_at_unix_ms=at,
                ),
            )
            transaction = self._ledger(namespace).commit(
                events,
                expected_sequence=projection.last_sequence,
                expected_generation=0,
                idempotency_key=f"reserve-{reservation_key_sha256}",
                committed_at_unix_ms=at,
            )
            durable = next(
                event
                for event in transaction.events
                if event.event_type == IDENTITY_RESERVED_EVENT
            )
            result = _wire_validate(IdentityReservation, _plain_payload(durable))
            try:
                self._rebuild_projection_unfenced(namespace)
            except StoreUnavailableError:
                pass
            return result

    def mark_published(
        self,
        *,
        namespace: str,
        reservation_id: str,
        task_ledger_sequence: int,
        task_store,
        committed_at_unix_ms: int | None = None,
    ) -> IdentityReservation:
        with self._startup_gate.runtime_fence():
            return self._mark_published_unfenced(
                namespace=namespace,
                reservation_id=reservation_id,
                task_ledger_sequence=task_ledger_sequence,
                task_store=task_store,
                committed_at_unix_ms=committed_at_unix_ms,
                expected_task_execution_id=None,
            )

    def _mark_published_for_startup(
        self,
        *,
        namespace: str,
        reservation_id: str,
        task_execution_id: str,
        task_ledger_sequence: int,
        task_store,
        source_head_sha256: str,
        committed_at_unix_ms: int | None = None,
    ) -> IdentityReservation:
        with self._startup_gate.recovery_mutation_fence(
            operation="identity.admission.publish",
            target_ref=task_execution_id,
            source_head_sha256=source_head_sha256,
        ):
            return self._mark_published_unfenced(
                namespace=namespace,
                reservation_id=reservation_id,
                task_ledger_sequence=task_ledger_sequence,
                task_store=task_store,
                committed_at_unix_ms=committed_at_unix_ms,
                expected_task_execution_id=task_execution_id,
            )

    def _mark_published_unfenced(
        self,
        *,
        namespace: str,
        reservation_id: str,
        task_ledger_sequence: int,
        task_store,
        committed_at_unix_ms: int | None,
        expected_task_execution_id: str | None,
    ) -> IdentityReservation:
        with self._lock:
            if task_store.data_root != self.data_root:
                raise NameLeaseConflictError(
                    "identity and task stores use different canonical data roots"
                )
            projection = self._fold_projection(namespace)
            reservation = projection.reservation_by_id(reservation_id)
            if reservation is None:
                raise NameLeaseConflictError("identity reservation does not exist")
            if (
                expected_task_execution_id is not None
                and reservation.task_execution_id != expected_task_execution_id
            ):
                raise NameLeaseConflictError(
                    "startup publication belongs to another TaskExecution"
                )
            if (
                projection.unpublished_compensation_by_reservation(reservation_id)
                is not None
            ):
                raise NameLeaseConflictError(
                    "compensated unpublished Child identity cannot be published"
                )
            try:
                evidence = task_store.identity_publication_evidence(
                    reservation.task_execution_id,
                    ledger_sequence=task_ledger_sequence,
                    identity=reservation.identity,
                    name_lease=reservation.name_lease,
                )
            except (LedgerConflictError, LedgerCorruptionError, ValueError) as exc:
                raise NameLeaseConflictError(
                    "Task ledger lacks matching identity publication evidence"
                ) from exc
            if reservation.published_to_task_ledger:
                if reservation.publication_evidence != evidence:
                    raise NameLeaseConflictError(
                        "identity publication evidence conflicts"
                    )
                return reservation
            at = _now_ms() if committed_at_unix_ms is None else committed_at_unix_ms
            event = LedgerEvent.create(
                event_id=f"publish-{hashlib.sha256(reservation_id.encode()).hexdigest()[:48]}",
                event_type=IDENTITY_PUBLISHED_EVENT,
                payload={
                    "reservation_id": reservation_id,
                    **evidence.model_dump(mode="json", exclude={"schema_version"}),
                },
                task_execution_id=reservation.task_execution_id,
                agent_owner=reservation.identity.as_ref(),
                occurred_at_unix_ms=at,
            )
            self._ledger(namespace).commit(
                (event,),
                expected_sequence=projection.last_sequence,
                expected_generation=0,
                idempotency_key=f"publish-{reservation.reservation_key_sha256}",
                committed_at_unix_ms=at,
            )
            published = self._rebuild_projection_unfenced(
                namespace
            ).reservation_by_id(reservation_id)
            if published is None:
                raise LedgerCorruptionError("published reservation disappeared")
            return published

    def compensate_unpublished_child(
        self,
        *,
        namespace: str,
        reservation_id: str,
        task_store,
        compensated_at_unix_ms: int | None = None,
    ) -> UnpublishedChildIdentityCompensationFact:
        """Return a never-published Child name after exact B08/B06 compensation."""

        with self._startup_gate.runtime_fence():
            return self._compensate_unpublished_child_unfenced(
                namespace=namespace,
                reservation_id=reservation_id,
                task_store=task_store,
                compensated_at_unix_ms=compensated_at_unix_ms,
            )

    def _compensate_unpublished_child_unfenced(
        self,
        *,
        namespace: str,
        reservation_id: str,
        task_store,
        compensated_at_unix_ms: int | None,
    ) -> UnpublishedChildIdentityCompensationFact:

        with self._lock:
            if task_store.data_root != self.data_root:
                raise NameLeaseConflictError(
                    "identity and task stores use different canonical data roots"
                )
            projection = self._fold_projection(namespace)
            reservation = projection.reservation_by_id(reservation_id)
            if reservation is None:
                raise NameLeaseConflictError("identity reservation does not exist")
            if (
                reservation.lease_kind is not NameLeaseKind.CHILD
                or reservation.assignment_id is None
            ):
                raise NameLeaseConflictError(
                    "only unpublished Child reservations may be compensated"
                )
            if reservation.published_to_task_ledger:
                raise NameLeaseReleaseBlockedError(
                    "published Child identity requires durable ChildResult release"
                )
            try:
                evidence = task_store.unpublished_child_compensation_evidence(
                    reservation.task_execution_id,
                    assignment_id=reservation.assignment_id,
                    identity_reservation_id=reservation.reservation_id,
                    identity_reservation_sha256=canonical_sha256(reservation),
                    name_lease=reservation.name_lease,
                )
            except (LedgerConflictError, LedgerCorruptionError, ValueError) as exc:
                raise NameLeaseReleaseBlockedError(
                    "unpublished Child compensation evidence is incomplete"
                ) from exc
            existing = projection.unpublished_compensation_by_reservation(
                reservation_id
            )
            if existing is not None:
                if existing.evidence != evidence:
                    raise NameLeaseConflictError(
                        "unpublished Child identity is bound to another compensation"
                    )
                return existing
            at = (
                _now_ms()
                if compensated_at_unix_ms is None
                else compensated_at_unix_ms
            )
            fact = UnpublishedChildIdentityCompensationFact(
                schema_version=STORE_SCHEMA_VERSION,
                reservation_id=reservation_id,
                evidence=evidence,
                name_returned_to_pool=True,
                returned_sequence=projection.last_sequence + 1,
                returned_at_unix_ms=at,
            )
            event = LedgerEvent.create(
                event_id=(
                    "compensate-unpublished-"
                    + hashlib.sha256(reservation_id.encode()).hexdigest()[:40]
                ),
                event_type=UNPUBLISHED_CHILD_COMPENSATED_EVENT,
                payload=fact.model_dump(mode="json"),
                task_execution_id=reservation.task_execution_id,
                agent_owner=reservation.identity.as_ref(),
                occurred_at_unix_ms=at,
            )
            self._ledger(namespace).commit(
                (event,),
                expected_sequence=projection.last_sequence,
                expected_generation=0,
                idempotency_key=(
                    "compensate-unpublished-" + reservation.reservation_key_sha256
                ),
                committed_at_unix_ms=at,
            )
            durable = self._rebuild_projection_unfenced(
                namespace
            ).unpublished_compensation_by_reservation(reservation_id)
            if durable is None:
                raise LedgerCorruptionError(
                    "unpublished Child compensation disappeared"
                )
            return durable

    def _release_fact_for(
        self,
        namespace: str,
        lease_id: str,
    ) -> NameLeaseReleaseFact:
        fact = self._fold_state(namespace).release_facts.get(lease_id)
        if fact is None:
            raise LedgerCorruptionError("name release fact is missing or ambiguous")
        return fact

    def release_name(
        self,
        *,
        namespace: str,
        lease_id: str,
        reason: NameLeaseReleaseReason,
        released_at_unix_ms: int | None = None,
        final_store=None,
        final_record_id: str | None = None,
        task_store=None,
        child_result_ref: str | None = None,
    ) -> NameLease:
        with self._startup_gate.runtime_fence():
            return self._release_name_unfenced(
                namespace=namespace,
                lease_id=lease_id,
                reason=reason,
                released_at_unix_ms=released_at_unix_ms,
                final_store=final_store,
                final_record_id=final_record_id,
                task_store=task_store,
                child_result_ref=child_result_ref,
            )

    def _release_name_unfenced(
        self,
        *,
        namespace: str,
        lease_id: str,
        reason: NameLeaseReleaseReason,
        released_at_unix_ms: int | None,
        final_store,
        final_record_id: str | None,
        task_store,
        child_result_ref: str | None,
    ) -> NameLease:
        with self._lock:
            projection = self._fold_projection(namespace)
            lease = projection.lease_by_id(lease_id)
            if lease is None:
                raise NameLeaseConflictError("name lease does not exist")
            main_evidence = None
            child_evidence = None
            if lease.lease_kind is NameLeaseKind.MAIN:
                if (
                    reason is not NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE
                    or final_store is None
                    or final_record_id is None
                    or final_store.data_root != self.data_root
                ):
                    raise NameLeaseReleaseBlockedError(
                        "MainAgent name requires canonical FinalLedger cleanup evidence"
                    )
                try:
                    main_evidence = final_store.main_name_release_evidence(
                        final_record_id=final_record_id,
                        namespace=namespace,
                        lease_id=lease_id,
                    )
                except StoreError as exc:
                    raise NameLeaseReleaseBlockedError(
                        "MainAgent cleanup evidence is not closed"
                    ) from exc
            else:
                if (
                    reason is not NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED
                    or child_result_ref is None
                    or (task_store is None) == (final_store is None)
                    or (
                        task_store is not None
                        and task_store.data_root != self.data_root
                    )
                    or (
                        final_store is not None
                        and (
                            final_store.data_root != self.data_root
                            or final_record_id is None
                        )
                    )
                ):
                    raise NameLeaseReleaseBlockedError(
                        "ChildAgent name requires canonical child result evidence"
                    )
                try:
                    if task_store is not None:
                        child_evidence = task_store.child_result_evidence(
                            lease.task_execution_id,
                            child_result_record_id=child_result_ref,
                        )
                    else:
                        final = final_store.record_by_final_id(final_record_id)
                        if (
                            final.task_execution_id != lease.task_execution_id
                            or lease.assignment_id
                            not in final.unclosed_child_assignment_ids
                        ):
                            raise NameLeaseReleaseBlockedError(
                                "ChildAgent is outside the FinalLedger obligations"
                            )
                        child_evidence = final_store.child_result_evidence(
                            lease.task_execution_id,
                            child_result_record_id=child_result_ref,
                        )
                except (StoreError, LedgerConflictError, LedgerCorruptionError, ValueError) as exc:
                    raise NameLeaseReleaseBlockedError(
                        "ChildAgent durable result evidence is missing"
                    ) from exc
                result = child_evidence.child_result
                if (
                    result.resource_state is not ChildResourceState.RELEASED
                    or result.task_execution_id != lease.task_execution_id
                    or result.child_identity.as_ref() != lease.agent
                    or result.child_name_snapshot != lease.name_snapshot
                    or result.parent_main_agent != lease.parent_main_agent
                    or result.assignment_id != lease.assignment_id
                ):
                    raise NameLeaseReleaseBlockedError(
                        "ChildAgent result does not close this exact name lease"
                    )
            if lease.state is NameLeaseState.RELEASED:
                fact = self._release_fact_for(namespace, lease_id)
                if lease.lease_kind is NameLeaseKind.MAIN:
                    assert main_evidence is not None
                    if (
                        fact.final_record_id != final_record_id
                        or fact.final_record_sha256 != main_evidence.final_record_sha256
                        or fact.cleanup_continuation_id
                        != main_evidence.cleanup_continuation_id
                        or fact.cleanup_last_sequence
                        != main_evidence.cleanup_last_sequence
                    ):
                        raise NameLeaseConflictError(
                            "released MainAgent name is bound to another final record"
                        )
                else:
                    assert child_evidence is not None
                    if (
                        fact.child_result_ref != child_result_ref
                        or fact.child_result_payload_sha256
                        != child_evidence.event_payload_sha256
                        or fact.child_result_transaction_sha256
                        != child_evidence.transaction_sha256
                        or fact.child_result_ledger_sequence
                        != child_evidence.ledger_sequence
                    ):
                        raise NameLeaseConflictError(
                            "released ChildAgent name is bound to another result"
                        )
                return lease
            at = _now_ms() if released_at_unix_ms is None else released_at_unix_ms
            released = lease.model_copy(
                update={
                    "state": NameLeaseState.RELEASED,
                    "released_at_unix_ms": at,
                    "released_sequence": projection.last_sequence + 1,
                    "release_reason": reason,
                }
            )
            release_fact = NameLeaseReleaseFact(
                schema_version=STORE_SCHEMA_VERSION,
                released_lease=released,
                final_record_id=(
                    main_evidence.final_record_id if main_evidence is not None else None
                ),
                final_record_sha256=(
                    main_evidence.final_record_sha256
                    if main_evidence is not None
                    else None
                ),
                cleanup_continuation_id=(
                    main_evidence.cleanup_continuation_id
                    if main_evidence is not None
                    else None
                ),
                cleanup_last_sequence=(
                    main_evidence.cleanup_last_sequence
                    if main_evidence is not None
                    else None
                ),
                child_result_ref=(
                    child_evidence.child_result.child_result_record_id
                    if child_evidence is not None
                    else None
                ),
                child_result_payload_sha256=(
                    child_evidence.event_payload_sha256
                    if child_evidence is not None
                    else None
                ),
                child_result_transaction_sha256=(
                    child_evidence.transaction_sha256
                    if child_evidence is not None
                    else None
                ),
                child_result_ledger_sequence=(
                    child_evidence.ledger_sequence
                    if child_evidence is not None
                    else None
                ),
            )
            event = LedgerEvent.create(
                event_id=f"release-{hashlib.sha256(lease_id.encode()).hexdigest()[:48]}",
                event_type=NAME_LEASE_RELEASED_EVENT,
                payload=release_fact.model_dump(mode="json"),
                task_execution_id=lease.task_execution_id,
                agent_owner=lease.agent,
                occurred_at_unix_ms=at,
            )
            self._ledger(namespace).commit(
                (event,),
                expected_sequence=projection.last_sequence,
                expected_generation=0,
                idempotency_key=f"release-{hashlib.sha256(lease_id.encode()).hexdigest()}",
                committed_at_unix_ms=at,
            )
            durable_lease = self._rebuild_projection_unfenced(
                namespace
            ).lease_by_id(lease_id)
            if durable_lease is None:
                raise LedgerCorruptionError("released name lease disappeared")
            return durable_lease

    def record_release_failure(
        self,
        *,
        namespace: str,
        lease_id: str,
        error_code: str,
        recorded_at_unix_ms: int | None = None,
    ) -> NameReleaseFailure:
        with self._startup_gate.runtime_fence():
            return self._record_release_failure_unfenced(
                namespace=namespace,
                lease_id=lease_id,
                error_code=error_code,
                recorded_at_unix_ms=recorded_at_unix_ms,
            )

    def _record_release_failure_unfenced(
        self,
        *,
        namespace: str,
        lease_id: str,
        error_code: str,
        recorded_at_unix_ms: int | None,
    ) -> NameReleaseFailure:
        with self._lock:
            projection = self._fold_projection(namespace)
            lease = projection.lease_by_id(lease_id)
            if lease is None or lease.state is not NameLeaseState.RESERVED:
                raise NameLeaseConflictError(
                    "release failure requires a reserved lease"
                )
            at = _now_ms() if recorded_at_unix_ms is None else recorded_at_unix_ms
            sequence = projection.last_sequence + 1
            failure = NameReleaseFailure(
                lease_id=lease_id,
                error_code=error_code,
                recorded_sequence=sequence,
                recorded_at_unix_ms=at,
            )
            event = LedgerEvent.create(
                event_id=f"release-failed-{sequence}-{hashlib.sha256(lease_id.encode()).hexdigest()[:32]}",
                event_type=NAME_LEASE_RELEASE_FAILED_EVENT,
                payload=failure.model_dump(mode="json"),
                task_execution_id=lease.task_execution_id,
                agent_owner=lease.agent,
                occurred_at_unix_ms=at,
            )
            self._ledger(namespace).commit(
                (event,),
                expected_sequence=projection.last_sequence,
                expected_generation=0,
                idempotency_key=(
                    "release-failed-"
                    + hashlib.sha256(f"{lease_id}:{sequence}".encode()).hexdigest()
                ),
                committed_at_unix_ms=at,
            )
            current = self._rebuild_projection_unfenced(namespace)
            return next(
                item for item in current.release_failures if item.lease_id == lease_id
            )

    def unpublished_reservations(
        self, namespace: str
    ) -> tuple[IdentityReservation, ...]:
        projection = self._fold_projection(namespace)
        return tuple(
            item
            for item in projection.reservations
            if not item.published_to_task_ledger
            and projection.unpublished_compensation_by_reservation(
                item.reservation_id
            )
            is None
        )

    def child_reservation_for_assignment(
        self,
        *,
        namespace: str,
        task_execution_id: str,
        parent_main_agent: AgentIdentityRef,
        assignment_id: str,
        slot_index: int | None = None,
    ) -> IdentityReservation | None:
        """Read exact durable Child identity truth, including its slot binding."""

        if parent_main_agent.agent_authority_namespace != namespace:
            raise NameLeaseConflictError("child parent belongs to another authority")
        if slot_index is not None and (type(slot_index) is not int or slot_index < 0):
            raise NameLeaseConflictError(
                "child reservation query has an invalid slot index"
            )
        return self._fold_projection(namespace).child_reservation_for_assignment(
            task_execution_id=task_execution_id,
            parent_main_agent=parent_main_agent,
            assignment_id=assignment_id,
            slot_index=slot_index,
        )

    def is_unpublished_child_compensated(
        self,
        *,
        namespace: str,
        reservation_id: str,
    ) -> bool:
        return (
            self._fold_projection(
                namespace
            ).unpublished_compensation_by_reservation(reservation_id)
            is not None
        )

    def main_reservation_by_external_key(
        self,
        *,
        namespace: str,
        scoped_external_idempotency_key: str,
    ) -> IdentityReservation | None:
        if not _is_canonical_scoped_external_key(scoped_external_idempotency_key):
            raise NameLeaseConflictError(
                "Main reservation query requires a canonical scoped external digest"
            )
        index = _reservation_key(
            ("main_external", namespace, scoped_external_idempotency_key)
        )
        return self._fold_projection(namespace).main_reservation_by_external_index(index)

    def main_reservation_for_task(
        self,
        *,
        namespace: str,
        task_execution_id: str,
    ) -> IdentityReservation | None:
        index = _reservation_key(("main_task", namespace, task_execution_id))
        return self._fold_projection(namespace).main_reservation_by_task_index(index)

    def leases_requiring_reconciliation(
        self,
        namespace: str,
    ) -> tuple[NameReleaseFailure, ...]:
        return self._fold_projection(namespace).release_failures


__all__ = [
    "HlcStateCorruptError",
    "IdentityAllocator",
    "IdentityAllocatorError",
    "IdentityAllocatorProjection",
    "IdentityReservation",
    "NameLeaseConflictError",
    "NameLeaseReleaseBlockedError",
    "NameLeaseReleaseFact",
    "NamePoolExhaustedError",
    "NameReleaseFailure",
    "UNPUBLISHED_CHILD_COMPENSATED_EVENT",
    "UnpublishedChildIdentityCompensationFact",
    "fold_allocator_projection",
    "next_hlc",
    "normalize_wall_clock",
]
