from __future__ import annotations

import hashlib
import json
import os
import tempfile
import threading
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from enum import StrEnum
from pathlib import Path
from typing import Literal, Protocol

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from .runtime_config import BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT


PERSONALITY_MODEL_SCHEMA_VERSION: Literal["1.0"] = "1.0"
MAX_USER_CONCURRENCY = 32
MAX_PROBED_CAPACITY = 2**31 - 1
MAX_COUNTER = 2**63 - 1
MAX_STATE_BYTES = 64 * 1024


class _StrictModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)


class PersonalityModelBinding(_StrictModel):
    """The complete personality route. There is deliberately no fallback route."""

    channel_id: str = Field(min_length=1, max_length=512)
    model_id: str = Field(min_length=1, max_length=512)

    @field_validator("channel_id", "model_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        normalized = value.strip()
        if not normalized:
            raise ValueError("model binding identifiers cannot be empty")
        if any(ord(character) < 32 or ord(character) == 127 for character in normalized):
            raise ValueError("model binding identifiers cannot contain control characters")
        return normalized


def personality_model_configuration_fingerprint(
    binding: PersonalityModelBinding,
) -> str:
    payload = json.dumps(
        {
            "channel_id": binding.channel_id,
            "model_id": binding.model_id,
            "namespace": "beichen.personality-model.binding.v1",
        },
        ensure_ascii=True,
        separators=(",", ":"),
        sort_keys=True,
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


class CapacityProbeStatus(StrEnum):
    NOT_REQUIRED = "not_required"
    SUCCEEDED = "succeeded"
    FAILED = "failed"


class CapacityProbeFailure(StrEnum):
    PROBE_ERROR = "probe_error"
    INVALID_RESULT = "invalid_result"


class CapacityProbeRecord(_StrictModel):
    status: CapacityProbeStatus
    probed_capacity: int | None = Field(
        default=None,
        ge=1,
        le=MAX_PROBED_CAPACITY,
        strict=True,
    )
    probed_at: datetime | None = None
    configuration_fingerprint: str = Field(pattern=r"^[0-9a-f]{64}$")
    failure_reason: CapacityProbeFailure | None = None

    @field_validator("probed_at")
    @classmethod
    def validate_timestamp(cls, value: datetime | None) -> datetime | None:
        if value is None:
            return None
        if value.tzinfo is None or value.utcoffset() is None:
            raise ValueError("capacity probe timestamps must include a timezone")
        return value.astimezone(timezone.utc)

    @model_validator(mode="after")
    def validate_shape(self) -> CapacityProbeRecord:
        if self.status == CapacityProbeStatus.NOT_REQUIRED:
            if any(
                value is not None
                for value in (
                    self.probed_capacity,
                    self.probed_at,
                    self.failure_reason,
                )
            ):
                raise ValueError("a non-required capacity probe cannot contain a result")
        elif self.status == CapacityProbeStatus.SUCCEEDED:
            if self.probed_capacity is None or self.probed_at is None:
                raise ValueError("a successful capacity probe requires capacity and time")
            if self.failure_reason is not None:
                raise ValueError("a successful capacity probe cannot have a failure reason")
        elif (
            self.probed_capacity is not None
            or self.probed_at is None
            or self.failure_reason is None
        ):
            raise ValueError("a failed capacity probe requires time and a failure reason")
        return self


class PersonalityModelState(_StrictModel):
    schema_version: Literal["1.0"] = PERSONALITY_MODEL_SCHEMA_VERSION
    revision: int = Field(ge=1, le=MAX_COUNTER, strict=True)
    generation: int = Field(ge=1, le=MAX_COUNTER, strict=True)
    binding: PersonalityModelBinding
    user_max_concurrency: int = Field(
        default=1,
        ge=1,
        le=MAX_USER_CONCURRENCY,
        strict=True,
    )
    capacity_probe: CapacityProbeRecord
    effective_capacity: int = Field(
        default=1,
        ge=1,
        le=MAX_USER_CONCURRENCY,
        strict=True,
    )

    @field_validator("user_max_concurrency", "effective_capacity")
    @classmethod
    def cap_disabled_concurrency(cls, value: int) -> int:
        return min(value, BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT)

    @model_validator(mode="after")
    def validate_capacity(self) -> PersonalityModelState:
        if self.generation > self.revision:
            raise ValueError("generation cannot exceed revision")
        expected_fingerprint = personality_model_configuration_fingerprint(self.binding)
        if self.capacity_probe.configuration_fingerprint != expected_fingerprint:
            raise ValueError("capacity probe fingerprint does not match the binding")
        if (
            self.user_max_concurrency > 1
            and self.capacity_probe.status == CapacityProbeStatus.NOT_REQUIRED
        ):
            raise ValueError("concurrency above one requires a capacity probe result")
        expected_capacity = _effective_capacity(
            self.user_max_concurrency,
            self.capacity_probe,
        )
        if self.effective_capacity != expected_capacity:
            raise ValueError("effective capacity does not match the configured limits")
        return self


class PersonalityModelReadStatus(StrEnum):
    READY = "ready"
    UNAVAILABLE = "unavailable"
    MISSING = "missing"
    CORRUPT = "corrupt"
    UNREADABLE = "unreadable"


class PersonalityModelReadFailure(StrEnum):
    ROUTE_UNAVAILABLE = "route_unavailable"
    FILE_MISSING = "file_missing"
    FILE_DISAPPEARED = "file_disappeared"
    FILE_TOO_LARGE = "file_too_large"
    INVALID_ENCODING = "invalid_encoding"
    INVALID_JSON = "invalid_json"
    INVALID_SCHEMA = "invalid_schema"
    REVISION_ROLLBACK = "revision_rollback"
    REVISION_REUSED = "revision_reused"
    GENERATION_ROLLBACK = "generation_rollback"
    GENERATION_NOT_ADVANCED = "generation_not_advanced"
    GENERATION_JUMP = "generation_jump"
    READ_ERROR = "read_error"


@dataclass(frozen=True, slots=True)
class PersonalityModelSnapshot:
    status: PersonalityModelReadStatus
    state: PersonalityModelState | None
    failure_reason: PersonalityModelReadFailure | None = None
    route_selectable: bool | None = None

    @property
    def revision(self) -> int | None:
        return self.state.revision if self.state is not None else None

    @property
    def expected_revision(self) -> int | None:
        if self.status == PersonalityModelReadStatus.READY or (
            self.status == PersonalityModelReadStatus.UNAVAILABLE
            and self.failure_reason == PersonalityModelReadFailure.ROUTE_UNAVAILABLE
        ):
            return self.revision
        if (
            self.status == PersonalityModelReadStatus.MISSING
            and self.failure_reason == PersonalityModelReadFailure.FILE_MISSING
        ):
            return 0
        return None

    @property
    def binding(self) -> PersonalityModelBinding | None:
        return (
            self.state.binding
            if self.status == PersonalityModelReadStatus.READY and self.state is not None
            else None
        )

    @property
    def effective_capacity(self) -> int | None:
        return (
            self.state.effective_capacity
            if self.status == PersonalityModelReadStatus.READY and self.state is not None
            else None
        )


@dataclass(frozen=True, slots=True)
class PersonalityModelTransition:
    previous_binding: PersonalityModelBinding | None
    next_binding: PersonalityModelBinding
    previous_generation: int
    next_generation: int
    previous_revision: int
    next_revision: int


class SwitchFailureStage(StrEnum):
    PREPARE = "prepare"
    DRAIN = "drain"
    SAVE = "save"
    COMMIT = "commit"


@dataclass(frozen=True, slots=True)
class SwitchFailure:
    stage: SwitchFailureStage
    durable_activation: bool


class SwitchOutcomeKind(StrEnum):
    ACTIVATED = "activated"
    UNCHANGED = "unchanged"
    REVISION_CONFLICT = "revision_conflict"
    STATE_UNAVAILABLE = "state_unavailable"
    COUNTER_EXHAUSTED = "counter_exhausted"
    PREPARE_FAILED = "prepare_failed"
    DRAIN_FAILED = "drain_failed"
    SAVE_FAILED = "save_failed"
    COMMIT_FAILED = "commit_failed"


@dataclass(frozen=True, slots=True)
class SwitchOutcome:
    kind: SwitchOutcomeKind
    snapshot: PersonalityModelSnapshot
    expected_revision: int
    actual_revision: int | None
    transition: PersonalityModelTransition | None = None
    failure: SwitchFailure | None = None
    abort_succeeded: bool | None = None

    @property
    def activated(self) -> bool:
        return self.kind == SwitchOutcomeKind.ACTIVATED

    @property
    def durably_activated(self) -> bool:
        return self.kind in {
            SwitchOutcomeKind.ACTIVATED,
            SwitchOutcomeKind.COMMIT_FAILED,
        }


class ConcurrencyOutcomeKind(StrEnum):
    UPDATED = "updated"
    UNCHANGED = "unchanged"
    REVISION_CONFLICT = "revision_conflict"
    STATE_UNAVAILABLE = "state_unavailable"
    COUNTER_EXHAUSTED = "counter_exhausted"
    SAVE_FAILED = "save_failed"


@dataclass(frozen=True, slots=True)
class ConcurrencyOutcome:
    kind: ConcurrencyOutcomeKind
    snapshot: PersonalityModelSnapshot
    expected_revision: int
    actual_revision: int | None

    @property
    def updated(self) -> bool:
        return self.kind == ConcurrencyOutcomeKind.UPDATED


class CapacityProbe(Protocol):
    """Controlled capability check for exactly one selected model."""

    def probe(self, binding: PersonalityModelBinding) -> int:
        ...


class SwitchBarrier(Protocol):
    """Host fence that drains the old generation before activation."""

    def prepare(self, transition: PersonalityModelTransition) -> None:
        ...

    def drain(self, transition: PersonalityModelTransition) -> None:
        ...

    def commit(self, transition: PersonalityModelTransition) -> None:
        ...

    def abort(
        self,
        transition: PersonalityModelTransition,
        failure: SwitchFailure,
    ) -> None:
        ...


def default_personality_model_state_path() -> Path:
    return (
        Path(__file__).resolve().parents[2]
        / "runtime_state"
        / "beichen_personality_model.json"
    )


class PersonalityModelControlService:
    """Own one durable personality binding and its independently bounded capacity."""

    def __init__(
        self,
        path: str | Path | None = None,
        *,
        capacity_probe: CapacityProbe,
        switch_barrier: SwitchBarrier,
        clock: Callable[[], datetime] | None = None,
        route_provider: Callable[[], Sequence[Mapping[str, object]]] | None = None,
    ) -> None:
        self.path = Path(path or default_personality_model_state_path()).resolve()
        self._capacity_probe = capacity_probe
        self._switch_barrier = switch_barrier
        self._clock = clock or (lambda: datetime.now(timezone.utc))
        self._route_provider = route_provider
        self._lock = _lock_for_path(self.path)
        self._highest_observed_revision = 0
        self._highest_observed_generation = 0
        self._last_ready_state: PersonalityModelState | None = None
        with self._lock:
            self._snapshot = self._read_from_disk()
            self._remember(self._snapshot)
            if self._snapshot.state is not None:
                self._snapshot = self._project_route(self._snapshot, self._catalog(None))

    def snapshot(self) -> PersonalityModelSnapshot:
        with self._lock:
            return _copy_snapshot(self._snapshot)

    def read(
        self,
        *,
        routes: Sequence[Mapping[str, object]] | None = None,
    ) -> PersonalityModelSnapshot:
        with self._lock:
            self._snapshot = self._guard_monotonic(self._read_from_disk())
            self._remember(self._snapshot)
            if self._snapshot.state is not None:
                self._snapshot = self._project_route(self._snapshot, self._catalog(routes))
            return _copy_snapshot(self._snapshot)

    def reload(self) -> PersonalityModelSnapshot:
        return self.read()

    def switch_model(
        self,
        binding: PersonalityModelBinding | Mapping[str, object],
        *,
        expected_revision: int,
        routes: Sequence[Mapping[str, object]] | None = None,
    ) -> SwitchOutcome:
        selected = _validated_binding(binding)
        expected = _revision_value(expected_revision, field_name="expected_revision")
        with self._lock:
            catalog = self._catalog(routes)
            current, disappeared = self._current_for_mutation(catalog)
            if current.status not in {
                PersonalityModelReadStatus.READY,
                PersonalityModelReadStatus.MISSING,
                PersonalityModelReadStatus.UNAVAILABLE,
            } or disappeared or (
                current.status == PersonalityModelReadStatus.UNAVAILABLE
                and current.failure_reason != PersonalityModelReadFailure.ROUTE_UNAVAILABLE
            ):
                return SwitchOutcome(
                    kind=SwitchOutcomeKind.STATE_UNAVAILABLE,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=current.revision,
                )

            old_state = current.state
            actual_revision = old_state.revision if old_state is not None else 0
            if expected != actual_revision:
                return SwitchOutcome(
                    kind=SwitchOutcomeKind.REVISION_CONFLICT,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=actual_revision,
                )
            selected_route = self._find_binding_route(selected, catalog)
            if catalog is not None and selected_route is None:
                return SwitchOutcome(
                    kind=SwitchOutcomeKind.STATE_UNAVAILABLE,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=actual_revision,
                )
            if old_state is not None and old_state.binding == selected:
                return SwitchOutcome(
                    kind=SwitchOutcomeKind.UNCHANGED,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=actual_revision,
                )
            if actual_revision == MAX_COUNTER or (
                old_state is not None and old_state.generation == MAX_COUNTER
            ):
                return SwitchOutcome(
                    kind=SwitchOutcomeKind.COUNTER_EXHAUSTED,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=actual_revision,
                )

            user_max = old_state.user_max_concurrency if old_state is not None else 1
            probe_record = (
                self._probe(selected)
                if user_max > 1
                else _not_required_probe(selected)
            )
            next_state = PersonalityModelState(
                revision=actual_revision + 1,
                generation=(old_state.generation + 1 if old_state is not None else 1),
                binding=selected,
                user_max_concurrency=user_max,
                capacity_probe=probe_record,
                effective_capacity=_effective_capacity(user_max, probe_record),
            )
            transition = PersonalityModelTransition(
                previous_binding=old_state.binding if old_state is not None else None,
                next_binding=selected,
                previous_generation=old_state.generation if old_state is not None else 0,
                next_generation=next_state.generation,
                previous_revision=actual_revision,
                next_revision=next_state.revision,
            )

            failed = self._run_barrier_step(
                SwitchFailureStage.PREPARE,
                transition,
                current,
                expected,
                actual_revision,
                self._switch_barrier.prepare,
            )
            if failed is not None:
                return failed
            failed = self._run_barrier_step(
                SwitchFailureStage.DRAIN,
                transition,
                current,
                expected,
                actual_revision,
                self._switch_barrier.drain,
            )
            if failed is not None:
                return failed

            try:
                self._write_atomically(next_state)
            except OSError:
                failure = SwitchFailure(
                    stage=SwitchFailureStage.SAVE,
                    durable_activation=False,
                )
                return SwitchOutcome(
                    kind=SwitchOutcomeKind.SAVE_FAILED,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=actual_revision,
                    transition=transition,
                    failure=failure,
                    abort_succeeded=self._abort(transition, failure),
                )

            activated = _ready_snapshot(
                next_state,
                route_selectable=(
                    bool(selected_route.get("selectable", selected_route.get("enabled", False)))
                    if selected_route is not None else None
                ),
            )
            self._snapshot = activated
            self._remember(activated)
            try:
                self._switch_barrier.commit(transition)
            except Exception:
                failure = SwitchFailure(
                    stage=SwitchFailureStage.COMMIT,
                    durable_activation=True,
                )
                return SwitchOutcome(
                    kind=SwitchOutcomeKind.COMMIT_FAILED,
                    snapshot=_copy_snapshot(activated),
                    expected_revision=expected,
                    actual_revision=actual_revision,
                    transition=transition,
                    failure=failure,
                    abort_succeeded=self._abort(transition, failure),
                )
            return SwitchOutcome(
                kind=SwitchOutcomeKind.ACTIVATED,
                snapshot=_copy_snapshot(activated),
                expected_revision=expected,
                actual_revision=actual_revision,
                transition=transition,
            )

    def set_user_max_concurrency(
        self,
        user_max_concurrency: int,
        *,
        expected_revision: int,
        routes: Sequence[Mapping[str, object]] | None = None,
    ) -> ConcurrencyOutcome:
        requested_max = _bounded_int(
            user_max_concurrency,
            field_name="user_max_concurrency",
            minimum=1,
            maximum=BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT,
        )
        expected = _revision_value(expected_revision, field_name="expected_revision")
        with self._lock:
            current, disappeared = self._current_for_mutation(self._catalog(routes))
            if current.status != PersonalityModelReadStatus.READY or disappeared:
                return ConcurrencyOutcome(
                    kind=ConcurrencyOutcomeKind.STATE_UNAVAILABLE,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=current.revision,
                )
            state = current.state
            assert state is not None
            if expected != state.revision:
                return ConcurrencyOutcome(
                    kind=ConcurrencyOutcomeKind.REVISION_CONFLICT,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=state.revision,
                )
            if requested_max == state.user_max_concurrency:
                return ConcurrencyOutcome(
                    kind=ConcurrencyOutcomeKind.UNCHANGED,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=state.revision,
                )
            if state.revision == MAX_COUNTER:
                return ConcurrencyOutcome(
                    kind=ConcurrencyOutcomeKind.COUNTER_EXHAUSTED,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=state.revision,
                )

            probe_record = state.capacity_probe
            if state.user_max_concurrency == 1 and requested_max > 1:
                probe_record = self._probe(state.binding)
            updated_state = PersonalityModelState(
                revision=state.revision + 1,
                generation=state.generation,
                binding=state.binding,
                user_max_concurrency=requested_max,
                capacity_probe=probe_record,
                effective_capacity=_effective_capacity(requested_max, probe_record),
            )
            try:
                self._write_atomically(updated_state)
            except OSError:
                return ConcurrencyOutcome(
                    kind=ConcurrencyOutcomeKind.SAVE_FAILED,
                    snapshot=_copy_snapshot(current),
                    expected_revision=expected,
                    actual_revision=state.revision,
                )
            updated = _ready_snapshot(updated_state, route_selectable=current.route_selectable)
            self._snapshot = updated
            self._remember(updated)
            return ConcurrencyOutcome(
                kind=ConcurrencyOutcomeKind.UPDATED,
                snapshot=_copy_snapshot(updated),
                expected_revision=expected,
                actual_revision=state.revision,
            )

    def _run_barrier_step(
        self,
        stage: SwitchFailureStage,
        transition: PersonalityModelTransition,
        current: PersonalityModelSnapshot,
        expected_revision: int,
        actual_revision: int,
        operation: Callable[[PersonalityModelTransition], None],
    ) -> SwitchOutcome | None:
        try:
            operation(transition)
        except Exception:
            failure = SwitchFailure(stage=stage, durable_activation=False)
            kind = {
                SwitchFailureStage.PREPARE: SwitchOutcomeKind.PREPARE_FAILED,
                SwitchFailureStage.DRAIN: SwitchOutcomeKind.DRAIN_FAILED,
            }[stage]
            return SwitchOutcome(
                kind=kind,
                snapshot=_copy_snapshot(current),
                expected_revision=expected_revision,
                actual_revision=actual_revision,
                transition=transition,
                failure=failure,
                abort_succeeded=self._abort(transition, failure),
            )
        return None

    def _abort(
        self,
        transition: PersonalityModelTransition,
        failure: SwitchFailure,
    ) -> bool:
        try:
            self._switch_barrier.abort(transition, failure)
        except Exception:
            return False
        return True

    def _probe(self, binding: PersonalityModelBinding) -> CapacityProbeRecord:
        fingerprint = personality_model_configuration_fingerprint(binding)
        attempted_at = self._now()
        try:
            capacity = self._capacity_probe.probe(binding)
        except Exception:
            return CapacityProbeRecord(
                status=CapacityProbeStatus.FAILED,
                probed_at=attempted_at,
                configuration_fingerprint=fingerprint,
                failure_reason=CapacityProbeFailure.PROBE_ERROR,
            )
        if (
            isinstance(capacity, bool)
            or not isinstance(capacity, int)
            or not 1 <= capacity <= MAX_PROBED_CAPACITY
        ):
            return CapacityProbeRecord(
                status=CapacityProbeStatus.FAILED,
                probed_at=attempted_at,
                configuration_fingerprint=fingerprint,
                failure_reason=CapacityProbeFailure.INVALID_RESULT,
            )
        return CapacityProbeRecord(
            status=CapacityProbeStatus.SUCCEEDED,
            probed_capacity=capacity,
            probed_at=attempted_at,
            configuration_fingerprint=fingerprint,
        )

    def _now(self) -> datetime:
        try:
            value = self._clock()
            if value.tzinfo is None or value.utcoffset() is None:
                raise ValueError("clock returned a naive datetime")
            return value.astimezone(timezone.utc)
        except Exception:
            return datetime.now(timezone.utc)

    def _current_for_mutation(
        self,
        routes: Sequence[Mapping[str, object]] | None,
    ) -> tuple[PersonalityModelSnapshot, bool]:
        previously_ready = self._highest_observed_revision > 0
        current = self._guard_monotonic(self._read_from_disk())
        disappeared = (
            previously_ready and current.status == PersonalityModelReadStatus.MISSING
        )
        if disappeared:
            current = PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.MISSING,
                state=None,
                failure_reason=PersonalityModelReadFailure.FILE_DISAPPEARED,
            )
        self._remember(current)
        self._snapshot = self._project_route(current, routes)
        return self._snapshot, disappeared

    def _catalog(
        self,
        routes: Sequence[Mapping[str, object]] | None,
    ) -> Sequence[Mapping[str, object]] | None:
        return routes if routes is not None else (
            self._route_provider() if self._route_provider is not None else None
        )

    @staticmethod
    def _find_binding_route(
        binding: PersonalityModelBinding,
        routes: Sequence[Mapping[str, object]] | None,
    ) -> Mapping[str, object] | None:
        if routes is None:
            return None
        return next(
            (
                route
                for route in routes
                if route.get("channel_id") == binding.channel_id
                and route.get("model_id") == binding.model_id
                and "chat" in (route.get("operations") or ())
            ),
            None,
        )

    def _project_route(
        self,
        snapshot: PersonalityModelSnapshot,
        routes: Sequence[Mapping[str, object]] | None,
    ) -> PersonalityModelSnapshot:
        if snapshot.state is None or routes is None:
            return snapshot
        route = self._find_binding_route(snapshot.state.binding, routes)
        if route is None:
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.UNAVAILABLE,
                state=snapshot.state,
                failure_reason=PersonalityModelReadFailure.ROUTE_UNAVAILABLE,
                route_selectable=False,
            )
        return _ready_snapshot(
            snapshot.state,
            route_selectable=bool(route.get("selectable", route.get("enabled", False))),
        )

    def _remember(self, snapshot: PersonalityModelSnapshot) -> None:
        if snapshot.state is None:
            return
        self._highest_observed_revision = max(
            self._highest_observed_revision,
            snapshot.state.revision,
        )
        self._highest_observed_generation = max(
            self._highest_observed_generation,
            snapshot.state.generation,
        )
        if (
            self._last_ready_state is None
            or snapshot.state.revision >= self._last_ready_state.revision
        ):
            self._last_ready_state = snapshot.state.model_copy(deep=True)

    def _guard_monotonic(
        self,
        snapshot: PersonalityModelSnapshot,
    ) -> PersonalityModelSnapshot:
        if (
            snapshot.status == PersonalityModelReadStatus.MISSING
            and self._highest_observed_revision > 0
        ):
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.MISSING,
                state=None,
                failure_reason=PersonalityModelReadFailure.FILE_DISAPPEARED,
            )
        state = snapshot.state
        previous = self._last_ready_state
        if state is None or previous is None:
            return snapshot
        reason: PersonalityModelReadFailure | None = None
        if state.revision < previous.revision:
            reason = PersonalityModelReadFailure.REVISION_ROLLBACK
        elif state.generation < previous.generation:
            reason = PersonalityModelReadFailure.GENERATION_ROLLBACK
        elif state.revision == previous.revision and state != previous:
            reason = PersonalityModelReadFailure.REVISION_REUSED
        elif (
            state.binding != previous.binding
            and state.generation == previous.generation
        ):
            reason = PersonalityModelReadFailure.GENERATION_NOT_ADVANCED
        elif (
            state.generation - previous.generation
            > state.revision - previous.revision
        ):
            reason = PersonalityModelReadFailure.GENERATION_JUMP
        if reason is None:
            return snapshot
        return PersonalityModelSnapshot(
            status=PersonalityModelReadStatus.CORRUPT,
            state=None,
            failure_reason=reason,
        )

    def _read_from_disk(self) -> PersonalityModelSnapshot:
        try:
            encoded = self.path.read_bytes()
        except FileNotFoundError:
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.MISSING,
                state=None,
                failure_reason=PersonalityModelReadFailure.FILE_MISSING,
            )
        except OSError:
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.UNREADABLE,
                state=None,
                failure_reason=PersonalityModelReadFailure.READ_ERROR,
            )
        if len(encoded) > MAX_STATE_BYTES:
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.CORRUPT,
                state=None,
                failure_reason=PersonalityModelReadFailure.FILE_TOO_LARGE,
            )
        try:
            text = encoded.decode("utf-8")
        except UnicodeDecodeError:
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.CORRUPT,
                state=None,
                failure_reason=PersonalityModelReadFailure.INVALID_ENCODING,
            )
        try:
            payload = json.loads(
                text,
                object_pairs_hook=_object_without_duplicate_keys,
                parse_constant=_reject_non_finite_json,
            )
        except (json.JSONDecodeError, ValueError):
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.CORRUPT,
                state=None,
                failure_reason=PersonalityModelReadFailure.INVALID_JSON,
            )
        try:
            state = PersonalityModelState.model_validate(payload)
        except (TypeError, ValueError):
            return PersonalityModelSnapshot(
                status=PersonalityModelReadStatus.CORRUPT,
                state=None,
                failure_reason=PersonalityModelReadFailure.INVALID_SCHEMA,
            )
        return _ready_snapshot(state)

    def _write_atomically(self, state: PersonalityModelState) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        temporary_path: Path | None = None
        try:
            with tempfile.NamedTemporaryFile(
                "w",
                encoding="utf-8",
                dir=self.path.parent,
                prefix=f".{self.path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temporary_path = Path(handle.name)
                json.dump(
                    state.model_dump(mode="json"),
                    handle,
                    ensure_ascii=False,
                    indent=2,
                    sort_keys=True,
                )
                handle.write("\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary_path, self.path)
        finally:
            if temporary_path is not None:
                try:
                    temporary_path.unlink(missing_ok=True)
                except OSError:
                    pass


def _not_required_probe(binding: PersonalityModelBinding) -> CapacityProbeRecord:
    return CapacityProbeRecord(
        status=CapacityProbeStatus.NOT_REQUIRED,
        configuration_fingerprint=personality_model_configuration_fingerprint(binding),
    )


def _effective_capacity(
    user_max_concurrency: int,
    probe: CapacityProbeRecord,
) -> int:
    if BEICHEN_LOGICAL_RUN_CONCURRENCY_LIMIT == 1:
        return 1
    if user_max_concurrency == 1:
        return 1
    if (
        probe.status != CapacityProbeStatus.SUCCEEDED
        or probe.probed_capacity is None
    ):
        return 1
    return min(user_max_concurrency, probe.probed_capacity)


def _validated_binding(
    binding: PersonalityModelBinding | Mapping[str, object],
) -> PersonalityModelBinding:
    if isinstance(binding, PersonalityModelBinding):
        return PersonalityModelBinding(
            channel_id=binding.channel_id,
            model_id=binding.model_id,
        )
    return PersonalityModelBinding.model_validate(binding)


def _revision_value(value: int, *, field_name: str) -> int:
    return _bounded_int(
        value,
        field_name=field_name,
        minimum=0,
        maximum=2**63 - 1,
    )


def _bounded_int(
    value: int,
    *,
    field_name: str,
    minimum: int,
    maximum: int,
) -> int:
    if (
        isinstance(value, bool)
        or not isinstance(value, int)
        or not minimum <= value <= maximum
    ):
        raise ValueError(f"{field_name} must be an integer from {minimum} to {maximum}")
    return value


def _ready_snapshot(
    state: PersonalityModelState,
    *,
    route_selectable: bool | None = None,
) -> PersonalityModelSnapshot:
    return PersonalityModelSnapshot(
        status=PersonalityModelReadStatus.READY,
        state=state.model_copy(deep=True),
        route_selectable=route_selectable,
    )


def _copy_snapshot(snapshot: PersonalityModelSnapshot) -> PersonalityModelSnapshot:
    return PersonalityModelSnapshot(
        status=snapshot.status,
        state=(snapshot.state.model_copy(deep=True) if snapshot.state is not None else None),
        failure_reason=snapshot.failure_reason,
        route_selectable=snapshot.route_selectable,
    )


def _object_without_duplicate_keys(
    pairs: list[tuple[str, object]],
) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON object key")
        result[key] = value
    return result


def _reject_non_finite_json(value: str) -> None:
    raise ValueError(f"non-finite JSON value {value!r} is forbidden")


_PATH_LOCKS_GUARD = threading.Lock()
_PATH_LOCKS: dict[str, threading.RLock] = {}


def _lock_for_path(path: Path) -> threading.RLock:
    key = os.path.normcase(str(path))
    with _PATH_LOCKS_GUARD:
        lock = _PATH_LOCKS.get(key)
        if lock is None:
            lock = threading.RLock()
            _PATH_LOCKS[key] = lock
        return lock


__all__ = [
    "CapacityProbe",
    "CapacityProbeFailure",
    "CapacityProbeRecord",
    "CapacityProbeStatus",
    "ConcurrencyOutcome",
    "ConcurrencyOutcomeKind",
    "MAX_COUNTER",
    "MAX_USER_CONCURRENCY",
    "PERSONALITY_MODEL_SCHEMA_VERSION",
    "PersonalityModelBinding",
    "PersonalityModelControlService",
    "PersonalityModelReadFailure",
    "PersonalityModelReadStatus",
    "PersonalityModelSnapshot",
    "PersonalityModelState",
    "PersonalityModelTransition",
    "SwitchBarrier",
    "SwitchFailure",
    "SwitchFailureStage",
    "SwitchOutcome",
    "SwitchOutcomeKind",
    "default_personality_model_state_path",
    "personality_model_configuration_fingerprint",
]
