from __future__ import annotations

import hashlib
import hmac
import json
import os
import secrets
import threading
from collections.abc import Callable, Iterable, Mapping
from contextlib import AbstractContextManager, ExitStack, contextmanager, nullcontext
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType
from typing import Literal, Protocol, TypeAlias

from pydantic import Field, JsonValue, ValidationError, field_validator, model_validator

from .children import (
    ChildCurrentTimeAuthorityPort,
    ChildSpawnAuthorization,
    ChildSpawnRequest,
)
from .contracts import (
    AgentLogicalState,
    AgentSession,
    AgentSessionState,
    ArtifactRef,
    ChildAssignment,
    ChildResultRecord,
    ChildResourceState,
    ChildWorkDisposition,
    ConsultationReply,
    ConsultationRequest,
    MainAgent,
    RequiredTrue,
    RequiredZero,
    TaskExecution,
    TaskLifecycleState,
    TaskPhase,
    TerminalDisposition,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
    _ContractPayloadContext,
    _validate_owned_json_payload,
)
from .accepted_domain_payload import remember_domain_payload, transfer_domain_payload
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN, NameLeaseState
from .store import (
    AGENT_SESSION_SNAPSHOT_EVENT,
    MAIN_AGENT_SNAPSHOT_EVENT,
    TASK_SNAPSHOT_EVENT,
    LedgerEvent,
    LedgerSealedError,
    LedgerTransaction,
    TaskExecutionStore,
    TaskProjection,
    fold_task_projections,
)
from .store.store import (
    _PinnedDirectoryAuthority,
    _PinnedRegularFileAuthority,
    _WriterFileLock,
    _write_pinned_regular_file,
)
from .store.events import LIFECYCLE_STATE_DELTA_EVENT, LIFECYCLE_COMMAND_COMMITTED_EVENT
from .store.projections import (
    ProjectionError, LifecycleCommandFact, lifecycle_command_changes,
    lifecycle_command_fact, remember_lifecycle_command, projection_event_value,
)


LIFECYCLE_SCHEMA_VERSION: Literal["2.0"] = "2.0"
CANCEL_INTENT_EVENT = "lifecycle.cancel_intent"
CONSULTATION_OPENED_EVENT = "lifecycle.consultation_opened"
CONSULTATION_OBLIGATION_EVIDENCE_EVENT = (
    "lifecycle.consultation_obligation_evidence"
)
CONSULTATION_REPLIED_EVENT = "lifecycle.consultation_replied"
CONSULTATION_EXPIRED_EVENT = "lifecycle.consultation_expired"
BARRIER_EVIDENCE_EVENT = "lifecycle.barrier_evidence"
CONTROLLER_TERMINAL_CLOSURE_EVENT = "lifecycle.controller_terminal_closure"
FINALIZATION_GUARD_EVENT = "lifecycle.finalization_guard"
COMMAND_RECEIPT_EVENT = "lifecycle.command_receipt"
EFFECT_START_AUTHORIZED_EVENT = "lifecycle.effect_start_authorized"
EFFECT_START_RECEIPT_EVENT = "lifecycle.effect_start_receipt"

BARRIER_DOMAINS = ("child", "tool")
CHILD_CONTROLLER_AUTHORITY_REF = "workbench.v2.children"
SLOT_OCCUPYING_STATES = frozenset(
    {
        TaskLifecycleState.ACTIVE,
        TaskLifecycleState.CANCELLING,
        TaskLifecycleState.FINALIZING,
    }
)


class LifecycleError(RuntimeError):
    code = "llm.workbench.v2.lifecycle_error"


def _write_fence_rejection_facts(
    view: LifecycleView,
    *,
    expected_ledger_sequence: int,
    generation: int,
    lease_id: str,
    lease_owner_ref: str,
    observed_wall_clock_unix_ms: int,
    lease_deadline_unix_ms: int | None = None,
) -> dict[str, bool | int | None]:
    session = view.current_session
    deadline = None if session is None else session.lease_deadline_unix_ms
    return {
        "head_mismatch": view.head_sequence != expected_ledger_sequence,
        "generation_mismatch": (
            view.generation != generation
            or session is None
            or session.generation != generation
            or session.lease_generation != generation
        ),
        "identity_mismatch": (
            session is None or session.lease_id != lease_id
            or session.lease_owner_ref != lease_owner_ref
        ),
        "deadline_expired": deadline is None or observed_wall_clock_unix_ms >= deadline,
        "deadline_mismatch": lease_deadline_unix_ms is not None and deadline != lease_deadline_unix_ms,
        "session_state_invalid": session is None or session.state not in {
            AgentSessionState.LEASED, AgentSessionState.RUNNING, AgentSessionState.RELEASING,
        },
        "expected_sequence": expected_ledger_sequence,
        "current_sequence": view.head_sequence,
        "expected_generation": generation,
        "current_generation": view.generation,
        "observed_at_unix_ms": observed_wall_clock_unix_ms,
        "deadline_unix_ms": deadline,
        "expected_deadline_unix_ms": lease_deadline_unix_ms,
    }


class LifecycleConflictError(LifecycleError):
    code = "llm.workbench.v2.lifecycle_conflict"


class LifecycleCommandConflictError(LifecycleConflictError):
    code = "llm.workbench.v2.lifecycle_command_conflict"


class LifecycleAuthorizationError(LifecycleError):
    code = "llm.workbench.v2.lifecycle_authorization_failed"


class FinalizationBlockedError(LifecycleError):
    code = "llm.workbench.v2.finalization_blocked"


class EffectStartConflictError(LifecycleConflictError):
    code = "llm.workbench.v2.effect_start_conflict"


_LOCKS_GUARD = threading.Lock()
_LOCKS: dict[str, threading.RLock] = {}
_LOCK_STATE = threading.local()
_EFFECT_START_CALLBACK_STATE = threading.local()


def _assert_not_effect_start_callback_reentry() -> None:
    if getattr(_EFFECT_START_CALLBACK_STATE, "active", False):
        raise LifecycleAuthorizationError(
            "effect-start verifier or sink cannot re-enter B04"
        )


@contextmanager
def _effect_start_callback_scope(*, owner=None, verification_context=None):
    _assert_not_effect_start_callback_reentry()
    previous_active = getattr(_EFFECT_START_CALLBACK_STATE, "active", False)
    previous_owner = getattr(_EFFECT_START_CALLBACK_STATE, "owner", None)
    previous_context = getattr(
        _EFFECT_START_CALLBACK_STATE, "verification_context", None,
    )
    _EFFECT_START_CALLBACK_STATE.active = True
    _EFFECT_START_CALLBACK_STATE.owner = owner
    _EFFECT_START_CALLBACK_STATE.verification_context = verification_context
    try:
        yield
    finally:
        _EFFECT_START_CALLBACK_STATE.active = previous_active
        _EFFECT_START_CALLBACK_STATE.owner = previous_owner
        _EFFECT_START_CALLBACK_STATE.verification_context = previous_context


def _effect_start_callback_allows_warm_reader(
    reader: object,
    verification_context: object,
) -> bool:
    return bool(
        getattr(_EFFECT_START_CALLBACK_STATE, "active", False)
        and getattr(_EFFECT_START_CALLBACK_STATE, "owner", None) is reader
        and getattr(
            _EFFECT_START_CALLBACK_STATE, "verification_context", None,
        ) is verification_context
    )


def _canonical_root(path: str | Path) -> Path:
    candidate = Path(path).expanduser().absolute()
    with _PinnedDirectoryAuthority((candidate,), create=False) as authority:
        resolved = candidate.resolve(strict=True)
        authority.verify()
        return resolved


def _thread_lock(path: Path) -> threading.RLock:
    key = os.path.normcase(str(path.expanduser().absolute()))
    with _LOCKS_GUARD:
        return _LOCKS.setdefault(key, threading.RLock())


def _active_file_locks() -> dict[str, tuple[_WriterFileLock, int]]:
    active = getattr(_LOCK_STATE, "active", None)
    if active is None:
        active = {}
        _LOCK_STATE.active = active
    return active


class _CrossProcessFileLock(AbstractContextManager["_CrossProcessFileLock"]):
    """Small cross-process writer fence shared by all B04 durable projections."""

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path)
        self._thread_lock = _thread_lock(self.path)
        self._file = None
        self._writer_lock: _WriterFileLock | None = None
        self._owns_writer_lock = False
        self._key = os.path.normcase(str(self.path.expanduser().absolute()))

    def __enter__(self) -> "_CrossProcessFileLock":
        self._thread_lock.acquire()
        try:
            active = _active_file_locks()
            existing = active.get(self._key)
            if existing is not None:
                self._writer_lock = existing[0]
                self._file = self._writer_lock._handle
                active[self._key] = (existing[0], existing[1] + 1)
                return self
            self._writer_lock = _WriterFileLock(self.path)
            self._writer_lock.__enter__()
            self._file = self._writer_lock._handle
            self._owns_writer_lock = True
            active[self._key] = (self._writer_lock, 1)
            return self
        except Exception:
            if self._writer_lock is not None:
                self._writer_lock.__exit__(None, None, None)
                self._writer_lock = None
            self._file = None
            self._thread_lock.release()
            raise

    def __exit__(self, exc_type, exc_value, traceback) -> None:
        try:
            if self._writer_lock is not None:
                active = _active_file_locks()
                current = active.get(self._key)
                if current is None or current[0] is not self._writer_lock:
                    raise LifecycleError("cross-process lock identity changed")
                if current[1] > 1:
                    active[self._key] = (current[0], current[1] - 1)
                else:
                    active.pop(self._key, None)
                    if self._owns_writer_lock:
                        self._writer_lock.__exit__(exc_type, exc_value, traceback)
                self._writer_lock = None
                self._file = None
                self._owns_writer_lock = False
        finally:
            self._thread_lock.release()


def _atomic_write_json(path: str | Path, value) -> None:
    destination = Path(path)
    payload = canonical_json_bytes(value)
    if _write_pinned_regular_file(destination, payload) != payload:
        raise LifecycleError("durable B04 state read-after-write disagrees")


def _read_json_object(path: str | Path) -> dict[str, JsonValue] | None:
    source = Path(path)
    try:
        with _PinnedRegularFileAuthority(
            source,
            max_bytes=8 * 1024 * 1024,
            create_parent=True,
        ) as file_authority:
            value = json.loads(
                file_authority.read_bytes().decode("utf-8")
            )
            if not isinstance(value, dict):
                raise LifecycleError(
                    f"durable B04 state is not an object: {source.name}"
                )
            file_authority.verify()
            return value
    except FileNotFoundError:
        return None
    except LifecycleError:
        raise
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise LifecycleError(f"durable B04 state is unreadable: {source.name}") from exc


def _read_json_model(path: str | Path, model_type):
    """Accept a durable model directly from its bytes at the cold boundary."""
    source = Path(path)
    try:
        with _PinnedRegularFileAuthority(
            source, max_bytes=8 * 1024 * 1024, create_parent=True,
        ) as file_authority:
            value = model_type.model_validate_json(file_authority.read_bytes())
            file_authority.verify()
            return value
    except FileNotFoundError:
        return None
    except (OSError, UnicodeError) as exc:
        raise LifecycleError(f"durable B04 state is unreadable: {source.name}") from exc
    except ValidationError as exc:
        if any(error["type"] in {"json_invalid", "model_type"}
               for error in exc.errors(include_input=False)):
            raise LifecycleError(f"durable B04 state is unreadable: {source.name}") from exc
        raise


def _event_id(command_id: str, event_type: str, suffix: str = "") -> str:
    digest = hashlib.sha256(
        f"{command_id}\0{event_type}\0{suffix}".encode("utf-8")
    ).hexdigest()
    return f"b04-{digest[:48]}"


def _command_key(command_id: str) -> str:
    digest = hashlib.sha256(command_id.encode("utf-8")).hexdigest()
    return f"b04-command-{digest}"


def _effect_authorization_command_id(command_id: str) -> str:
    digest = hashlib.sha256(command_id.encode("utf-8")).hexdigest()
    return f"effect-authorization-{digest[:48]}"


def _is_protected_event_type(event_type: str) -> bool:
    return event_type in {
        CANCEL_INTENT_EVENT,
        CONSULTATION_OPENED_EVENT,
        CONSULTATION_OBLIGATION_EVIDENCE_EVENT,
        CONSULTATION_REPLIED_EVENT,
        CONSULTATION_EXPIRED_EVENT,
        BARRIER_EVIDENCE_EVENT,
        CONTROLLER_TERMINAL_CLOSURE_EVENT,
        FINALIZATION_GUARD_EVENT,
        COMMAND_RECEIPT_EVENT,
        LIFECYCLE_COMMAND_COMMITTED_EVENT,
        TASK_SNAPSHOT_EVENT,
        MAIN_AGENT_SNAPSHOT_EVENT,
        LIFECYCLE_STATE_DELTA_EVENT,
        AGENT_SESSION_SNAPSHOT_EVENT,
    } or event_type.startswith(("lifecycle.", "lease."))


class BarrierDomainEvidence(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    domain: Literal["child", "tool"]
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    generation: int = Field(ge=1)
    source_authority: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    source_sequence: int = Field(ge=0)
    source_head_sha256: str = Field(default="0" * 64, pattern=SHA256_PATTERN)
    closed: bool
    open_obligation_refs: tuple[str, ...] = Field(default=(), max_length=4096)
    evidence_sha256: str = Field(pattern=SHA256_PATTERN)
    observed_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_evidence(self) -> "BarrierDomainEvidence":
        if self.closed == bool(self.open_obligation_refs):
            raise ValueError("closed barrier evidence and open obligations disagree")
        return self


class FinalizationGuardEvidence(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    generation: int = Field(ge=1)
    barrier_evidence_sha256: str = Field(pattern=SHA256_PATTERN)
    allow_unclosed_children: bool = False
    committed_sequence: int = Field(ge=1)
    committed_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    occurred_at_unix_ms: int = Field(ge=0)


class ControllerTerminalClosure(WorkbenchV2Contract):
    """Controller-owned non-success closure after every effect is reconciled."""

    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    generation: int = Field(ge=1)
    disposition: TerminalDisposition
    reason_code: str = Field(
        min_length=1,
        max_length=192,
        pattern=r"^[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*$",
    )
    reason: str = Field(min_length=1, max_length=16_384)
    plan_revision_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    plan_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    open_step_ids: tuple[str, ...] = Field(default=(), max_length=1)
    cause_refs: tuple[str, ...] = Field(default=(), max_length=512)
    occurred_at_unix_ms: int = Field(ge=0)
    closure_sha256: str = Field(pattern=SHA256_PATTERN)

    @field_validator("reason")
    @classmethod
    def validate_reason(cls, value: str) -> str:
        if value != value.strip() or not value:
            raise ValueError("controller terminal reason must be non-blank and trimmed")
        return value

    @model_validator(mode="after")
    def validate_closure(self) -> "ControllerTerminalClosure":
        if self.disposition is TerminalDisposition.COMPLETED:
            raise ValueError("controller closure cannot claim successful completion")
        if (self.plan_revision_id is None) != (self.plan_sha256 is None):
            raise ValueError("controller closure plan identity must be complete")
        if len(set(self.open_step_ids)) != len(self.open_step_ids):
            raise ValueError("controller closure Step IDs must be unique")
        if len(set(self.cause_refs)) != len(self.cause_refs):
            raise ValueError("controller closure cause refs must be unique")
        unsigned = self.model_dump(mode="json", exclude={"closure_sha256"})
        if canonical_sha256(unsigned) != self.closure_sha256:
            raise ValueError("controller terminal closure digest does not match")
        return self


class ConsultationObligationEvidence(WorkbenchV2Contract):
    """Typed durable proof that no work is abandoned when a slot is released."""

    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    request_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    generation: int = Field(ge=1)
    source_authority: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    source_sequence: int = Field(ge=1)
    child_barrier_closed: RequiredTrue
    in_flight_tool_attempts: RequiredZero
    observed_at_unix_ms: int = Field(ge=0)
    evidence_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self) -> "ConsultationObligationEvidence":
        payload = self.model_dump(mode="json", exclude={"evidence_sha256"})
        if canonical_sha256(payload) != self.evidence_sha256:
            raise ValueError("consultation obligation evidence digest does not match")
        return self

    @classmethod
    def create(
        cls,
        *,
        request_id: str,
        task_execution_id: str,
        generation: int,
        source_authority: str,
        source_sequence: int,
        observed_at_unix_ms: int,
    ) -> "ConsultationObligationEvidence":
        payload = {
            "schema_version": LIFECYCLE_SCHEMA_VERSION,
            "request_id": request_id,
            "task_execution_id": task_execution_id,
            "generation": generation,
            "source_authority": source_authority,
            "source_sequence": source_sequence,
            "child_barrier_closed": True,
            "in_flight_tool_attempts": 0,
            "observed_at_unix_ms": observed_at_unix_ms,
        }
        return cls(**payload, evidence_sha256=canonical_sha256(payload))


class ConsultationTimeoutResolution(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    request_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    generation: int = Field(ge=1)
    deadline_unix_ms: int = Field(ge=0)
    resolved_at_unix_ms: int = Field(ge=0)
    on_timeout: Literal["block_with_evidence", "fail_with_evidence"]
    resolution_summary: str = Field(min_length=1, max_length=8_192)

    @model_validator(mode="after")
    def validate_deadline(self) -> "ConsultationTimeoutResolution":
        if self.resolved_at_unix_ms < self.deadline_unix_ms:
            raise ValueError("consultation timeout resolution predates its deadline")
        return self


EffectStartKind: TypeAlias = Literal["provider", "tool", "consultation_delivery"]


class EffectLeaseFence(WorkbenchV2Contract):
    """Exact lease expectation carried by provider/tool effect requests."""

    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    session_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    lease_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    lease_owner_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    generation: int = Field(ge=1)
    ledger_sequence: int = Field(ge=1)
    lease_deadline_unix_ms: int = Field(ge=0)


class _EffectStartRequestBase(WorkbenchV2Contract):
    authority_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    command_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    idempotency_key: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    expected_head_sequence: int = Field(ge=1)
    expected_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    expected_generation: int = Field(ge=1)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)


class _LeasedEffectStartRequest(_EffectStartRequestBase):
    subject_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    intent_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    intent_sha256: str = Field(pattern=SHA256_PATTERN)
    start_deadline_unix_ms: int = Field(ge=0)
    lease_fence: EffectLeaseFence
    lease_owner_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )

    @model_validator(mode="after")
    def validate_lease_expectation(self) -> "_LeasedEffectStartRequest":
        if (
            self.lease_fence.task_execution_id != self.task_execution_id
            or self.lease_fence.generation != self.expected_generation
            or self.lease_fence.ledger_sequence != self.expected_head_sequence
            or self.lease_fence.lease_owner_ref != self.lease_owner_ref
        ):
            raise ValueError("effect-start request and lease fence disagree")
        if self.start_deadline_unix_ms > self.lease_fence.lease_deadline_unix_ms:
            raise ValueError("effect-start deadline exceeds the lease deadline")
        return self


class ProviderEffectStartRequest(_LeasedEffectStartRequest):
    kind: Literal["provider"] = "provider"


class ToolEffectStartRequest(_LeasedEffectStartRequest):
    kind: Literal["tool"] = "tool"


class ConsultationDeliveryEffectStartRequest(_EffectStartRequestBase):
    kind: Literal["consultation_delivery"] = "consultation_delivery"
    request_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    outbox_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    outbox_sha256: str = Field(pattern=SHA256_PATTERN)
    reply_deadline_unix_ms: int = Field(ge=0)


EffectStartRequest: TypeAlias = (
    ProviderEffectStartRequest
    | ToolEffectStartRequest
    | ConsultationDeliveryEffectStartRequest
)


class EffectStartAuthorizationFact(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    command_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    authority_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    kind: EffectStartKind
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    idempotency_key: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    request: EffectStartRequest
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_sequence: int = Field(ge=2)
    authorized_generation: int = Field(ge=1)
    trusted_now_unix_ms: int = Field(ge=0)
    authorization_deadline_unix_ms: int = Field(ge=0)
    status: Literal["authorized"] = "authorized"

    @model_validator(mode="after")
    def validate_request_binding(self) -> "EffectStartAuthorizationFact":
        if (
            self.request.command_id != self.command_id
            or self.request.authority_ref != self.authority_ref
            or self.request.kind != self.kind
            or self.request.task_execution_id != self.task_execution_id
            or self.request.idempotency_key != self.idempotency_key
            or self.request.expected_generation != self.authorized_generation
            or canonical_sha256(self.request) != self.request_sha256
        ):
            raise ValueError("effect-start authorization conflicts with its request")
        expected_deadline = (
            self.request.start_deadline_unix_ms
            if isinstance(
                self.request,
                (ProviderEffectStartRequest, ToolEffectStartRequest),
            )
            else self.request.reply_deadline_unix_ms
        )
        if self.authorization_deadline_unix_ms != expected_deadline:
            raise ValueError("effect-start authorization deadline conflicts")
        return self


class EffectStartAuthorization(EffectStartAuthorizationFact):
    authorization_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)


class EffectStartClaimRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    authorization_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_sequence: int = Field(ge=2)
    authorized_generation: int = Field(ge=1)
    trusted_now_unix_ms: int = Field(ge=0)
    authorization_deadline_unix_ms: int = Field(ge=0)
    request: EffectStartRequest
    request_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_authorization_echo(self) -> "EffectStartClaimRequest":
        if (
            self.request.expected_generation != self.authorized_generation
            or canonical_sha256(self.request) != self.request_sha256
        ):
            raise ValueError("effect-start claim request conflicts with authorization")
        expected_deadline = (
            self.request.start_deadline_unix_ms
            if isinstance(
                self.request,
                (ProviderEffectStartRequest, ToolEffectStartRequest),
            )
            else self.request.reply_deadline_unix_ms
        )
        if expected_deadline != self.authorization_deadline_unix_ms:
            raise ValueError("effect-start claim request deadline conflicts")
        return self


class EffectStartSinkClaim(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    authority_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    kind: EffectStartKind
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    idempotency_key: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    authorization_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_sequence: int = Field(ge=2)
    authorized_generation: int = Field(ge=1)
    trusted_now_unix_ms: int = Field(ge=0)
    authorization_deadline_unix_ms: int = Field(ge=0)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    sink_claim_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    sink_claim_receipt: JsonValue
    sink_claim_sha256: str = Field(pattern=SHA256_PATTERN)
    started_at_unix_ms: int = Field(ge=0)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)

    @model_validator(mode="after")
    def validate_claim_digest(self) -> "EffectStartSinkClaim":
        if canonical_sha256(self.sink_claim_receipt) != self.sink_claim_sha256:
            raise ValueError("effect-start sink claim digest does not match")
        return self


class EffectStartCommitFact(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    command_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    authority_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    kind: EffectStartKind
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    idempotency_key: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    authorization_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_sequence: int = Field(ge=2)
    authorized_generation: int = Field(ge=1)
    trusted_now_unix_ms: int = Field(ge=0)
    authorization_deadline_unix_ms: int = Field(ge=0)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    sink_claim: EffectStartSinkClaim
    committed_sequence: int = Field(ge=2)
    resulting_generation: int = Field(ge=1)
    committed_lifecycle_state: TaskLifecycleState
    status: Literal["started"] = "started"

    @model_validator(mode="after")
    def validate_sink_binding(self) -> "EffectStartCommitFact":
        claim = self.sink_claim
        if (
            claim.authority_ref != self.authority_ref
            or claim.kind != self.kind
            or claim.task_execution_id != self.task_execution_id
            or claim.idempotency_key != self.idempotency_key
            or claim.authorization_payload_sha256
            != self.authorization_payload_sha256
            or claim.authorized_head_transaction_sha256
            != self.authorized_head_transaction_sha256
            or claim.authorized_sequence != self.authorized_sequence
            or claim.authorized_generation != self.authorized_generation
            or claim.trusted_now_unix_ms != self.trusted_now_unix_ms
            or claim.authorization_deadline_unix_ms
            != self.authorization_deadline_unix_ms
            or claim.request_sha256 != self.request_sha256
        ):
            raise ValueError("effect-start sink claim conflicts with its commit fact")
        return self


class EffectStartReceipt(EffectStartCommitFact):
    committed_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=1024)


class LifecycleView(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    head_sequence: int = Field(ge=1)
    head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    task_execution: TaskExecution
    main_agent: MainAgent
    agent_sessions: tuple[AgentSession, ...] = Field(default=(), max_length=1024)
    child_assignments: tuple[ChildAssignment, ...] = Field(
        default=(), max_length=100_000
    )
    child_results: tuple[ChildResultRecord, ...] = Field(
        default=(), max_length=100_000
    )
    cancel_intent_recorded: bool
    cancel_reason: str | None = Field(default=None, max_length=16_384)
    cancel_requested_by: str | None = Field(default=None, max_length=192)
    open_consultation: ConsultationRequest | None = None
    open_consultation_obligation_evidence: ConsultationObligationEvidence | None = None
    latest_consultation_reply: ConsultationReply | None = None
    latest_consultation_timeout: ConsultationTimeoutResolution | None = None
    barrier_evidence: tuple[BarrierDomainEvidence, ...] = Field(
        default=(), max_length=3
    )
    controller_terminal_closure: ControllerTerminalClosure | None = None
    finalization_guard: FinalizationGuardEvidence | None = None
    effect_start_authorizations: tuple[EffectStartAuthorization, ...] = Field(
        default=(), max_length=100_000
    )
    effect_start_receipts: tuple[EffectStartReceipt, ...] = Field(
        default=(), max_length=100_000
    )

    @property
    def occupies_slot(self) -> bool:
        session = self.current_session
        return bool(
            self.task_execution.lifecycle_state in SLOT_OCCUPYING_STATES
            and session is not None
            and session.state
            in {
                AgentSessionState.LEASED,
                AgentSessionState.RUNNING,
                AgentSessionState.RELEASING,
            }
            and session.generation == self.generation
            and session.lease_generation == self.generation
            and session.session_id == self.main_agent.current_session_id
        )

    @property
    def current_session(self) -> AgentSession | None:
        session_id = self.main_agent.current_session_id
        if session_id is None:
            return None
        return next(
            (session for session in self.agent_sessions if session.session_id == session_id),
            None,
        )

    @property
    def open_effect_start_authorizations(self) -> tuple[EffectStartAuthorization, ...]:
        closed = {
            receipt.authorization_payload_sha256
            for receipt in self.effect_start_receipts
        }
        return tuple(
            authorization
            for authorization in self.effect_start_authorizations
            if authorization.authorization_payload_sha256 not in closed
        )


class LifecycleCommandReceipt(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LIFECYCLE_SCHEMA_VERSION
    command_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    operation: str = Field(
        min_length=1,
        max_length=96,
        pattern=r"^[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*$",
    )
    command_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    committed_sequence: int = Field(ge=2)
    resulting_generation: int = Field(ge=0)


@dataclass(frozen=True)
class _LifecycleCommandReceiptIndex:
    transaction_count: int
    last_transaction: LedgerTransaction
    receipts: Mapping[str, tuple[LedgerTransaction, LifecycleCommandReceipt]]


@dataclass(frozen=True)
class _LifecycleFoldState:
    transaction_count: int
    last_transaction: LedgerTransaction
    view: LifecycleView
    requests: Mapping[str, ConsultationRequest]
    obligations: Mapping[str, ConsultationObligationEvidence]
    authorizations: Mapping[str, EffectStartAuthorization]


class LifecycleCommandCommitOutcome(WorkbenchV2Contract):
    """Canonical single-writer outcome for one lifecycle command."""

    view: LifecycleView
    receipt: LifecycleCommandReceipt
    committed_event_types: tuple[str, ...] = Field(min_length=1, max_length=4_096)
    replayed: bool

    @model_validator(mode="after")
    def validate_receipt_head(self) -> "LifecycleCommandCommitOutcome":
        if (
            self.receipt.committed_sequence != self.view.head_sequence
            or self.receipt.resulting_generation != self.view.generation
            or not {COMMAND_RECEIPT_EVENT, LIFECYCLE_COMMAND_COMMITTED_EVENT}.intersection(self.committed_event_types)
        ):
            raise ValueError("lifecycle command outcome is not bound to its receipt head")
        return self


class DomainEventRecord(WorkbenchV2Contract):
    transaction_sequence: int = Field(ge=1)
    transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    event_index: int = Field(ge=0)
    event_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    event_type: str = Field(
        min_length=1,
        max_length=128,
        pattern=r"^[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*$",
    )
    payload: dict[str, JsonValue]
    payload_sha256: str = Field(pattern=SHA256_PATTERN)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    occurred_at_unix_ms: int = Field(ge=0)

    @field_validator("payload", mode="wrap")
    @classmethod
    def accept_owned_payload(cls, value, handler, info):
        return _validate_owned_json_payload(value, handler, info)


class DomainEventView(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    head_sequence: int = Field(ge=1)
    head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    events: tuple[DomainEventRecord, ...] = Field(default=(), max_length=100_000)


class EffectStartVerificationContext(WorkbenchV2Contract):
    """Immutable same-head lifecycle and domain evidence for a pure verifier."""

    lifecycle_view: LifecycleView
    domain_events: DomainEventView
    head_sequence: int = Field(ge=1)
    head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_same_head(self) -> "EffectStartVerificationContext":
        lifecycle = self.lifecycle_view
        domain = self.domain_events
        if (
            lifecycle.execution_id != domain.execution_id
            or lifecycle.head_sequence != self.head_sequence
            or domain.head_sequence != self.head_sequence
            or lifecycle.head_transaction_sha256 != self.head_transaction_sha256
            or domain.head_transaction_sha256 != self.head_transaction_sha256
            or lifecycle.generation != self.generation
            or domain.generation != self.generation
        ):
            raise ValueError("effect-start verification context heads disagree")
        return self


class DomainEventFoldResult(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    head_sequence: int = Field(ge=1)
    head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    event_count: int = Field(ge=0)
    folded_value: JsonValue
    folded_value_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fold_digest(self) -> "DomainEventFoldResult":
        if canonical_sha256(self.folded_value) != self.folded_value_sha256:
            raise ValueError("domain event fold digest does not match")
        return self


class DomainMutationFact(WorkbenchV2Contract):
    event_type: str = Field(
        min_length=1,
        max_length=128,
        pattern=r"^[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*$",
    )
    payload: dict[str, JsonValue]
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)

    @field_validator("event_type")
    @classmethod
    def reject_protected_event_types(cls, value: str) -> str:
        if _is_protected_event_type(value):
            raise ValueError("domain mutation cannot emit protected B04 events")
        return value


def _domain_fact_event(fact: DomainMutationFact, **metadata) -> LedgerEvent:
    event = LedgerEvent.create(
        event_type=fact.event_type, payload=fact.payload,
        artifact_refs=fact.artifact_refs, _payload_owner=fact, **metadata,
    )
    return transfer_domain_payload(fact, event)


def _domain_fact_record(fact: DomainMutationFact, **metadata) -> DomainEventRecord:
    target = DomainEventRecord.__new__(DomainEventRecord)
    fields = dict(
        event_type=fact.event_type, payload=fact.payload,
        payload_sha256=canonical_sha256(fact.payload), artifact_refs=fact.artifact_refs,
        **metadata,
    )
    record = DomainEventRecord.__pydantic_validator__.validate_python(
        fields, self_instance=target,
        context=_ContractPayloadContext(target=target, payload_owner=fact),
    )
    return transfer_domain_payload(fact, record)


class PerTaskMutationProposal(WorkbenchV2Contract):
    authority_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    operation: str = Field(
        min_length=1,
        max_length=96,
        pattern=r"^[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*$",
    )
    task_phase: TaskPhase | None = None
    current_plan_revision_id: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    facts: tuple[DomainMutationFact, ...] = Field(default=(), max_length=2048)
    occurred_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def require_effect(self) -> "PerTaskMutationProposal":
        if (
            self.task_phase is None
            and self.current_plan_revision_id is None
            and not self.facts
        ):
            raise ValueError("per-task mutation proposal has no effect")
        return self


class _OwnedLifecycleMutation(WorkbenchV2Contract):
    task_execution: TaskExecution
    main_agent: MainAgent
    agent_sessions: tuple[AgentSession, ...] = Field(default=(), max_length=1024)
    extra_events: tuple[LedgerEvent, ...] = Field(default=(), max_length=2048)
    new_generation: int = Field(ge=0)


class DomainMutationVerifier(Protocol):
    def __call__(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool: ...


@dataclass(frozen=True, slots=True)
class _DomainMutationPreverification:
    """Ephemeral proof that one pure verifier accepted one exact B03 head."""

    capability: object
    execution_id: str
    proposal: PerTaskMutationProposal
    view: LifecycleView
    verifier: DomainMutationVerifier


class ChildLifecycleWriterPort:
    """Controller-only durable writer for B08 child facts.

    The port is not part of the external Task surface. Composition mints it
    with the lifecycle-internal capability after registering B08 verification.
    """

    __slots__ = ("_authority_ref", "_controller", "_composition_capability")

    def __init__(
        self,
        controller: "LifecycleController",
        authority_ref: str,
        *,
        _composition_capability: object,
    ) -> None:
        controller._validate_child_controller_composition_capability(
            _composition_capability
        )
        self._controller = controller
        self._authority_ref = authority_ref
        self._composition_capability = _composition_capability

    def commit(
        self,
        *,
        execution_id: str,
        expected_head_sequence: int,
        expected_head_transaction_sha256: str,
        expected_generation: int,
        command_id: str,
        proposal: PerTaskMutationProposal,
    ) -> LifecycleView:
        with self._controller.task_store._fresh_runtime_fence():
            return self._commit_fenced(
                execution_id=execution_id,
                expected_head_sequence=expected_head_sequence,
                expected_head_transaction_sha256=(
                    expected_head_transaction_sha256
                ),
                expected_generation=expected_generation,
                command_id=command_id,
                proposal=proposal,
            )

    def _commit_fenced(
        self,
        *,
        execution_id: str,
        expected_head_sequence: int,
        expected_head_transaction_sha256: str,
        expected_generation: int,
        command_id: str,
        proposal: PerTaskMutationProposal,
    ) -> LifecycleView:
        if proposal.authority_ref != self._authority_ref:
            raise LifecycleAuthorizationError(
                "child writer proposal authority does not match its port"
            )
        outcome = self._controller._apply_child_controller_mutation_outcome(
            _capability=self._composition_capability,
            execution_id=execution_id,
            expected_head_sequence=expected_head_sequence,
            expected_head_transaction_sha256=expected_head_transaction_sha256,
            expected_generation=expected_generation,
            command_id=command_id,
            proposal=proposal,
        )
        if not outcome.replayed:
            self._controller._notify_lifecycle_change(outcome.view)
        return outcome.view


class BarrierEvidenceVerifier(Protocol):
    def __call__(
        self,
        evidence: BarrierDomainEvidence,
        view: LifecycleView,
    ) -> bool: ...


class ConsultationObligationEvidenceVerifier(Protocol):
    def __call__(
        self,
        request: ConsultationRequest,
        view: LifecycleView,
    ) -> ConsultationObligationEvidence | None: ...


class ConsultationReplyVerifier(Protocol):
    def __call__(
        self,
        reply: ConsultationReply,
        request: ConsultationRequest,
        view: LifecycleView,
    ) -> bool: ...


class EffectStartIntentVerifier(Protocol):
    """Pure verifier for an already-durable domain intent and recovery claim."""

    def __call__(
        self,
        request: EffectStartRequest,
        context: EffectStartVerificationContext,
    ) -> bool: ...


class EffectStartSink(Protocol):
    """Non-blocking durable claim/enqueue sink; it must never re-enter B04."""

    def ensure_started_once(
        self,
        claim_request: EffectStartClaimRequest,
    ) -> EffectStartSinkClaim: ...


@dataclass(frozen=True)
class EffectStartAuthorityRegistration:
    authority_ref: str
    kind: EffectStartKind
    intent_verifier: EffectStartIntentVerifier
    sink: EffectStartSink
    domain_event_types: tuple[str, ...] | None = None


class EffectStartFencePort(Protocol):
    def start_if_current(
        self,
        request: EffectStartRequest,
    ) -> EffectStartReceipt: ...


class LifecycleQueueNotifier(Protocol):
    def notify_lifecycle_change(self, execution_id: str): ...


class SessionLeaseFence(Protocol):
    task_execution_id: str
    session_id: str
    lease_id: str
    lease_owner_ref: str
    generation: int
    ledger_sequence: int
    lease_deadline_unix_ms: int

    def model_dump(self, *, mode: str): ...


DomainEventReducer = Callable[[JsonValue, DomainEventRecord], JsonValue]


_OwnedMutationBuilder = Callable[[LifecycleView, int], _OwnedLifecycleMutation]
_LIFECYCLE_INTERNAL_CAPABILITY = object()
_B06_ADMINISTRATIVE_FUSE_CAPABILITY = object()


class _ChildControllerCompositionCapability:
    """Non-serializable controller authority minted only by B04 composition."""

    __slots__ = (
        "_lifecycle",
        "_nonce",
        "_spawn_secret",
        "_production",
        "_writer_minted",
        "_verifiers_installed",
    )

    def __init__(
        self,
        *,
        lifecycle: "LifecycleController",
        nonce: object,
        spawn_secret: bytes,
        production: bool,
        _capability: object,
    ) -> None:
        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError(
                "child controller composition issuer is not trusted"
            )
        self._lifecycle = lifecycle
        self._nonce = nonce
        self._spawn_secret = spawn_secret
        self._production = production
        self._writer_minted = False
        self._verifiers_installed = False

    def __copy__(self):
        raise TypeError("child controller composition capability cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("child controller composition capability cannot be copied")

    def __reduce__(self):
        raise TypeError("child controller composition capability cannot be serialized")


class _MainChildSpawnIssuer:
    """Trusted Main-runtime issuer; the production composer controls distribution."""

    __slots__ = ("_capability", "_lifecycle", "_time")

    def __init__(
        self,
        *,
        lifecycle: "LifecycleController",
        capability: _ChildControllerCompositionCapability,
        current_time_authority: ChildCurrentTimeAuthorityPort,
        _issuer_capability: object,
    ) -> None:
        if _issuer_capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("Child spawn issuer is not trusted")
        self._lifecycle = lifecycle
        self._capability = capability
        self._time = current_time_authority

    def issue(
        self,
        request: ChildSpawnRequest,
        *,
        lease_fence: SessionLeaseFence,
        lease_owner_ref: str,
    ) -> ChildSpawnAuthorization:
        self._lifecycle._validate_child_controller_composition_capability(
            self._capability
        )
        view = self._lifecycle.read_lifecycle_view(request.task_execution_id)
        session = view.current_session
        trusted_now_unix_ms = self._time.read_current_time_unix_ms(
            request.task_execution_id
        )
        if (
            view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or request.proposed_by.task_execution_id != view.execution_id
            or request.proposed_by.identity != view.main_agent.identity
            or session is None
            or session.owner != request.proposed_by
            or session.state
            not in {
                AgentSessionState.LEASED,
                AgentSessionState.RUNNING,
                AgentSessionState.RELEASING,
            }
            or lease_fence.task_execution_id != view.execution_id
            or lease_fence.session_id != session.session_id
            or lease_fence.lease_id != session.lease_id
            or lease_fence.lease_owner_ref != lease_owner_ref
            or session.lease_owner_ref != lease_owner_ref
            or lease_fence.generation != session.generation
            or session.lease_generation != session.generation
            or lease_fence.lease_deadline_unix_ms
            != session.lease_deadline_unix_ms
            or lease_fence.ledger_sequence > view.head_sequence
            or request.proposed_at_unix_ms > trusted_now_unix_ms
            or trusted_now_unix_ms >= lease_fence.lease_deadline_unix_ms
        ):
            raise LifecycleAuthorizationError(
                "Child proposal lacks the current trusted Main lease"
            )
        values = {
            "schema_version": "1.0",
            "task_execution_id": view.execution_id,
            "request_sha256": request.request_sha256,
            "main_owner": request.proposed_by.model_dump(mode="json"),
            "main_session_id": session.session_id,
            "main_lease_id": session.lease_id,
            "lease_owner_ref": lease_owner_ref,
            "generation": session.generation,
            "lease_deadline_unix_ms": session.lease_deadline_unix_ms,
            "issued_at_unix_ms": trusted_now_unix_ms,
        }
        mac = hmac.new(
            self._capability._spawn_secret,
            canonical_json_bytes(values),
            hashlib.sha256,
        ).hexdigest()
        return ChildSpawnAuthorization(
            task_execution_id=view.execution_id,
            request_sha256=request.request_sha256,
            main_owner=request.proposed_by,
            main_session_id=session.session_id,
            main_lease_id=session.lease_id,
            lease_owner_ref=lease_owner_ref,
            generation=session.generation,
            lease_deadline_unix_ms=session.lease_deadline_unix_ms,
            issued_at_unix_ms=trusted_now_unix_ms,
            authorization_mac_sha256=mac,
        )

    def __copy__(self):
        raise TypeError("Child spawn issuer cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("Child spawn issuer cannot be copied")

    def __reduce__(self):
        raise TypeError("Child spawn issuer cannot be serialized")


@dataclass(frozen=True)
class _ChildDelegationComposition:
    controller_capability: _ChildControllerCompositionCapability
    main_spawn_issuer: _MainChildSpawnIssuer

_ALLOWED_TRANSITIONS = {
    TaskLifecycleState.QUEUED: {
        TaskLifecycleState.QUEUED,
        TaskLifecycleState.ACTIVE,
        TaskLifecycleState.CANCELLING,
    },
    TaskLifecycleState.ACTIVE: {
        TaskLifecycleState.ACTIVE,
        TaskLifecycleState.WAITING_FOR_BEICHEN,
        TaskLifecycleState.CANCELLING,
        TaskLifecycleState.FINALIZING,
    },
    TaskLifecycleState.WAITING_FOR_BEICHEN: {
        TaskLifecycleState.WAITING_FOR_BEICHEN,
        TaskLifecycleState.QUEUED,
        TaskLifecycleState.CANCELLING,
    },
    TaskLifecycleState.CANCELLING: {
        TaskLifecycleState.CANCELLING,
        TaskLifecycleState.FINALIZING,
    },
    TaskLifecycleState.FINALIZING: {
        TaskLifecycleState.FINALIZING,
        TaskLifecycleState.TERMINAL,
    },
    TaskLifecycleState.TERMINAL: {TaskLifecycleState.TERMINAL},
}


def _payload_dict(model: WorkbenchV2Contract) -> dict[str, JsonValue]:
    return model.model_dump(mode="json")


def _validate_lifecycle_invariants(
    task: TaskExecution,
    main: MainAgent,
    sessions: Iterable[AgentSession],
) -> None:
    session_tuple = tuple(sessions)
    if task.execution_id != main.task_execution_id:
        raise LifecycleConflictError("TaskExecution and MainAgent IDs disagree")
    if task.main_agent_identity != main.identity:
        raise LifecycleConflictError("TaskExecution and MainAgent identities disagree")
    if task.task_port_ref != main.task_port_ref:
        raise LifecycleConflictError("TaskExecution and MainAgent ports disagree")
    if task.generation != main.current_generation:
        raise LifecycleConflictError("TaskExecution and MainAgent generations disagree")

    sessions_by_id = {session.session_id: session for session in session_tuple}
    if len(sessions_by_id) != len(session_tuple):
        raise LifecycleConflictError("AgentSession IDs are not unique")
    live_sessions = tuple(
        session
        for session in sessions_by_id.values()
        if session.state
        in {
            AgentSessionState.LEASED,
            AgentSessionState.RUNNING,
            AgentSessionState.RELEASING,
        }
    )
    if len(live_sessions) > 1:
        raise LifecycleConflictError("a MainAgent cannot have multiple live sessions")
    for session in sessions_by_id.values():
        if session.owner.task_execution_id != task.execution_id:
            raise LifecycleConflictError("AgentSession belongs to another task")
        if session.owner.identity != main.identity:
            raise LifecycleConflictError("AgentSession belongs to another MainAgent")
        if session.generation > task.generation:
            raise LifecycleConflictError("AgentSession generation is ahead of the task")

    state = task.lifecycle_state
    expected_main = {
        TaskLifecycleState.QUEUED: AgentLogicalState.READY,
        TaskLifecycleState.ACTIVE: AgentLogicalState.RUNNING,
        TaskLifecycleState.WAITING_FOR_BEICHEN: AgentLogicalState.WAITING,
        TaskLifecycleState.CANCELLING: AgentLogicalState.CANCELLING,
        TaskLifecycleState.FINALIZING: AgentLogicalState.FINALIZING,
        TaskLifecycleState.TERMINAL: AgentLogicalState.TERMINAL,
    }[state]
    if main.state is not expected_main:
        raise LifecycleConflictError("TaskExecution and MainAgent lifecycle states disagree")

    if state is TaskLifecycleState.ACTIVE:
        if main.current_session_id is None or len(live_sessions) != 1:
            raise LifecycleConflictError("active MainAgent requires exactly one live session")
        current = live_sessions[0]
        if (
            current.session_id != main.current_session_id
            or current.generation != task.generation
            or current.state is not AgentSessionState.RUNNING
        ):
            raise LifecycleConflictError("active MainAgent session fence is inconsistent")
    elif state in {
        TaskLifecycleState.QUEUED,
        TaskLifecycleState.WAITING_FOR_BEICHEN,
        TaskLifecycleState.TERMINAL,
    }:
        if main.current_session_id is not None or live_sessions:
            raise LifecycleConflictError("non-slot lifecycle state retained a live session")
    elif main.current_session_id is None:
        if live_sessions:
            raise LifecycleConflictError("detached live AgentSession is not allowed")
    else:
        if len(live_sessions) != 1 or live_sessions[0].session_id != main.current_session_id:
            raise LifecycleConflictError("slot-owning state has an inconsistent session")


class LifecycleController:
    """Canonical B04 lifecycle mutations over the immutable B03 task ledger."""

    def __init__(
        self,
        task_store: TaskExecutionStore,
        *,
        domain_mutation_verifiers: Mapping[str, DomainMutationVerifier] | None = None,
        barrier_evidence_verifiers: Mapping[str, BarrierEvidenceVerifier] | None = None,
        consultation_obligation_verifiers: Mapping[
            str, ConsultationObligationEvidenceVerifier
        ]
        | None = None,
        consultation_reply_verifier: ConsultationReplyVerifier | None = None,
        effect_start_authorities: Mapping[
            str, EffectStartAuthorityRegistration
        ]
        | None = None,
        queue_notifier: LifecycleQueueNotifier | None = None,
    ) -> None:
        self.task_store = task_store
        self.data_root = _canonical_root(task_store.data_root)
        self._lock_root = self.data_root / "b04" / "lifecycle_locks"
        self._domain_mutation_verifiers = dict(domain_mutation_verifiers or {})
        self._domain_preverification_nonce = object()
        self._barrier_evidence_verifiers = dict(barrier_evidence_verifiers or {})
        self._consultation_obligation_verifiers = dict(
            consultation_obligation_verifiers or {}
        )
        self._consultation_reply_verifier = consultation_reply_verifier
        self._effect_start_authorities = dict(effect_start_authorities or {})
        self._queue_notifier = queue_notifier
        self._child_controller_composition_nonce = object()
        self._child_controller_composition_issued = False
        if set(self._barrier_evidence_verifiers) - set(BARRIER_DOMAINS):
            raise ValueError("unknown barrier evidence verifier domain")
        for authority_ref, registration in self._effect_start_authorities.items():
            if authority_ref != registration.authority_ref:
                raise ValueError("effect-start authority registry key conflicts")
            if registration.kind not in {
                "provider",
                "tool",
                "consultation_delivery",
            }:
                raise ValueError("unknown effect-start authority kind")
            if not callable(registration.intent_verifier) or not callable(
                getattr(registration.sink, "ensure_started_once", None)
            ):
                raise ValueError("effect-start authority registration is incomplete")
            event_types = registration.domain_event_types
            if event_types is not None:
                if len(set(event_types)) != len(event_types):
                    raise ValueError("effect-start domain event filter has duplicates")
                if any(_is_protected_event_type(item) for item in event_types):
                    raise ValueError(
                        "effect-start domain event filter contains protected facts"
                    )

    def _lock_path(self, execution_id: str) -> Path:
        digest = hashlib.sha256(execution_id.encode("utf-8")).hexdigest()
        return self._lock_root / f"{digest}.lock"

    def read_lifecycle_view(self, execution_id: str) -> LifecycleView:
        _assert_not_effect_start_callback_reentry()
        transactions = self.task_store.read_transactions(execution_id)
        return self._view_from_transactions(execution_id, transactions)

    def _issue_child_delegation_composition(
        self,
        *,
        _capability: object,
        _production: bool = False,
        current_time_authority: ChildCurrentTimeAuthorityPort,
    ) -> _ChildDelegationComposition:
        """Bootstrap-only issuer; production startup must retain and split the bundle."""

        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError(
                "child delegation composition issuer is not trusted"
            )
        if self._child_controller_composition_issued:
            raise LifecycleAuthorizationError(
                "child delegation composition was already issued"
            )
        self._child_controller_composition_issued = True
        controller_capability = _ChildControllerCompositionCapability(
            lifecycle=self,
            nonce=self._child_controller_composition_nonce,
            spawn_secret=secrets.token_bytes(32),
            production=_production,
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
        )
        return _ChildDelegationComposition(
            controller_capability=controller_capability,
            main_spawn_issuer=_MainChildSpawnIssuer(
                lifecycle=self,
                capability=controller_capability,
                current_time_authority=current_time_authority,
                _issuer_capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            ),
        )

    def _rollback_child_delegation_composition(
        self,
        *,
        composition_capability: object,
        domain_verifier: object | None,
        barrier_verifier: object | None,
    ) -> None:
        """Compensate an unpublished production B08 composition."""

        self._validate_child_controller_composition_capability(
            composition_capability
        )
        assert isinstance(
            composition_capability,
            _ChildControllerCompositionCapability,
        )
        if not composition_capability._production:
            raise LifecycleAuthorizationError(
                "only production Child composition can be rolled back"
            )
        current_domain = self._domain_mutation_verifiers.get(
            CHILD_CONTROLLER_AUTHORITY_REF
        )
        current_barrier = self._barrier_evidence_verifiers.get("child")
        if (
            current_domain is not None
            and current_domain is not domain_verifier
        ) or (
            current_barrier is not None
            and current_barrier is not barrier_verifier
        ):
            raise LifecycleAuthorizationError(
                "Child delegation rollback authority is foreign"
            )
        if current_domain is domain_verifier:
            self._domain_mutation_verifiers.pop(
                CHILD_CONTROLLER_AUTHORITY_REF,
                None,
            )
        if current_barrier is barrier_verifier:
            self._barrier_evidence_verifiers.pop("child", None)
        composition_capability._writer_minted = False
        composition_capability._verifiers_installed = False
        self._child_controller_composition_issued = False

    def _retire_child_delegation_composition(
        self,
        *,
        kernel: object,
        retirement_capability: object,
        composition_capability: object,
        domain_verifier: object,
        barrier_verifier: object,
    ) -> None:
        """Withdraw the published Child writer graph at terminal kernel zero."""

        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise LifecycleAuthorizationError(
                "Child retirement lacks kernel authority"
            )
        validate(retirement_capability, component="child")
        self._validate_child_controller_composition_capability(
            composition_capability
        )
        assert isinstance(
            composition_capability,
            _ChildControllerCompositionCapability,
        )
        if (
            not composition_capability._production
            or not composition_capability._writer_minted
            or not composition_capability._verifiers_installed
            or not self._child_controller_composition_issued
            or getattr(getattr(kernel, "composition", None), "lifecycle", None)
            is not self
            or self._domain_mutation_verifiers.get(
                CHILD_CONTROLLER_AUTHORITY_REF
            )
            is not domain_verifier
            or self._barrier_evidence_verifiers.get("child")
            is not barrier_verifier
        ):
            raise LifecycleAuthorizationError(
                "Child retirement authority is foreign or incomplete"
            )
        self._domain_mutation_verifiers.pop(CHILD_CONTROLLER_AUTHORITY_REF)
        self._barrier_evidence_verifiers.pop("child")
        composition_capability._writer_minted = False
        composition_capability._verifiers_installed = False
        self._child_controller_composition_issued = False

    def _validate_child_controller_composition_capability(
        self,
        capability: object,
    ) -> None:
        if (
            not isinstance(capability, _ChildControllerCompositionCapability)
            or capability._lifecycle is not self
            or capability._nonce is not self._child_controller_composition_nonce
        ):
            raise LifecycleAuthorizationError(
                "child controller composition capability is invalid"
            )

    def _verify_child_spawn_authorization(
        self,
        *,
        composition_capability: object,
        authorization: ChildSpawnAuthorization,
        request: ChildSpawnRequest,
        view: LifecycleView,
        trusted_now_unix_ms: int,
    ) -> bool:
        try:
            self._validate_child_controller_composition_capability(
                composition_capability
            )
            assert isinstance(
                composition_capability,
                _ChildControllerCompositionCapability,
            )
            session = view.current_session
            expected_mac = hmac.new(
                composition_capability._spawn_secret,
                canonical_json_bytes(authorization.authenticated_payload),
                hashlib.sha256,
            ).hexdigest()
            return bool(
                hmac.compare_digest(
                    authorization.authorization_mac_sha256,
                    expected_mac,
                )
                and authorization.task_execution_id == view.execution_id
                and authorization.request_sha256 == request.request_sha256
                and authorization.main_owner == request.proposed_by
                and authorization.main_owner.identity == view.main_agent.identity
                and session is not None
                and session.owner == authorization.main_owner
                and session.session_id == authorization.main_session_id
                and session.lease_id == authorization.main_lease_id
                and session.lease_owner_ref == authorization.lease_owner_ref
                and session.generation == authorization.generation
                and session.lease_generation == authorization.generation
                and session.lease_deadline_unix_ms
                == authorization.lease_deadline_unix_ms
                and request.proposed_at_unix_ms <= trusted_now_unix_ms
                and authorization.issued_at_unix_ms <= trusted_now_unix_ms
                and trusted_now_unix_ms < authorization.lease_deadline_unix_ms
                and view.task_execution.lifecycle_state
                in {TaskLifecycleState.ACTIVE, TaskLifecycleState.CANCELLING}
            )
        except (AttributeError, TypeError, ValueError):
            return False

    def _mint_child_lifecycle_writer(
        self,
        *,
        composition_capability: object,
        authority_ref: str = CHILD_CONTROLLER_AUTHORITY_REF,
    ) -> ChildLifecycleWriterPort:
        self._validate_child_controller_composition_capability(
            composition_capability
        )
        if authority_ref != CHILD_CONTROLLER_AUTHORITY_REF:
            raise LifecycleAuthorizationError("unknown child controller authority")
        if authority_ref not in self._domain_mutation_verifiers:
            raise LifecycleAuthorizationError(
                "child controller authority has no registered verifier"
            )
        assert isinstance(
            composition_capability,
            _ChildControllerCompositionCapability,
        )
        if composition_capability._writer_minted:
            raise LifecycleAuthorizationError(
                "child lifecycle writer was already minted"
            )
        composition_capability._writer_minted = True
        return ChildLifecycleWriterPort(
            self,
            authority_ref,
            _composition_capability=composition_capability,
        )

    def _install_child_delegation_verifiers(
        self,
        *,
        composition_capability: object,
        domain_verifier: DomainMutationVerifier,
        barrier_verifier: BarrierEvidenceVerifier,
    ) -> None:
        """Install the exact B08 authorities once before minting its writer."""

        self._validate_child_controller_composition_capability(
            composition_capability
        )
        assert isinstance(
            composition_capability,
            _ChildControllerCompositionCapability,
        )
        if not composition_capability._production:
            raise LifecycleAuthorizationError(
                "production Child verifiers require a production composition"
            )
        if composition_capability._verifiers_installed:
            raise LifecycleAuthorizationError(
                "child delegation verifiers were already installed"
            )
        if (
            CHILD_CONTROLLER_AUTHORITY_REF in self._domain_mutation_verifiers
            or "child" in self._barrier_evidence_verifiers
        ):
            raise LifecycleAuthorizationError(
                "child delegation authority is already owned"
            )
        self._domain_mutation_verifiers[CHILD_CONTROLLER_AUTHORITY_REF] = (
            domain_verifier
        )
        self._barrier_evidence_verifiers["child"] = barrier_verifier
        composition_capability._verifiers_installed = True

    def read_domain_events(
        self,
        execution_id: str,
        *,
        event_types: tuple[str, ...] | None = None,
    ) -> DomainEventView:
        """Return canonical non-B04 facts without exposing the B03 ledger API."""

        _assert_not_effect_start_callback_reentry()
        transactions = self.task_store.read_transactions(execution_id)
        return self._domain_event_view_from_transactions(
            execution_id,
            transactions,
            event_types=event_types,
        )

    def _domain_event_view_from_transactions(
        self,
        execution_id: str,
        transactions,
        *,
        event_types: tuple[str, ...] | None,
    ) -> DomainEventView:
        selected = None if event_types is None else frozenset(event_types)
        if selected is not None:
            if len(selected) != len(event_types):
                raise ValueError("domain event type filter contains duplicates")
            if any(_is_protected_event_type(event_type) for event_type in selected):
                raise LifecycleAuthorizationError(
                    "protected B04 events are not available through the domain port"
                )
        cached = self.task_store._read_scope_domain_event_view(
            execution_id,
            transactions,
        )
        if cached is None:
            head = transactions[-1]
            unfiltered = self._project_live_value(
                execution_id, "lifecycle.domain-events", None,
                head_sequence=head.sequence,
                head_transaction_sha256=head.transaction_sha256,
                builder=lambda previous: self._build_unfiltered_domain_event_view(
                    execution_id, transactions, previous=previous,
                ),
            )
            self.task_store._cache_read_scope_domain_event_view(
                execution_id,
                transactions,
                unfiltered,
            )
        elif type(cached) is DomainEventView:
            unfiltered = cached
        else:
            raise LifecycleConflictError(
                "read scope contains an invalid domain event projection"
            )
        if selected is None:
            return unfiltered
        return DomainEventView(
            execution_id=unfiltered.execution_id,
            head_sequence=unfiltered.head_sequence,
            head_transaction_sha256=unfiltered.head_transaction_sha256,
            generation=unfiltered.generation,
            events=tuple(
                event for event in unfiltered.events if event.event_type in selected
            ),
        )

    def _build_unfiltered_domain_event_view(
        self,
        execution_id: str,
        transactions,
        *,
        previous: DomainEventView | None = None,
    ) -> DomainEventView:
        head = transactions[-1]
        start = 0
        prior_events: tuple[DomainEventRecord, ...] = ()
        if (
            previous is not None
            and previous.execution_id == execution_id
            and previous.head_sequence <= len(transactions)
            and transactions[previous.head_sequence - 1].transaction_sha256
            == previous.head_transaction_sha256
        ):
            start = previous.head_sequence
            prior_events = previous.events
        facts: list[DomainEventRecord] = []
        for transaction in transactions[start:]:
            for event_index, event in enumerate(transaction.events):
                if _is_protected_event_type(event.event_type):
                    continue
                if event.task_execution_id != execution_id:
                    raise LifecycleConflictError(
                        "domain event belongs to another TaskExecution"
                    )
                facts.append(
                    transfer_domain_payload(event, DomainEventRecord.model_construct(
                        transaction_sequence=transaction.sequence,
                        transaction_sha256=transaction.transaction_sha256,
                        generation=transaction.generation,
                        event_index=event_index,
                        event_id=event.event_id,
                        event_type=event.event_type,
                        payload=event.payload,
                        payload_sha256=event.payload_sha256,
                        artifact_refs=event.artifact_refs,
                        occurred_at_unix_ms=event.occurred_at_unix_ms,
                    ))
                )
        events = (*prior_events, *facts) if facts else prior_events
        if len(events) > 100_000:
            raise LifecycleConflictError("domain event projection exceeds its limit")
        # The store has accepted these immutable transaction/event fields.
        # A domain view shares them; it does not revalidate a second schema.
        return DomainEventView.model_construct(
            execution_id=execution_id,
            head_sequence=head.sequence,
            head_transaction_sha256=head.transaction_sha256,
            generation=head.generation,
            events=events,
        )

    def _project_live_value(
        self, execution_id: str, namespace: str, lineage: object, *,
        head_sequence: int, head_transaction_sha256: str,
        builder: Callable[[object | None], object],
    ) -> object:
        return self.task_store._project_live_value(
            execution_id, namespace, lineage,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            builder=builder,
        )

    def _read_scope_b05_fold_state(
        self,
        execution_id: str,
        *,
        registry_lineage: object,
        head_sequence: int,
        head_transaction_sha256: str,
        generation: int,
    ) -> object | None:
        return self.task_store._read_scope_b05_fold_state(
            execution_id,
            registry_lineage=registry_lineage,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            generation=generation,
        )

    def _cache_read_scope_b05_fold_state(
        self,
        execution_id: str,
        *,
        registry_lineage: object,
        head_sequence: int,
        head_transaction_sha256: str,
        generation: int,
        fold_state: object,
    ) -> None:
        self.task_store._cache_read_scope_b05_fold_state(
            execution_id,
            registry_lineage=registry_lineage,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            generation=generation,
            fold_state=fold_state,
        )

    def _read_scope_b06_projection(self, execution_id: str, **binding) -> object | None:
        return self.task_store._read_scope_b06_projection(execution_id, **binding)

    def _cache_read_scope_b06_projection(self, execution_id: str, **binding) -> None:
        self.task_store._cache_read_scope_b06_projection(execution_id, **binding)

    def fold_domain_events(
        self,
        execution_id: str,
        *,
        event_types: tuple[str, ...] | None,
        initial_value: JsonValue,
        reducer: DomainEventReducer,
    ) -> DomainEventFoldResult:
        """Fold a canonically ordered, deep-frozen domain event stream."""

        stream = self.read_domain_events(execution_id, event_types=event_types)
        folded: JsonValue = json.loads(
            canonical_json_bytes(initial_value).decode("utf-8")
        )
        for event in stream.events:
            folded = json.loads(
                canonical_json_bytes(reducer(folded, event)).decode("utf-8")
            )
        return DomainEventFoldResult(
            execution_id=execution_id,
            head_sequence=stream.head_sequence,
            head_transaction_sha256=stream.head_transaction_sha256,
            generation=stream.generation,
            event_count=len(stream.events),
            folded_value=folded,
            folded_value_sha256=canonical_sha256(folded),
        )

    def _notify_lifecycle_change(self, view: LifecycleView) -> None:
        if self._queue_notifier is not None:
            self._queue_notifier.notify_lifecycle_change(view.execution_id)

    @staticmethod
    def _session_lease_identity_fence_matches(
        current: LifecycleView,
        *,
        lease_fence: SessionLeaseFence,
        lease_owner_ref: str,
    ) -> bool:
        session = current.current_session
        return bool(
            current.execution_id == lease_fence.task_execution_id
            and current.head_sequence == lease_fence.ledger_sequence
            and current.generation == lease_fence.generation
            and session is not None
            and session.session_id == lease_fence.session_id
            and session.lease_id == lease_fence.lease_id
            and session.lease_owner_ref == lease_owner_ref
            and lease_fence.lease_owner_ref == lease_owner_ref
            and session.generation == lease_fence.generation
            and session.lease_generation == lease_fence.generation
            and session.lease_deadline_unix_ms
            == lease_fence.lease_deadline_unix_ms
            and session.state
            in {
                AgentSessionState.LEASED,
                AgentSessionState.RUNNING,
                AgentSessionState.RELEASING,
            }
        )

    @classmethod
    def _validate_session_lease_fence(
        cls,
        current: LifecycleView,
        *,
        lease_fence: SessionLeaseFence,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int,
    ) -> None:
        if (
            not cls._session_lease_identity_fence_matches(
                current,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
            )
            or observed_wall_clock_unix_ms
            >= lease_fence.lease_deadline_unix_ms
        ):
            raise LifecycleConflictError("AgentSession writer fence is stale")

    def _view_from_transactions(
        self,
        execution_id: str,
        transactions,
    ) -> LifecycleView:
        return self._view_from_transactions_in_scope(execution_id, transactions)

    def _view_from_transactions_in_scope(
        self, execution_id: str, transactions,
    ) -> LifecycleView:
        cached = self.task_store._read_scope_lifecycle_view(
            execution_id,
            transactions,
        )
        if cached is None:
            projections = self.task_store._read_scope_task_projections(
                execution_id, transactions
            )
            if projections is None:
                _state, projections = self.task_store._current_task_projection_state(
                    execution_id, transactions,
                )
            if (
                type(projections) is not tuple
                or len(projections) != 2
                or type(projections[0]) is not TaskProjection
            ):
                raise LifecycleConflictError(
                    "read scope contains an invalid task projection"
                )
            if not transactions:
                raise LifecycleConflictError("canonical TaskExecution/MainAgent is incomplete")

            def advance(previous):
                if previous is not None and (
                    type(previous) is not _LifecycleFoldState
                    or previous.view.execution_id != execution_id
                    or previous.transaction_count > len(transactions)
                    or transactions[previous.transaction_count - 1] is not previous.last_transaction
                ):
                    raise LifecycleConflictError("lifecycle projection prefix changed")
                return self._advance_lifecycle_state(
                    execution_id, transactions, projection=projections[0], previous=previous,
                )

            head = transactions[-1]
            state = self._project_live_value(
                execution_id, "lifecycle.current-view.v2", None,
                head_sequence=head.sequence,
                head_transaction_sha256=head.transaction_sha256,
                builder=advance,
            )
            view = state.view
            self.task_store._cache_read_scope_lifecycle_view(
                execution_id,
                transactions,
                view,
            )
            return view
        if type(cached) is not LifecycleView:
            raise LifecycleConflictError(
                "read scope contains an invalid lifecycle projection"
            )
        return cached

    @staticmethod
    def _build_lifecycle_view_from_transactions(
        execution_id: str,
        transactions,
        *,
        projection: TaskProjection | None = None,
    ) -> LifecycleView:
        return LifecycleController._advance_lifecycle_state(
            execution_id, transactions, projection=projection, previous=None,
        ).view

    @staticmethod
    def _advance_lifecycle_state(
        execution_id: str,
        transactions,
        *,
        projection: TaskProjection | None,
        previous: _LifecycleFoldState | None,
    ) -> _LifecycleFoldState:
        if projection is None:
            projection, _inbox = fold_task_projections(
                execution_id=execution_id,
                transactions=transactions,
            )
        elif (
            projection.task_execution_id != execution_id
            or not transactions
            or projection.last_sequence != transactions[-1].sequence
            or projection.last_transaction_sha256 != transactions[-1].transaction_sha256
            or projection.generation != transactions[-1].generation
        ):
            raise LifecycleConflictError("read-scope task projection lineage changed")
        task = projection.task_execution
        main = projection.main_agent
        if task is None or main is None or not transactions:
            raise LifecycleConflictError("canonical TaskExecution/MainAgent is incomplete")

        prior = previous.view if previous is not None else None
        cancel_recorded = prior.cancel_intent_recorded if prior else False
        cancel_reason = prior.cancel_reason if prior else None
        cancel_requested_by = prior.cancel_requested_by if prior else None
        requests = previous.requests if previous else {}
        obligation_evidence = previous.obligations if previous else {}
        latest_reply = prior.latest_consultation_reply if prior else None
        latest_timeout = prior.latest_consultation_timeout if prior else None
        barriers = {item.domain: item for item in prior.barrier_evidence} if prior else {}
        controller_terminal_closure = prior.controller_terminal_closure if prior else None
        finalization_guard = prior.finalization_guard if prior else None
        authorizations_by_digest = previous.authorizations if previous else {}
        new_authorizations: list[EffectStartAuthorization] = []
        new_receipts: list[EffectStartReceipt] = []
        start = previous.transaction_count if previous else 0
        for transaction in transactions[start:]:
            for event in transaction.events:
                if event.event_type == CANCEL_INTENT_EVENT:
                    payload = json.loads(canonical_json_bytes(event.payload))
                    if set(payload) != {"reason", "requested_by"} or not all(
                        isinstance(payload[key], str) and payload[key]
                        for key in ("reason", "requested_by")
                    ):
                        raise LifecycleConflictError(
                            "cancel intent payload is not canonical"
                        )
                    cancel_recorded = True
                    cancel_reason = payload["reason"]
                    cancel_requested_by = payload["requested_by"]
                elif event.event_type == CONSULTATION_OPENED_EVENT:
                    request = ConsultationRequest.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                    if not isinstance(requests, dict):
                        requests = dict(requests)
                    requests[request.request_id] = request
                elif event.event_type == CONSULTATION_OBLIGATION_EVIDENCE_EVENT:
                    evidence = ConsultationObligationEvidence.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                    if not isinstance(obligation_evidence, dict):
                        obligation_evidence = dict(obligation_evidence)
                    obligation_evidence[evidence.request_id] = evidence
                elif event.event_type == CONSULTATION_REPLIED_EVENT:
                    latest_reply = ConsultationReply.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                elif event.event_type == CONSULTATION_EXPIRED_EVENT:
                    latest_timeout = ConsultationTimeoutResolution.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                elif event.event_type == BARRIER_EVIDENCE_EVENT:
                    evidence = BarrierDomainEvidence.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                    barriers[evidence.domain] = evidence
                elif event.event_type == CONTROLLER_TERMINAL_CLOSURE_EVENT:
                    if controller_terminal_closure is not None:
                        raise LifecycleConflictError(
                            "TaskExecution has more than one controller terminal closure"
                        )
                    closure = ControllerTerminalClosure.model_validate_json(
                        canonical_json_bytes(event.payload)
                    )
                    if (
                        event.task_execution_id != execution_id
                        or closure.task_execution_id != execution_id
                        or closure.generation != transaction.generation
                    ):
                        raise LifecycleConflictError(
                            "controller terminal closure transaction fence is invalid"
                        )
                    controller_terminal_closure = closure
                elif event.event_type == FINALIZATION_GUARD_EVENT:
                    if finalization_guard is not None:
                        raise LifecycleConflictError(
                            "TaskExecution has more than one finalization guard"
                        )
                    payload = json.loads(canonical_json_bytes(event.payload))
                    if frozenset(payload) not in {
                        frozenset({
                            "generation",
                            "barrier_evidence_sha256",
                        }),
                        frozenset({
                            "generation",
                            "barrier_evidence_sha256",
                            "allow_unclosed_children",
                        }),
                    }:
                        raise LifecycleConflictError(
                            "finalization guard payload is not canonical"
                        )
                    if (
                        event.task_execution_id != execution_id
                        or payload["generation"] != transaction.generation
                    ):
                        raise LifecycleConflictError(
                            "finalization guard transaction fence is invalid"
                        )
                    finalization_guard = FinalizationGuardEvidence(
                        generation=payload["generation"],
                        barrier_evidence_sha256=payload[
                            "barrier_evidence_sha256"
                        ],
                        allow_unclosed_children=bool(
                            payload.get("allow_unclosed_children", False)
                        ),
                        committed_sequence=transaction.sequence,
                        committed_transaction_sha256=(
                            transaction.transaction_sha256
                        ),
                        occurred_at_unix_ms=event.occurred_at_unix_ms,
                    )
                elif event.event_type == EFFECT_START_AUTHORIZED_EVENT:
                    fact = projection_event_value(EffectStartAuthorizationFact, event)
                    if (
                        fact.task_execution_id != execution_id
                        or fact.authorized_sequence != transaction.sequence
                        or fact.authorized_generation != transaction.generation
                        or fact.request.expected_head_sequence
                        != transaction.sequence - 1
                        or fact.request.expected_head_transaction_sha256
                        != transaction.previous_transaction_sha256
                    ):
                        raise LifecycleConflictError(
                            "effect-start authorization transaction fence is invalid"
                        )
                    new_authorizations.append(
                        EffectStartAuthorization(
                            **{name: getattr(fact, name) for name in type(fact).model_fields},
                            authorization_payload_sha256=event.payload_sha256,
                            authorized_head_transaction_sha256=(
                                transaction.transaction_sha256
                            ),
                            artifact_refs=event.artifact_refs,
                        )
                    )
                elif event.event_type == EFFECT_START_RECEIPT_EVENT:
                    fact = projection_event_value(EffectStartCommitFact, event)
                    if (
                        fact.task_execution_id != execution_id
                        or fact.committed_sequence != transaction.sequence
                        or fact.resulting_generation != transaction.generation
                    ):
                        raise LifecycleConflictError(
                            "effect-start receipt transaction fence is invalid"
                        )
                    new_receipts.append(
                        EffectStartReceipt(
                            **{name: getattr(fact, name) for name in type(fact).model_fields},
                            committed_head_transaction_sha256=(
                                transaction.transaction_sha256
                            ),
                            artifact_refs=event.artifact_refs,
                        )
                    )

        if new_authorizations and not isinstance(authorizations_by_digest, dict):
            authorizations_by_digest = dict(authorizations_by_digest)
        for authorization in new_authorizations:
            if authorization.authorization_payload_sha256 in authorizations_by_digest:
                raise LifecycleConflictError("effect-start authorization is ambiguous")
            authorizations_by_digest[authorization.authorization_payload_sha256] = authorization
        for receipt in new_receipts:
            authorization = authorizations_by_digest.get(
                receipt.authorization_payload_sha256
            )
            if (
                authorization is None
                or receipt.command_id != authorization.command_id
                or receipt.authority_ref != authorization.authority_ref
                or receipt.kind != authorization.kind
                or receipt.task_execution_id != authorization.task_execution_id
                or receipt.idempotency_key != authorization.idempotency_key
                or receipt.request_sha256 != authorization.request_sha256
                or receipt.authorized_head_transaction_sha256
                != authorization.authorized_head_transaction_sha256
                or receipt.authorized_sequence != authorization.authorized_sequence
                or receipt.authorized_generation
                != authorization.authorized_generation
                or receipt.trusted_now_unix_ms
                != authorization.trusted_now_unix_ms
                or receipt.authorization_deadline_unix_ms
                != authorization.authorization_deadline_unix_ms
            ):
                raise LifecycleConflictError(
                    "effect-start receipt does not close its authorization"
                )

        _validate_lifecycle_invariants(task, main, projection.agent_sessions)
        open_request = (
            requests.get(task.open_consultation_request_id)
            if task.open_consultation_request_id is not None
            else None
        )
        if task.open_consultation_request_id is not None:
            if open_request is None:
                raise LifecycleConflictError("waiting task lacks its durable consultation")
            open_evidence = obligation_evidence.get(
                task.open_consultation_request_id
            )
            if open_evidence is None:
                raise LifecycleConflictError(
                    "waiting task lacks durable consultation obligation evidence"
                )
        else:
            open_evidence = None
        view = LifecycleView(
            execution_id=execution_id,
            head_sequence=projection.last_sequence,
            head_transaction_sha256=projection.last_transaction_sha256,
            generation=projection.generation,
            task_execution=task,
            main_agent=main,
            agent_sessions=projection.agent_sessions,
            child_assignments=projection.child_assignments,
            child_results=projection.child_results,
            cancel_intent_recorded=cancel_recorded,
            cancel_reason=cancel_reason,
            cancel_requested_by=cancel_requested_by,
            open_consultation=open_request,
            open_consultation_obligation_evidence=open_evidence,
            latest_consultation_reply=latest_reply,
            latest_consultation_timeout=latest_timeout,
            barrier_evidence=tuple(barriers[key] for key in sorted(barriers)),
            controller_terminal_closure=controller_terminal_closure,
            finalization_guard=finalization_guard,
            effect_start_authorizations=(prior.effect_start_authorizations if prior else ()) + tuple(new_authorizations),
            effect_start_receipts=(prior.effect_start_receipts if prior else ()) + tuple(new_receipts),
        )
        return _LifecycleFoldState(
            len(transactions), transactions[-1], view,
            MappingProxyType(requests), MappingProxyType(obligation_evidence),
            MappingProxyType(authorizations_by_digest),
        )

    def _command_receipt_in(
        self,
        transactions,
        *,
        command_id: str,
    ):
        if not transactions:
            return None

        def advance(previous):
            extends = (
                type(previous) is _LifecycleCommandReceiptIndex
                and previous.transaction_count <= len(transactions)
                and transactions[previous.transaction_count - 1]
                is previous.last_transaction
            )
            start = previous.transaction_count if extends else 0
            receipts = dict(previous.receipts) if extends else {}
            for transaction in transactions[start:]:
                for event in transaction.events:
                    if event.event_type == LIFECYCLE_COMMAND_COMMITTED_EVENT:
                        fact = lifecycle_command_fact(event)
                        receipt = LifecycleCommandReceipt(
                            command_id=fact.command_id, operation=fact.operation,
                            command_payload_sha256=fact.command_payload_sha256,
                            committed_sequence=transaction.sequence,
                            resulting_generation=transaction.generation,
                        )
                    elif event.event_type == COMMAND_RECEIPT_EVENT:
                        receipt = projection_event_value(LifecycleCommandReceipt, event)
                    else:
                        continue
                    if (
                        receipt.committed_sequence != transaction.sequence
                        or receipt.resulting_generation != transaction.generation
                    ):
                        raise LifecycleConflictError(
                            "lifecycle command receipt fence is invalid"
                        )
                    if receipt.command_id in receipts:
                        raise LifecycleConflictError(
                            "lifecycle command receipt is ambiguous"
                        )
                    receipts[receipt.command_id] = (transaction, receipt)
            return _LifecycleCommandReceiptIndex(
                len(transactions), transactions[-1], MappingProxyType(receipts),
            )

        head = transactions[-1]
        # Canonical transactions are accepted by the store. Decode each receipt
        # once per live prefix instead of reparsing history for every command.
        index = self._project_live_value(
            head.ledger_id, "lifecycle.command-receipts", None,
            head_sequence=head.sequence,
            head_transaction_sha256=head.transaction_sha256,
            builder=advance,
        )
        return index.receipts.get(command_id)

    def _apply_child_controller_mutation_outcome(
        self,
        *,
        _capability: object,
        execution_id: str,
        expected_head_sequence: int,
        expected_head_transaction_sha256: str,
        expected_generation: int,
        command_id: str,
        proposal: PerTaskMutationProposal,
    ) -> LifecycleCommandCommitOutcome:
        self._validate_child_controller_composition_capability(_capability)
        if proposal.authority_ref != CHILD_CONTROLLER_AUTHORITY_REF:
            raise LifecycleAuthorizationError("child mutation authority is invalid")
        if proposal.task_phase is not None or proposal.current_plan_revision_id is not None:
            raise LifecycleAuthorizationError(
                "child controller cannot mutate Main planning fields"
            )

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            if current.task_execution.lifecycle_state not in {
                TaskLifecycleState.ACTIVE,
                TaskLifecycleState.CANCELLING,
            }:
                raise LifecycleConflictError(
                    "child controller mutation requires active or cancelling task"
                )
            verifier = self._domain_mutation_verifiers.get(proposal.authority_ref)
            if verifier is None or not verifier(proposal, current):
                raise LifecycleAuthorizationError(
                    "child controller domain verifier rejected proposal"
                )
            occurred_at = max(
                proposal.occurred_at_unix_ms,
                current.task_execution.updated_at_unix_ms,
            )
            events = tuple(
                _domain_fact_event(
                    fact,
                    event_id=_event_id(command_id, fact.event_type, str(index)),
                    task_execution_id=execution_id,
                    agent_owner=current.main_agent.identity.as_ref(),
                    occurred_at_unix_ms=occurred_at,
                )
                for index, fact in enumerate(proposal.facts)
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": occurred_at,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={"updated_at_unix_ms": occurred_at}
                ),
                extra_events=events,
                new_generation=current.generation,
            )

        return self._apply_owned_mutation_outcome(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=expected_head_sequence,
            expected_head_transaction_sha256=expected_head_transaction_sha256,
            expected_generation=expected_generation,
            command_id=command_id,
            operation=f"child.{proposal.operation}",
            command_payload=proposal,
            mutation=build,
            committed_at_unix_ms=proposal.occurred_at_unix_ms,
        )

    def _apply_child_controller_mutation(
        self,
        *,
        _capability: object,
        execution_id: str,
        expected_head_sequence: int,
        expected_head_transaction_sha256: str,
        expected_generation: int,
        command_id: str,
        proposal: PerTaskMutationProposal,
    ) -> LifecycleView:
        """Compatibility view over the typed Child mutation outcome."""

        return self._apply_child_controller_mutation_outcome(
            _capability=_capability,
            execution_id=execution_id,
            expected_head_sequence=expected_head_sequence,
            expected_head_transaction_sha256=expected_head_transaction_sha256,
            expected_generation=expected_generation,
            command_id=command_id,
            proposal=proposal,
        ).view

    def _apply_fenced_domain_mutation(
        self,
        *,
        _capability: object,
        execution_id: str,
        expected_head_transaction_sha256: str,
        lease_fence: SessionLeaseFence,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int,
        commit_wall_clock: Callable[[], int],
        command_id: str,
        proposal: PerTaskMutationProposal,
        preverification: _DomainMutationPreverification | None,
    ) -> LifecycleView:
        """Internal half of the lease-manager-owned domain writer port."""

        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("internal lifecycle capability is invalid")
        if proposal.authority_ref == CHILD_CONTROLLER_AUTHORITY_REF:
            raise LifecycleAuthorizationError(
                "child controller facts require the private composition writer"
            )
        if type(observed_wall_clock_unix_ms) is not int or observed_wall_clock_unix_ms < 0:
            raise ValueError("observed wall clock must be a non-negative integer")
        if lease_fence.task_execution_id != execution_id:
            raise LifecycleConflictError("domain mutation lease task conflicts")

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            if proposal.occurred_at_unix_ms > observed_wall_clock_unix_ms:
                raise LifecycleConflictError(
                    "domain mutation occurrence time is ahead of trusted time"
                )
            verifier = self._domain_mutation_verifiers.get(proposal.authority_ref)
            if verifier is None:
                raise LifecycleAuthorizationError(
                    "per-task mutation authority has no registered verifier"
                )
            if (
                preverification is None
                or preverification.capability is not self._domain_preverification_nonce
                or preverification.execution_id != execution_id
                or preverification.proposal != proposal
                or preverification.view != current
                or preverification.verifier is not verifier
            ):
                raise LifecycleAuthorizationError(
                    "per-task mutation verifier rejected proposal"
                )
            # Event time is historical; writer authority is checked after the
            # pure verifier, while the canonical lease and task locks are held.
            committed_observation = max(
                observed_wall_clock_unix_ms, commit_wall_clock()
            )
            allow_expired_child_closure = False
            if committed_observation >= lease_fence.lease_deadline_unix_ms:
                from .budget import B06DomainVerifier

                allow_expired_child_closure = bool(
                    type(verifier) is B06DomainVerifier
                    and verifier._is_exact_b08_known_not_executed_child_settlement(
                        proposal,
                        current,
                    )
                )
            if (
                not self._session_lease_identity_fence_matches(
                    current,
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                )
                or (
                    committed_observation
                    >= lease_fence.lease_deadline_unix_ms
                    and not allow_expired_child_closure
                )
            ):
                error = LifecycleConflictError("AgentSession writer fence is stale")
                error._fence_rejection = _write_fence_rejection_facts(
                    current,
                    expected_ledger_sequence=lease_fence.ledger_sequence,
                    generation=lease_fence.generation,
                    lease_id=lease_fence.lease_id,
                    lease_owner_ref=lease_owner_ref,
                    observed_wall_clock_unix_ms=committed_observation,
                    lease_deadline_unix_ms=lease_fence.lease_deadline_unix_ms,
                )
                raise error
            occurred_at = max(
                proposal.occurred_at_unix_ms,
                current.task_execution.updated_at_unix_ms,
            )
            task_updates = {
                "ledger_sequence": sequence,
                "updated_at_unix_ms": occurred_at,
            }
            if proposal.task_phase is not None:
                task_updates["phase"] = proposal.task_phase
            if proposal.current_plan_revision_id is not None:
                task_updates["current_plan_revision_id"] = (
                    proposal.current_plan_revision_id
                )
            events = tuple(
                _domain_fact_event(
                    fact,
                    event_id=_event_id(command_id, fact.event_type, str(index)),
                    task_execution_id=execution_id,
                    agent_owner=current.main_agent.identity.as_ref(),
                    occurred_at_unix_ms=occurred_at,
                )
                for index, fact in enumerate(proposal.facts)
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(update=task_updates),
                main_agent=current.main_agent.model_copy(
                    update={"updated_at_unix_ms": occurred_at}
                ),
                extra_events=events,
                new_generation=current.generation,
            )

        result = self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=lease_fence.ledger_sequence,
            expected_head_transaction_sha256=expected_head_transaction_sha256,
            expected_generation=lease_fence.generation,
            command_id=command_id,
            operation=f"domain.{proposal.operation}",
            command_payload={
                "proposal": proposal.model_dump(mode="json"),
                "lease_fence": lease_fence.model_dump(mode="json"),
                "lease_owner_ref": lease_owner_ref,
            },
            mutation=build,
            committed_at_unix_ms=proposal.occurred_at_unix_ms,
        )
        return result

    def _apply_step_result_candidate(
        self, *, _capability, candidate, proposals, accounting_only,
        observed_wall_clock_unix_ms, commit_wall_clock,
    ):
        from .step_result_phase import StepResultCandidate, result_command_binding

        if (_capability is not _LIFECYCLE_INTERNAL_CAPABILITY
                or type(candidate) is not StepResultCandidate
                or candidate.verified_publication != (self, accounting_only, proposals)):
            raise LifecycleAuthorizationError("result phase publication capability is invalid")
        candidate.assert_owner()
        prior = candidate.view
        fence = candidate.lease_fence
        command_id, operation, command_payload = result_command_binding(candidate, proposals, accounting_only)

        def build(current, sequence):
            at = max(observed_wall_clock_unix_ms, commit_wall_clock())
            if (current != prior or current.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
                    or not self._session_lease_identity_fence_matches(
                        current, lease_fence=fence, lease_owner_ref=candidate.lease_owner_ref)
                    or at >= fence.lease_deadline_unix_ms):
                raise LifecycleConflictError("result phase lost its active Task or lease fence")
            if self._domain_mutation_verifiers.get(candidate.governor._authority_ref) is not candidate.governor._production_verifier:
                raise LifecycleAuthorizationError("result phase B06 authority changed")
            if (not accounting_only and self._domain_mutation_verifiers.get(candidate.controller._authority_ref)
                    is not candidate.verified_close_verifier):
                raise LifecycleAuthorizationError("result phase B05 authority changed")
            occurred_at = max(candidate.occurred_at_unix_ms, current.task_execution.updated_at_unix_ms,
                              *(proposal.occurred_at_unix_ms for proposal in proposals))
            if occurred_at > at:
                raise LifecycleConflictError("result phase occurrence time is ahead of trusted time")
            task_updates = {"ledger_sequence": sequence, "updated_at_unix_ms": occurred_at}
            if not accounting_only:
                task_updates.update(phase=candidate.close_proposal.task_phase,
                                    current_plan_revision_id=candidate.close_proposal.current_plan_revision_id)
            facts = tuple(fact for proposal in proposals for fact in proposal.facts)
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(update=task_updates),
                main_agent=current.main_agent.model_copy(update={"updated_at_unix_ms": occurred_at}),
                new_generation=current.generation,
                extra_events=tuple(_domain_fact_event(
                    fact, event_id=_event_id(command_id, fact.event_type, str(index)),
                    task_execution_id=current.execution_id, agent_owner=current.main_agent.identity.as_ref(),
                    occurred_at_unix_ms=occurred_at,
                ) for index, fact in enumerate(facts)),
            )

        return self._apply_owned_mutation_outcome(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY, execution_id=prior.execution_id,
            expected_head_sequence=prior.head_sequence,
            expected_head_transaction_sha256=prior.head_transaction_sha256,
            expected_generation=prior.generation, command_id=command_id, operation=operation,
            command_payload=command_payload,
            mutation=build, committed_at_unix_ms=candidate.occurred_at_unix_ms,
        )

    def _apply_step_preparation_candidate(
        self, *, _capability, candidate, proposals,
        observed_wall_clock_unix_ms, commit_wall_clock,
    ):
        from .step_preparation_phase import StepPreparationCandidate, preparation_command_binding

        if (_capability is not _LIFECYCLE_INTERNAL_CAPABILITY
                or type(candidate) is not StepPreparationCandidate
                or candidate.verified_publication != (self, proposals)):
            raise LifecycleAuthorizationError("preparation publication capability is invalid")
        candidate.assert_owner()
        prior, fence = candidate.view, candidate.lease_fence
        command_id, operation, payload = preparation_command_binding(candidate, proposals)

        def build(current, sequence):
            at = max(observed_wall_clock_unix_ms, commit_wall_clock())
            if (current != prior or current.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
                    or not self._session_lease_identity_fence_matches(
                        current, lease_fence=fence, lease_owner_ref=candidate.lease_owner_ref)
                    or at >= fence.lease_deadline_unix_ms):
                raise LifecycleConflictError("preparation lost its active Task or lease fence")
            if (self._domain_mutation_verifiers.get(candidate.governor._authority_ref)
                    is not candidate.governor._production_verifier
                    or self._domain_mutation_verifiers.get(candidate.controller._authority_ref)
                    is not candidate.verified_b05_verifier):
                raise LifecycleAuthorizationError("preparation domain authority changed")
            occurred_at = max(candidate.occurred_at_unix_ms, current.task_execution.updated_at_unix_ms,
                              *(proposal.occurred_at_unix_ms for proposal in proposals))
            if occurred_at > at:
                raise LifecycleConflictError("preparation occurrence is ahead of trusted time")
            facts = tuple(fact for proposal in proposals for fact in proposal.facts)
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(update={
                    "ledger_sequence": sequence, "updated_at_unix_ms": occurred_at,
                    "phase": TaskPhase.EXECUTING,
                }),
                main_agent=current.main_agent.model_copy(update={"updated_at_unix_ms": occurred_at}),
                new_generation=current.generation,
                extra_events=tuple(_domain_fact_event(
                    fact, event_id=_event_id(command_id, fact.event_type, str(index)),
                    task_execution_id=current.execution_id, agent_owner=current.main_agent.identity.as_ref(),
                    occurred_at_unix_ms=occurred_at,
                ) for index, fact in enumerate(facts)),
            )

        return self._apply_owned_mutation_outcome(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY, execution_id=prior.execution_id,
            expected_head_sequence=prior.head_sequence,
            expected_head_transaction_sha256=prior.head_transaction_sha256,
            expected_generation=prior.generation, command_id=command_id, operation=operation,
            command_payload=payload, mutation=build,
            committed_at_unix_ms=candidate.occurred_at_unix_ms,
        )

    def _preverify_fenced_domain_mutation(
        self,
        *,
        _capability: object,
        execution_id: str,
        expected_head_transaction_sha256: str,
        lease_fence: SessionLeaseFence,
        lease_owner_ref: str,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> _DomainMutationPreverification:
        """Run a pure domain verifier before acquiring the per-Task writer locks."""

        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("internal lifecycle capability is invalid")
        if proposal.authority_ref == CHILD_CONTROLLER_AUTHORITY_REF:
            raise LifecycleAuthorizationError(
                "child controller facts require the private composition writer"
            )
        if (
            view.execution_id != execution_id
            or view.head_transaction_sha256 != expected_head_transaction_sha256
            or not self._session_lease_identity_fence_matches(
                view,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
            )
        ):
            raise LifecycleConflictError("AgentSession writer fence is stale")
        verifier = self._domain_mutation_verifiers.get(proposal.authority_ref)
        if verifier is None:
            raise LifecycleAuthorizationError(
                "per-task mutation authority has no registered verifier"
            )
        if not verifier(proposal, view):
            raise LifecycleAuthorizationError(
                "per-task mutation verifier rejected proposal"
            )
        return _DomainMutationPreverification(
            capability=self._domain_preverification_nonce,
            execution_id=execution_id,
            proposal=proposal,
            view=view,
            verifier=verifier,
        )

    def _start_effect_if_current(
        self,
        request: EffectStartRequest,
        *,
        _capability: object,
        observed_wall_clock_unix_ms: int,
        _startup_recovery: bool = False,
        _startup_target_ref: str | None = None,
        _startup_source_head_sha256: str | None = None,
    ) -> EffectStartReceipt:
        """Authorize, durably claim, and receipt an effect under one writer fence."""

        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("internal lifecycle capability is invalid")
        if type(observed_wall_clock_unix_ms) is not int or observed_wall_clock_unix_ms < 0:
            raise ValueError("observed wall clock must be a non-negative integer")
        execution_id = request.task_execution_id
        request_sha256 = canonical_sha256(request)

        if _startup_recovery:
            if (
                _startup_target_ref is None
                or _startup_source_head_sha256 is None
            ):
                raise LifecycleAuthorizationError(
                    "startup effect recovery lacks its exact mutation binding"
                )
            startup_fence = self.task_store._startup_recovery_mutation_fence(
                operation="lifecycle.effect.recover",
                target_ref=_startup_target_ref,
                source_head_sha256=_startup_source_head_sha256,
            )
        else:
            startup_fence = self.task_store._startup_runtime_fence()

        with (
            startup_fence,
            _CrossProcessFileLock(self._lock_path(execution_id)),
            ExitStack() as authorization_session,
        ):
            authorization_session.enter_context(
                self.task_store._task_mutation_session(
                    execution_id,
                    startup_authority_held=True,
                )
            )
            transactions = self.task_store.read_transactions(execution_id)
            current = self._view_from_transactions(execution_id, transactions)
            receipts = tuple(
                receipt
                for receipt in current.effect_start_receipts
                if receipt.command_id == request.command_id
            )
            if len(receipts) > 1:
                raise LifecycleConflictError("effect-start receipt is ambiguous")
            if receipts:
                receipt = receipts[0]
                if (
                    receipt.request_sha256 != request_sha256
                    or receipt.authority_ref != request.authority_ref
                    or receipt.kind != request.kind
                    or receipt.idempotency_key != request.idempotency_key
                ):
                    raise LifecycleCommandConflictError(
                        "effect-start command is bound to another request"
                    )
                return receipt
            if self._command_receipt_in(
                transactions,
                command_id=request.command_id,
            ) is not None:
                raise LifecycleCommandConflictError(
                    "effect-start command is bound to another operation"
                )

            authorizations = tuple(
                item
                for item in current.effect_start_authorizations
                if item.command_id == request.command_id
            )
            if len(authorizations) > 1:
                raise LifecycleConflictError("effect-start authorization is ambiguous")
            authorization = authorizations[0] if authorizations else None
            if authorization is not None and (
                authorization.request_sha256 != request_sha256
                or authorization.authority_ref != request.authority_ref
                or authorization.kind != request.kind
                or authorization.idempotency_key != request.idempotency_key
            ):
                raise LifecycleCommandConflictError(
                    "effect-start command is bound to another authorization"
                )
            registration = self._effect_start_authorities.get(request.authority_ref)
            if registration is None:
                raise LifecycleAuthorizationError(
                    "effect-start authority has no registered verifier and sink"
                )
            if registration.kind != request.kind:
                raise LifecycleAuthorizationError(
                    "effect-start authority is registered for another kind"
                )

            if authorization is None:
                domain_events = self._domain_event_view_from_transactions(
                    execution_id,
                    transactions,
                    event_types=registration.domain_event_types,
                )
                verification_context = EffectStartVerificationContext(
                    lifecycle_view=current,
                    domain_events=domain_events,
                    head_sequence=current.head_sequence,
                    head_transaction_sha256=current.head_transaction_sha256,
                    generation=current.generation,
                )
                deadline = (
                    request.start_deadline_unix_ms
                    if isinstance(
                        request,
                        (ProviderEffectStartRequest, ToolEffectStartRequest),
                    )
                    else request.reply_deadline_unix_ms
                )

                def authorize(
                    locked: LifecycleView,
                    sequence: int,
                ) -> _OwnedLifecycleMutation:
                    if (
                        locked.head_sequence != verification_context.head_sequence
                        or locked.head_transaction_sha256
                        != verification_context.head_transaction_sha256
                        or locked.generation != verification_context.generation
                    ):
                        raise LifecycleConflictError(
                            "effect-start verification context became stale"
                        )
                    if locked.cancel_intent_recorded:
                        raise EffectStartConflictError(
                            "durable cancel intent blocks a new effect authorization"
                        )
                    if locked.task_execution.lifecycle_state in {
                        TaskLifecycleState.CANCELLING,
                        TaskLifecycleState.FINALIZING,
                        TaskLifecycleState.TERMINAL,
                    }:
                        raise EffectStartConflictError(
                            "task lifecycle state blocks a new effect authorization"
                        )
                    if any(
                        item.idempotency_key == request.idempotency_key
                        for item in (
                            *locked.effect_start_authorizations,
                            *locked.effect_start_receipts,
                        )
                    ):
                        raise EffectStartConflictError(
                            "effect-start idempotency key is already bound"
                        )
                    if isinstance(
                        request,
                        (ProviderEffectStartRequest, ToolEffectStartRequest),
                    ):
                        if (
                            locked.task_execution.lifecycle_state
                            is not TaskLifecycleState.ACTIVE
                        ):
                            raise EffectStartConflictError(
                                "provider/tool effect requires an active MainAgent"
                            )
                        self._validate_session_lease_fence(
                            locked,
                            lease_fence=request.lease_fence,
                            lease_owner_ref=request.lease_owner_ref,
                            observed_wall_clock_unix_ms=(
                                observed_wall_clock_unix_ms
                            ),
                        )
                    else:
                        consultation = locked.open_consultation
                        if (
                            locked.task_execution.lifecycle_state
                            is not TaskLifecycleState.WAITING_FOR_BEICHEN
                            or consultation is None
                            or consultation.request_id != request.request_id
                            or consultation.task_execution_id != execution_id
                            or consultation.generation_fence
                            != request.expected_generation
                            or consultation.deadline_policy.reply_deadline_unix_ms
                            != request.reply_deadline_unix_ms
                        ):
                            raise EffectStartConflictError(
                                "consultation delivery authority is no longer current"
                            )
                    if observed_wall_clock_unix_ms >= deadline:
                        raise EffectStartConflictError(
                            "effect-start authorization deadline has elapsed"
                        )
                    with _effect_start_callback_scope(
                        owner=self,
                        verification_context=verification_context,
                    ):
                        verified = registration.intent_verifier(
                            request,
                            verification_context,
                        )
                    if verified is not True:
                        raise LifecycleAuthorizationError(
                            "effect-start durable intent verifier rejected request"
                        )
                    fact = EffectStartAuthorizationFact(
                        command_id=request.command_id,
                        authority_ref=request.authority_ref,
                        kind=request.kind,
                        task_execution_id=execution_id,
                        idempotency_key=request.idempotency_key,
                        request=request,
                        request_sha256=request_sha256,
                        authorized_sequence=sequence,
                        authorized_generation=locked.generation,
                        trusted_now_unix_ms=observed_wall_clock_unix_ms,
                        authorization_deadline_unix_ms=deadline,
                    )
                    event = LedgerEvent.create(
                        event_id=_event_id(
                            request.command_id,
                            EFFECT_START_AUTHORIZED_EVENT,
                        ),
                        event_type=EFFECT_START_AUTHORIZED_EVENT,
                        payload=_payload_dict(fact),
                        task_execution_id=execution_id,
                        agent_owner=locked.main_agent.identity.as_ref(),
                        occurred_at_unix_ms=observed_wall_clock_unix_ms,
                        artifact_refs=request.artifact_refs,
                    )
                    remember_domain_payload(
                        event, lineage=EffectStartAuthorizationFact,
                        envelope=None, body=fact,
                    )
                    occurred_at = max(
                        observed_wall_clock_unix_ms,
                        locked.task_execution.updated_at_unix_ms,
                    )
                    return _OwnedLifecycleMutation(
                        task_execution=locked.task_execution.model_copy(
                            update={
                                "ledger_sequence": sequence,
                                "updated_at_unix_ms": occurred_at,
                            }
                        ),
                        main_agent=locked.main_agent.model_copy(
                            update={"updated_at_unix_ms": occurred_at}
                        ),
                        extra_events=(event,),
                        new_generation=locked.generation,
                    )

                current = self._apply_owned_mutation(
                    _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                    execution_id=execution_id,
                    expected_head_sequence=request.expected_head_sequence,
                    expected_head_transaction_sha256=(
                        request.expected_head_transaction_sha256
                    ),
                    expected_generation=request.expected_generation,
                    command_id=_effect_authorization_command_id(
                        request.command_id
                    ),
                    operation=f"effect.authorize.{request.kind}",
                    command_payload={
                        "request": request.model_dump(mode="json"),
                        "trusted_now_unix_ms": observed_wall_clock_unix_ms,
                    },
                    mutation=authorize,
                    committed_at_unix_ms=observed_wall_clock_unix_ms,
                    _writer_lock_held=True,
                )
                authorizations = tuple(
                    item
                    for item in current.effect_start_authorizations
                    if item.command_id == request.command_id
                )
                if len(authorizations) != 1:
                    raise LifecycleConflictError(
                        "effect-start authorization was not durably published"
                    )
                authorization = authorizations[0]

            authorization_session.close()
            claim_request = EffectStartClaimRequest(
                authorization_payload_sha256=(
                    authorization.authorization_payload_sha256
                ),
                authorized_head_transaction_sha256=(
                    authorization.authorized_head_transaction_sha256
                ),
                authorized_sequence=authorization.authorized_sequence,
                authorized_generation=authorization.authorized_generation,
                trusted_now_unix_ms=authorization.trusted_now_unix_ms,
                authorization_deadline_unix_ms=(
                    authorization.authorization_deadline_unix_ms
                ),
                request=request,
                request_sha256=request_sha256,
            )
            with _effect_start_callback_scope():
                if _startup_recovery:
                    from .effect_queue import DurableEffectClaimQueue

                    if (
                        type(registration.sink) is not DurableEffectClaimQueue
                        or registration.sink.data_root != self.task_store.data_root
                    ):
                        raise LifecycleAuthorizationError(
                            "startup effect recovery requires its exact managed queue"
                        )
                    claim = registration.sink._ensure_started_once_startup_gate_held(
                        claim_request,
                        target_ref=_startup_target_ref,
                        source_head_sha256=_startup_source_head_sha256,
                    )
                else:
                    claim = registration.sink.ensure_started_once(claim_request)
            if not isinstance(claim, EffectStartSinkClaim):
                raise LifecycleAuthorizationError(
                    "effect-start sink returned an invalid claim receipt"
                )
            if (
                claim.authority_ref != request.authority_ref
                or claim.kind != request.kind
                or claim.task_execution_id != execution_id
                or claim.idempotency_key != request.idempotency_key
                or claim.authorization_payload_sha256
                != claim_request.authorization_payload_sha256
                or claim.authorized_head_transaction_sha256
                != claim_request.authorized_head_transaction_sha256
                or claim.authorized_sequence != claim_request.authorized_sequence
                or claim.authorized_generation != claim_request.authorized_generation
                or claim.trusted_now_unix_ms != claim_request.trusted_now_unix_ms
                or claim.authorization_deadline_unix_ms
                != claim_request.authorization_deadline_unix_ms
                or claim.request_sha256 != request_sha256
            ):
                raise LifecycleAuthorizationError(
                    "effect-start sink claim conflicts with authorization"
                )

            def receipt(
                locked: LifecycleView,
                sequence: int,
            ) -> _OwnedLifecycleMutation:
                if not any(
                    item.authorization_payload_sha256
                    == authorization.authorization_payload_sha256
                    for item in locked.open_effect_start_authorizations
                ):
                    raise LifecycleConflictError(
                        "effect-start authorization is no longer open"
                    )
                artifact_refs: list[ArtifactRef] = []
                artifact_keys: set[str] = set()
                for artifact_ref in (
                    *authorization.artifact_refs,
                    *claim.artifact_refs,
                ):
                    key = canonical_sha256(artifact_ref)
                    if key not in artifact_keys:
                        artifact_keys.add(key)
                        artifact_refs.append(artifact_ref)
                if len(artifact_refs) > 512:
                    raise EffectStartConflictError(
                        "effect-start receipt has too many artifact references"
                    )
                fact = EffectStartCommitFact(
                    command_id=request.command_id,
                    authority_ref=request.authority_ref,
                    kind=request.kind,
                    task_execution_id=execution_id,
                    idempotency_key=request.idempotency_key,
                    authorization_payload_sha256=(
                        authorization.authorization_payload_sha256
                    ),
                    authorized_head_transaction_sha256=(
                        authorization.authorized_head_transaction_sha256
                    ),
                    authorized_sequence=authorization.authorized_sequence,
                    authorized_generation=authorization.authorized_generation,
                    trusted_now_unix_ms=authorization.trusted_now_unix_ms,
                    authorization_deadline_unix_ms=(
                        authorization.authorization_deadline_unix_ms
                    ),
                    request_sha256=request_sha256,
                    sink_claim=claim,
                    committed_sequence=sequence,
                    resulting_generation=locked.generation,
                    committed_lifecycle_state=(
                        locked.task_execution.lifecycle_state
                    ),
                )
                occurred_at = max(
                    observed_wall_clock_unix_ms,
                    locked.task_execution.updated_at_unix_ms,
                )
                event = LedgerEvent.create(
                    event_id=_event_id(
                        request.command_id,
                        EFFECT_START_RECEIPT_EVENT,
                    ),
                    event_type=EFFECT_START_RECEIPT_EVENT,
                    payload=_payload_dict(fact),
                    task_execution_id=execution_id,
                    agent_owner=locked.main_agent.identity.as_ref(),
                    occurred_at_unix_ms=occurred_at,
                    artifact_refs=tuple(artifact_refs),
                )
                remember_domain_payload(
                    event, lineage=EffectStartCommitFact, envelope=None, body=fact,
                )
                return _OwnedLifecycleMutation(
                    task_execution=locked.task_execution.model_copy(
                        update={
                            "ledger_sequence": sequence,
                            "updated_at_unix_ms": occurred_at,
                        }
                    ),
                    main_agent=locked.main_agent.model_copy(
                        update={"updated_at_unix_ms": occurred_at}
                    ),
                    extra_events=(event,),
                    new_generation=locked.generation,
                )

            with self.task_store._task_mutation_session(
                execution_id,
                startup_authority_held=True,
            ):
                current = self._view_from_transactions(
                    execution_id,
                    self.task_store.read_transactions(execution_id),
                )
                result = self._apply_owned_mutation(
                    _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                    execution_id=execution_id,
                    expected_head_sequence=current.head_sequence,
                    expected_head_transaction_sha256=(
                        current.head_transaction_sha256
                    ),
                    expected_generation=current.generation,
                    command_id=request.command_id,
                    operation=f"effect.start.{request.kind}",
                    command_payload=request.model_dump(mode="json"),
                    mutation=receipt,
                    committed_at_unix_ms=observed_wall_clock_unix_ms,
                    _writer_lock_held=True,
                    _startup_target_ref=(
                        _startup_target_ref if _startup_recovery else None
                    ),
                    _startup_source_head_sha256=(
                        _startup_source_head_sha256
                        if _startup_recovery
                        else None
                    ),
                )
            receipts = tuple(
                item
                for item in result.effect_start_receipts
                if item.command_id == request.command_id
            )
            if len(receipts) != 1:
                raise LifecycleConflictError(
                    "effect-start command lacks one canonical protected receipt"
                )
            return receipts[0]

    def _recover_open_effect_authorization_for_startup(
        self,
        authorization: EffectStartAuthorization,
        *,
        queue: object,
    ) -> EffectStartReceipt:
        """Recover one already-durable authorization under B04's phase token."""

        registration = self._effect_start_authorities.get(
            authorization.authority_ref
        )
        if (
            registration is None
            or registration.sink is not queue
            or authorization not in self.read_lifecycle_view(
                authorization.task_execution_id
            ).open_effect_start_authorizations
        ):
            raise LifecycleAuthorizationError(
                "startup effect authorization is stale or bound to another sink"
            )
        return self._start_effect_if_current(
            authorization.request,
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            observed_wall_clock_unix_ms=authorization.trusted_now_unix_ms,
            _startup_recovery=True,
            _startup_target_ref=authorization.authorization_payload_sha256,
            _startup_source_head_sha256=(
                authorization.authorized_head_transaction_sha256
            ),
        )

    def _apply_owned_mutation_outcome(
        self,
        *,
        _capability: object,
        execution_id: str,
        expected_head_sequence: int,
        expected_head_transaction_sha256: str,
        expected_generation: int,
        command_id: str,
        operation: str,
        command_payload,
        mutation: _OwnedMutationBuilder,
        committed_at_unix_ms: int | None = None,
        _writer_lock_held: bool = False,
        _startup_target_ref: str | None = None,
        _startup_source_head_sha256: str | None = None,
    ) -> LifecycleCommandCommitOutcome:
        _assert_not_effect_start_callback_reentry()
        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("internal lifecycle capability is invalid")

        if not command_id or len(command_id) > 192:
            raise ValueError("command_id must contain 1 through 192 characters")
        payload_sha256 = canonical_sha256(command_payload)
        idempotency_key = _command_key(command_id)
        writer_fence = (
            nullcontext()
            if _writer_lock_held
            else _CrossProcessFileLock(self._lock_path(execution_id))
        )
        if _startup_target_ref is not None:
            if _startup_source_head_sha256 is None:
                raise LifecycleAuthorizationError(
                    "startup lifecycle mutation lacks its exact source head"
                )
            startup_fence = self.task_store._startup_recovery_mutation_fence(
                operation="lifecycle.effect.recover",
                target_ref=_startup_target_ref,
                source_head_sha256=_startup_source_head_sha256,
            )
        else:
            startup_fence = self.task_store._startup_runtime_fence()
        with (
            startup_fence,
            writer_fence,
            self.task_store._task_mutation_session(
                execution_id,
                startup_authority_held=True,
            ),
        ):
            transactions = self.task_store.read_transactions(execution_id)
            replay = self._command_receipt_in(
                transactions,
                command_id=command_id,
            )
            if replay is not None:
                transaction, receipt = replay
                if (
                    receipt.operation != operation
                    or receipt.command_payload_sha256 != payload_sha256
                ):
                    raise LifecycleCommandConflictError(
                        "command id is bound to another operation or payload"
                    )
                return LifecycleCommandCommitOutcome(
                    view=self._view_from_transactions(
                        execution_id,
                        transactions[: transaction.sequence],
                    ),
                    receipt=receipt,
                    committed_event_types=tuple(
                        event.event_type for event in transaction.events
                    ),
                    replayed=True,
                )
            mutation_state = self.task_store._task_mutation_session_state(execution_id)
            if idempotency_key in mutation_state.idempotency_transactions:
                raise LifecycleCommandConflictError(
                    "command transaction lacks its canonical receipt"
                )
            view = self._view_from_transactions(execution_id, transactions)
            if (
                view.head_sequence != expected_head_sequence
                or view.head_transaction_sha256 != expected_head_transaction_sha256
                or view.generation != expected_generation
            ):
                raise LifecycleConflictError("lifecycle expected head or generation is stale")
            if view.task_execution.lifecycle_state is TaskLifecycleState.TERMINAL:
                raise LedgerSealedError("terminal TaskExecution rejects lifecycle mutation")

            next_sequence = view.head_sequence + 1
            plan = mutation(view, next_sequence)
            if (
                plan.task_execution.lifecycle_state
                not in _ALLOWED_TRANSITIONS[view.task_execution.lifecycle_state]
            ):
                raise LifecycleConflictError("lifecycle transition is not allowed")
            if plan.new_generation not in {
                view.generation,
                view.generation + 1,
            }:
                raise LifecycleConflictError("lifecycle generation can advance by at most one")
            if (
                plan.task_execution.execution_id != execution_id
                or plan.task_execution.ledger_sequence != next_sequence
                or plan.task_execution.generation != plan.new_generation
                or plan.main_agent.current_generation != plan.new_generation
            ):
                raise LifecycleConflictError("lifecycle mutation snapshot fences are invalid")
            try:
                changes = lifecycle_command_changes(
                    view.task_execution, view.main_agent,
                    plan.task_execution, plan.main_agent,
                )
            except ProjectionError as exc:
                raise LifecycleConflictError("lifecycle mutation changed immutable aggregate facts") from exc
            for event in plan.extra_events:
                if event.task_execution_id != execution_id:
                    raise LifecycleConflictError(
                        "extra lifecycle event belongs to another TaskExecution"
                    )
                if event.agent_owner not in (None, plan.main_agent.identity.as_ref()):
                    raise LifecycleConflictError(
                        "extra lifecycle event has a foreign Agent owner"
                    )
            for session in plan.agent_sessions:
                if session.last_committed_sequence != next_sequence:
                    raise LifecycleConflictError("AgentSession snapshot sequence is invalid")
            merged_sessions = {
                session.session_id: session for session in view.agent_sessions
            }
            merged_sessions.update(
                {session.session_id: session for session in plan.agent_sessions}
            )
            _validate_lifecycle_invariants(
                plan.task_execution,
                plan.main_agent,
                tuple(merged_sessions.values()),
            )

            owner = plan.main_agent.identity.as_ref()
            at = (
                plan.task_execution.updated_at_unix_ms
                if committed_at_unix_ms is None
                else max(
                    committed_at_unix_ms,
                    plan.task_execution.updated_at_unix_ms,
                )
            )
            events: list[LedgerEvent] = list(plan.extra_events)
            receipt = LifecycleCommandReceipt(
                command_id=command_id,
                operation=operation,
                command_payload_sha256=payload_sha256,
                committed_sequence=next_sequence,
                resulting_generation=plan.new_generation,
            )
            fact = LifecycleCommandFact(
                command_id=command_id, operation=operation,
                command_payload_sha256=payload_sha256, **changes,
            )
            events.append(remember_lifecycle_command(
                LedgerEvent.create(
                    event_id=_event_id(command_id, LIFECYCLE_COMMAND_COMMITTED_EVENT),
                    event_type=LIFECYCLE_COMMAND_COMMITTED_EVENT,
                    payload=_payload_dict(fact),
                    task_execution_id=execution_id,
                    agent_owner=owner,
                    occurred_at_unix_ms=at,
                ), fact, view.task_execution, view.main_agent,
                plan.task_execution, plan.main_agent,
            ))
            for session in plan.agent_sessions:
                events.append(
                    LedgerEvent.create(
                        event_id=_event_id(
                            command_id,
                            AGENT_SESSION_SNAPSHOT_EVENT,
                            session.session_id,
                        ),
                        event_type=AGENT_SESSION_SNAPSHOT_EVENT,
                        payload=_payload_dict(session),
                        task_execution_id=execution_id,
                        agent_owner=session.owner.identity.as_ref(),
                        occurred_at_unix_ms=at,
                    )
                )
            if _startup_target_ref is None:
                transaction = self.task_store.commit(
                    execution_id,
                    tuple(events),
                    expected_sequence=view.head_sequence,
                    expected_generation=view.generation,
                    new_generation=plan.new_generation,
                    idempotency_key=idempotency_key,
                    committed_at_unix_ms=at,
                )
            else:
                assert _startup_source_head_sha256 is not None
                transaction = self.task_store._commit_lifecycle_recovery(
                    execution_id,
                    tuple(events),
                    expected_sequence=view.head_sequence,
                    expected_generation=view.generation,
                    new_generation=plan.new_generation,
                    idempotency_key=idempotency_key,
                    committed_at_unix_ms=at,
                    target_ref=_startup_target_ref,
                    source_head_sha256=_startup_source_head_sha256,
                )
            committed_transactions = self.task_store._read_scope_transactions_at_head(
                execution_id,
                head_sequence=transaction.sequence,
                head_transaction_sha256=transaction.transaction_sha256,
                generation=transaction.generation,
            )
            return LifecycleCommandCommitOutcome(
                view=self._view_from_transactions(
                    execution_id,
                    (
                        committed_transactions
                        if committed_transactions is not None
                        else (*transactions, transaction)
                    ),
                ),
                receipt=receipt,
                committed_event_types=tuple(
                    event.event_type for event in transaction.events
                ),
                replayed=False,
            )

    def _apply_owned_mutation(
        self,
        *,
        _capability: object,
        execution_id: str,
        expected_head_sequence: int,
        expected_head_transaction_sha256: str,
        expected_generation: int,
        command_id: str,
        operation: str,
        command_payload,
        mutation: _OwnedMutationBuilder,
        committed_at_unix_ms: int | None = None,
        _writer_lock_held: bool = False,
        _startup_target_ref: str | None = None,
        _startup_source_head_sha256: str | None = None,
    ) -> LifecycleView:
        """Compatibility projection over the canonical typed command outcome."""

        return self._apply_owned_mutation_outcome(
            _capability=_capability,
            execution_id=execution_id,
            expected_head_sequence=expected_head_sequence,
            expected_head_transaction_sha256=expected_head_transaction_sha256,
            expected_generation=expected_generation,
            command_id=command_id,
            operation=operation,
            command_payload=command_payload,
            mutation=mutation,
            committed_at_unix_ms=committed_at_unix_ms,
            _writer_lock_held=_writer_lock_held,
            _startup_target_ref=_startup_target_ref,
            _startup_source_head_sha256=_startup_source_head_sha256,
        ).view

    def _build_cancel_intent_mutation(
        self,
        *,
        current: LifecycleView,
        sequence: int,
        command_id: str,
        reason: str,
        requested_by: str,
        occurred_at_unix_ms: int,
        pre_cancel_events: Callable[[LifecycleView, int], tuple[LedgerEvent, ...]]
        | None = None,
    ) -> _OwnedLifecycleMutation:
        """Build the one canonical cancel transition for all controller paths."""

        if current.task_execution.lifecycle_state is TaskLifecycleState.TERMINAL:
            raise LifecycleConflictError("terminal task cannot be cancelled")
        target_generation = current.generation
        if (
            not current.cancel_intent_recorded
            and current.task_execution.lifecycle_state is TaskLifecycleState.QUEUED
            and target_generation == 0
        ):
            # A cancelled-before-dispatch task still needs one durable
            # generation fence for barriers and FinalLedger recovery, but it
            # never acquires a MainAgent session or execution slot.
            target_generation = 1
        extra_events = (
            pre_cancel_events(current, target_generation)
            if pre_cancel_events is not None
            else ()
        )
        if current.cancel_intent_recorded:
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": occurred_at_unix_ms,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={"updated_at_unix_ms": occurred_at_unix_ms}
                ),
                extra_events=extra_events,
                new_generation=current.generation,
            )
        target_state = TaskLifecycleState.CANCELLING
        target_main_state = AgentLogicalState.CANCELLING
        if current.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING:
            target_state = TaskLifecycleState.FINALIZING
            target_main_state = AgentLogicalState.FINALIZING
        cancel_event = LedgerEvent.create(
            event_id=_event_id(command_id, CANCEL_INTENT_EVENT),
            event_type=CANCEL_INTENT_EVENT,
            payload={"reason": reason, "requested_by": requested_by},
            task_execution_id=current.execution_id,
            agent_owner=current.main_agent.identity.as_ref(),
            occurred_at_unix_ms=occurred_at_unix_ms,
        )
        return _OwnedLifecycleMutation(
            task_execution=current.task_execution.model_copy(
                update={
                    "lifecycle_state": target_state,
                    "generation": target_generation,
                    "open_consultation_request_id": None,
                    "ledger_sequence": sequence,
                    "updated_at_unix_ms": occurred_at_unix_ms,
                }
            ),
            main_agent=current.main_agent.model_copy(
                update={
                    "state": target_main_state,
                    "current_generation": target_generation,
                    "updated_at_unix_ms": occurred_at_unix_ms,
                }
            ),
            extra_events=(*extra_events, cancel_event),
            new_generation=target_generation,
        )

    def request_cancel_outcome(
        self,
        execution_id: str,
        *,
        command_id: str,
        reason: str,
        requested_by: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleCommandCommitOutcome:
        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            return self._build_cancel_intent_mutation(
                current=current,
                sequence=sequence,
                command_id=command_id,
                reason=reason,
                requested_by=requested_by,
                occurred_at_unix_ms=occurred_at_unix_ms,
            )

        # Cancellation competes with ordinary provider, budget and lease
        # commits. Read the current head under the same writer fence used for
        # the mutation so a valid caller cancel cannot be lost to a stale-head
        # race between those two operations.
        with (
            self.task_store._startup_runtime_fence(),
            _CrossProcessFileLock(self._lock_path(execution_id)),
        ):
            view = self.read_lifecycle_view(execution_id)
            outcome = self._apply_owned_mutation_outcome(
                _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                execution_id=execution_id,
                expected_head_sequence=view.head_sequence,
                expected_head_transaction_sha256=view.head_transaction_sha256,
                expected_generation=view.generation,
                command_id=command_id,
                operation="lifecycle.cancel",
                command_payload={
                    "reason": reason,
                    "requested_by": requested_by,
                },
                mutation=build,
                committed_at_unix_ms=occurred_at_unix_ms,
                _writer_lock_held=True,
            )
        self._notify_lifecycle_change(outcome.view)
        return outcome

    def request_cancel(
        self,
        execution_id: str,
        *,
        command_id: str,
        reason: str,
        requested_by: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView:
        """Compatibility view over the canonical cancellation command outcome."""

        return self.request_cancel_outcome(
            execution_id,
            command_id=command_id,
            reason=reason,
            requested_by=requested_by,
            occurred_at_unix_ms=occurred_at_unix_ms,
        ).view

    def _abort_previous_task_for_startup(
        self,
        execution_id: str,
        *,
        source_head_sha256: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView:
        """Fence old business work without discarding its accounting obligations."""

        with (
            self.task_store._startup_recovery_mutation_fence(
                operation="lifecycle.effect.recover",
                target_ref=execution_id,
                source_head_sha256=source_head_sha256,
            ),
            _CrossProcessFileLock(self._lock_path(execution_id)),
        ):
            if self.task_store._startup_authority_snapshot(execution_id)[0] != source_head_sha256:
                raise LifecycleConflictError("startup abort source head changed")
            current = self.read_lifecycle_view(execution_id)
            if current.cancel_intent_recorded or current.task_execution.lifecycle_state in {
                TaskLifecycleState.FINALIZING,
                TaskLifecycleState.TERMINAL,
            }:
                return current
            command_id = f"startup-abort-{execution_id}"
            reason = "The previous process ended. This one-shot task will not be resumed."
            requester = "workbench:v2:startup:restart_aborted"

            def build(view: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
                return self._build_cancel_intent_mutation(
                    current=view,
                    sequence=sequence,
                    command_id=command_id,
                    reason=reason,
                    requested_by=requester,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                )

            return self._apply_owned_mutation_outcome(
                _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                execution_id=execution_id,
                expected_head_sequence=current.head_sequence,
                expected_head_transaction_sha256=current.head_transaction_sha256,
                expected_generation=current.generation,
                command_id=command_id,
                operation="lifecycle.cancel",
                command_payload={"reason": reason, "requested_by": requester},
                mutation=build,
                committed_at_unix_ms=occurred_at_unix_ms,
                _writer_lock_held=True,
                _startup_target_ref=execution_id,
                _startup_source_head_sha256=source_head_sha256,
            ).view

    def _activate_administrative_b06_fuse(
        self,
        *,
        _capability: object,
        request: object,
        verifier: object,
        authority_ref: str,
    ) -> tuple[LifecycleView, bool, bool]:
        """Atomically commit a controller B06 fuse and the canonical cancel.

        This is intentionally an internal B06-to-B04 bridge.  The public
        controller surface calls BudgetGovernor, which owns request validation
        and result projection; no second cancel operation may follow.
        """

        if _capability is not _B06_ADMINISTRATIVE_FUSE_CAPABILITY:
            raise LifecycleAuthorizationError(
                "administrative B06 fuse capability is invalid"
            )
        from .budget import (
            AdministrativeFuseRequest,
            B06DomainVerifier,
        )

        if (
            type(request) is not AdministrativeFuseRequest
            or type(verifier) is not B06DomainVerifier
        ):
            raise LifecycleAuthorizationError(
                "administrative B06 fuse authority is foreign or incomplete"
            )
        verifier_reader = verifier._reader
        if (
            verifier._authority_ref != authority_ref
            or self._domain_mutation_verifiers.get(authority_ref) is not verifier
            or (
                verifier_reader is not self
                and getattr(verifier_reader, "target", None) is not self
            )
        ):
            raise LifecycleAuthorizationError(
                "administrative B06 fuse authority is foreign or incomplete"
            )
        view = self.read_lifecycle_view(request.execution_id)
        fresh_commit = False
        emitted_fuse = False

        def b06_events(
            current: LifecycleView,
            resulting_generation: int,
        ) -> tuple[LedgerEvent, ...]:
            nonlocal emitted_fuse
            fuse, fact = verifier.prepare_administrative_fuse(
                request=request,
                view=current,
                resulting_generation=resulting_generation,
            )
            del fuse
            if fact is None:
                return ()
            if type(fact) is not DomainMutationFact:
                raise LifecycleAuthorizationError(
                    "administrative B06 verifier returned a foreign fact"
                )
            emitted_fuse = True
            return (
                _domain_fact_event(
                    fact,
                    event_id=_event_id(request.command_id, fact.event_type, "0"),
                    task_execution_id=current.execution_id,
                    agent_owner=current.main_agent.identity.as_ref(),
                    occurred_at_unix_ms=request.occurred_at_unix_ms,
                ),
            )

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            nonlocal fresh_commit
            fresh_commit = True
            return self._build_cancel_intent_mutation(
                current=current,
                sequence=sequence,
                command_id=request.command_id,
                reason=request.reason,
                requested_by=request.requested_by,
                occurred_at_unix_ms=request.occurred_at_unix_ms,
                pre_cancel_events=b06_events,
            )

        result = self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=request.execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=request.command_id,
            operation="lifecycle.administrative-fuse",
            command_payload=request.semantic_payload,
            mutation=build,
            committed_at_unix_ms=request.occurred_at_unix_ms,
        )
        self._notify_lifecycle_change(result)
        return result, fresh_commit, emitted_fuse

    def _enter_waiting_under_lease_fence(
        self,
        request: ConsultationRequest,
        *,
        _capability: object,
        command_id: str,
        obligation_authority_ref: str,
        expected_head_transaction_sha256: str,
        lease_fence: SessionLeaseFence,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int,
    ) -> LifecycleView:
        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("internal lifecycle capability is invalid")
        execution_id = request.task_execution_id
        if lease_fence.task_execution_id != execution_id:
            raise LifecycleConflictError("consultation lease task conflicts")

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            self._validate_session_lease_fence(
                current,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
                observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
            )
            request.validate_for_open(task_execution=current.task_execution)
            if (
                request.created_at_unix_ms > observed_wall_clock_unix_ms
                or observed_wall_clock_unix_ms
                >= request.deadline_policy.reply_deadline_unix_ms
            ):
                raise LifecycleConflictError(
                    "consultation request is future-dated or already expired"
                )
            if current.task_execution.lifecycle_state is TaskLifecycleState.WAITING_FOR_BEICHEN:
                if current.open_consultation != request:
                    raise LifecycleConflictError("consultation replay conflicts")
                raise LifecycleConflictError("consultation was already opened")
            session = current.current_session
            assert session is not None
            verifier = self._consultation_obligation_verifiers.get(
                obligation_authority_ref
            )
            if verifier is None:
                raise LifecycleAuthorizationError(
                    "consultation obligation authority has no registered verifier"
                )
            obligation = verifier(request, current)
            if (
                obligation is None
                or obligation.source_authority != obligation_authority_ref
                or obligation.request_id != request.request_id
                or obligation.task_execution_id != execution_id
                or obligation.generation != current.generation
                or obligation.observed_at_unix_ms
                < current.task_execution.updated_at_unix_ms
                or obligation.observed_at_unix_ms > request.created_at_unix_ms
            ):
                raise LifecycleAuthorizationError(
                    "consultation obligation evidence is missing or conflicts"
                )
            released = session.model_copy(
                update={
                    "state": AgentSessionState.RELEASED,
                    "last_committed_sequence": sequence,
                    "ended_at_unix_ms": request.created_at_unix_ms,
                }
            )
            event = LedgerEvent.create(
                event_id=_event_id(command_id, CONSULTATION_OPENED_EVENT),
                event_type=CONSULTATION_OPENED_EVENT,
                payload=_payload_dict(request),
                task_execution_id=execution_id,
                agent_owner=current.main_agent.identity.as_ref(),
                occurred_at_unix_ms=request.created_at_unix_ms,
            )
            obligation_event = LedgerEvent.create(
                event_id=_event_id(
                    command_id,
                    CONSULTATION_OBLIGATION_EVIDENCE_EVENT,
                ),
                event_type=CONSULTATION_OBLIGATION_EVIDENCE_EVENT,
                payload=_payload_dict(obligation),
                task_execution_id=execution_id,
                agent_owner=current.main_agent.identity.as_ref(),
                occurred_at_unix_ms=obligation.observed_at_unix_ms,
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "lifecycle_state": TaskLifecycleState.WAITING_FOR_BEICHEN,
                        "open_consultation_request_id": request.request_id,
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": request.created_at_unix_ms,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={
                        "state": AgentLogicalState.WAITING,
                        "current_session_id": None,
                        "updated_at_unix_ms": request.created_at_unix_ms,
                    }
                ),
                agent_sessions=(released,),
                extra_events=(event, obligation_event),
                new_generation=current.generation,
            )

        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=lease_fence.ledger_sequence,
            expected_head_transaction_sha256=expected_head_transaction_sha256,
            expected_generation=lease_fence.generation,
            command_id=command_id,
            operation="lifecycle.enter_waiting",
            command_payload={
                "request": request.model_dump(mode="json"),
                "obligation_authority_ref": obligation_authority_ref,
                "lease_fence": lease_fence.model_dump(mode="json"),
                "lease_owner_ref": lease_owner_ref,
            },
            mutation=build,
            committed_at_unix_ms=request.created_at_unix_ms,
        )

    def _requeue_from_verified_reply(
        self,
        reply: ConsultationReply,
        *,
        _capability: object,
        command_id: str,
        observed_wall_clock_unix_ms: int,
    ) -> LifecycleView:
        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("internal lifecycle capability is invalid")
        execution_id = reply.task_execution_id
        view = self.read_lifecycle_view(execution_id)

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            request = current.open_consultation
            if request is None:
                raise LifecycleConflictError("task has no open consultation")
            reply.validate_for_apply(request=request, task_execution=current.task_execution)
            if (
                observed_wall_clock_unix_ms
                > request.deadline_policy.reply_deadline_unix_ms
                or reply.replied_at_unix_ms > observed_wall_clock_unix_ms
            ):
                raise LifecycleConflictError(
                    "trusted reply receipt time is outside the consultation deadline"
                )
            verifier = self._consultation_reply_verifier
            if verifier is None:
                raise LifecycleAuthorizationError(
                    "Beichen consultation reply has no registered verifier"
                )
            if not verifier(reply, request, current):
                raise LifecycleAuthorizationError(
                    "Beichen consultation reply verifier rejected reply"
                )
            event = LedgerEvent.create(
                event_id=_event_id(command_id, CONSULTATION_REPLIED_EVENT),
                event_type=CONSULTATION_REPLIED_EVENT,
                payload=_payload_dict(reply),
                task_execution_id=execution_id,
                agent_owner=current.main_agent.identity.as_ref(),
                occurred_at_unix_ms=observed_wall_clock_unix_ms,
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "lifecycle_state": TaskLifecycleState.QUEUED,
                        "open_consultation_request_id": None,
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": observed_wall_clock_unix_ms,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={
                        "state": AgentLogicalState.READY,
                        "current_session_id": None,
                        "updated_at_unix_ms": observed_wall_clock_unix_ms,
                    }
                ),
                extra_events=(event,),
                new_generation=current.generation,
            )

        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command_id,
            operation="lifecycle.requeue_reply",
            command_payload=reply,
            mutation=build,
            committed_at_unix_ms=observed_wall_clock_unix_ms,
        )

    def _expire_consultation_under_trusted_clock(
        self,
        *,
        _capability: object,
        execution_id: str,
        request_id: str,
        generation: int,
        command_id: str,
        observed_wall_clock_unix_ms: int,
    ) -> LifecycleView:
        if _capability is not _LIFECYCLE_INTERNAL_CAPABILITY:
            raise LifecycleAuthorizationError("internal lifecycle capability is invalid")
        view = self.read_lifecycle_view(execution_id)

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            request = current.open_consultation
            if (
                current.task_execution.lifecycle_state
                is not TaskLifecycleState.WAITING_FOR_BEICHEN
                or request is None
                or request.request_id != request_id
                or request.task_execution_id != execution_id
                or current.generation != generation
                or request.generation_fence != generation
            ):
                raise LifecycleConflictError(
                    "consultation timeout request or generation fence changed"
                )
            deadline = request.deadline_policy.reply_deadline_unix_ms
            if observed_wall_clock_unix_ms < deadline:
                raise LifecycleConflictError("consultation deadline has not elapsed")
            timeout = ConsultationTimeoutResolution(
                request_id=request_id,
                task_execution_id=execution_id,
                generation=generation,
                deadline_unix_ms=deadline,
                resolved_at_unix_ms=observed_wall_clock_unix_ms,
                on_timeout=request.deadline_policy.on_timeout,
                resolution_summary=request.deadline_policy.default_resolution_summary,
            )
            timeout_event = LedgerEvent.create(
                event_id=_event_id(command_id, CONSULTATION_EXPIRED_EVENT),
                event_type=CONSULTATION_EXPIRED_EVENT,
                payload=_payload_dict(timeout),
                task_execution_id=execution_id,
                agent_owner=current.main_agent.identity.as_ref(),
                occurred_at_unix_ms=observed_wall_clock_unix_ms,
            )
            if request.deadline_policy.on_timeout == "block_with_evidence":
                task_state = TaskLifecycleState.QUEUED
                main_state = AgentLogicalState.READY
                events = (timeout_event,)
            else:
                task_state = TaskLifecycleState.CANCELLING
                main_state = AgentLogicalState.CANCELLING
                cancel_event = LedgerEvent.create(
                    event_id=_event_id(command_id, CANCEL_INTENT_EVENT),
                    event_type=CANCEL_INTENT_EVENT,
                    payload={
                        "reason": "Beichen consultation deadline expired.",
                        "requested_by": "lifecycle.consultation_deadline",
                    },
                    task_execution_id=execution_id,
                    agent_owner=current.main_agent.identity.as_ref(),
                    occurred_at_unix_ms=observed_wall_clock_unix_ms,
                )
                events = (cancel_event, timeout_event)
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "lifecycle_state": task_state,
                        "open_consultation_request_id": None,
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": observed_wall_clock_unix_ms,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={
                        "state": main_state,
                        "current_session_id": None,
                        "updated_at_unix_ms": observed_wall_clock_unix_ms,
                    }
                ),
                extra_events=events,
                new_generation=current.generation,
            )

        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command_id,
            operation="lifecycle.consultation_expire",
            command_payload={
                "execution_id": execution_id,
                "request_id": request_id,
                "generation": generation,
            },
            mutation=build,
            committed_at_unix_ms=observed_wall_clock_unix_ms,
        )

    def record_barrier_evidence(
        self,
        evidence: BarrierDomainEvidence,
        *,
        command_id: str,
    ) -> LifecycleView:
        view = self.read_lifecycle_view(evidence.task_execution_id)

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            verifier = self._barrier_evidence_verifiers.get(evidence.domain)
            if verifier is None:
                raise LifecycleAuthorizationError(
                    f"{evidence.domain} barrier authority has no registered verifier"
                )
            if evidence.generation != current.generation:
                raise LifecycleConflictError("barrier evidence generation is stale")
            if not verifier(evidence, current):
                raise LifecycleAuthorizationError("barrier evidence verifier rejected evidence")
            event = LedgerEvent.create(
                event_id=_event_id(command_id, BARRIER_EVIDENCE_EVENT, evidence.domain),
                event_type=BARRIER_EVIDENCE_EVENT,
                payload=_payload_dict(evidence),
                task_execution_id=evidence.task_execution_id,
                agent_owner=current.main_agent.identity.as_ref(),
                occurred_at_unix_ms=evidence.observed_at_unix_ms,
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": evidence.observed_at_unix_ms,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={"updated_at_unix_ms": evidence.observed_at_unix_ms}
                ),
                extra_events=(event,),
                new_generation=current.generation,
            )

        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=evidence.task_execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command_id,
            operation=f"lifecycle.barrier.{evidence.domain}",
            command_payload=evidence,
            mutation=build,
            committed_at_unix_ms=evidence.observed_at_unix_ms,
        )

    def record_barrier_evidence_batch(
        self,
        evidence: tuple[BarrierDomainEvidence, ...],
        *,
        command_id: str,
    ) -> LifecycleView:
        """Commit independent domain snapshots under one lifecycle CAS."""

        if not evidence:
            raise ValueError("barrier evidence batch cannot be empty")
        execution_ids = {item.task_execution_id for item in evidence}
        domains = [item.domain for item in evidence]
        if len(execution_ids) != 1 or len(set(domains)) != len(domains):
            raise ValueError("barrier evidence batch must target one Task and unique domains")
        execution_id = next(iter(execution_ids))
        ordered = tuple(sorted(evidence, key=lambda item: item.domain))
        view = self.read_lifecycle_view(execution_id)

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            events: list[LedgerEvent] = []
            for item in ordered:
                verifier = self._barrier_evidence_verifiers.get(item.domain)
                if verifier is None:
                    raise LifecycleAuthorizationError(
                        f"{item.domain} barrier authority has no registered verifier"
                    )
                if item.generation != current.generation:
                    raise LifecycleConflictError("barrier evidence generation is stale")
                if not verifier(item, current):
                    raise LifecycleAuthorizationError(
                        f"{item.domain} barrier evidence verifier rejected evidence"
                    )
                events.append(
                    LedgerEvent.create(
                        event_id=_event_id(
                            command_id,
                            BARRIER_EVIDENCE_EVENT,
                            item.domain,
                        ),
                        event_type=BARRIER_EVIDENCE_EVENT,
                        payload=_payload_dict(item),
                        task_execution_id=execution_id,
                        agent_owner=current.main_agent.identity.as_ref(),
                        occurred_at_unix_ms=item.observed_at_unix_ms,
                    )
                )
            occurred_at = max(item.observed_at_unix_ms for item in ordered)
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": occurred_at,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={"updated_at_unix_ms": occurred_at}
                ),
                extra_events=tuple(events),
                new_generation=current.generation,
            )

        occurred_at = max(item.observed_at_unix_ms for item in ordered)
        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command_id,
            operation="lifecycle.barrier.batch",
            command_payload=[item.model_dump(mode="json") for item in ordered],
            mutation=build,
            committed_at_unix_ms=occurred_at,
        )

    def assert_finalization_allowed(
        self,
        execution_id: str,
        *,
        allow_unclosed_children: bool = False,
    ) -> LifecycleView:
        view = self.read_lifecycle_view(execution_id)
        try:
            self._assert_finalization_view_with_fresh_evidence(
                view,
                allow_unclosed_children=allow_unclosed_children,
            )
        except FinalizationBlockedError as error:
            try:
                setattr(
                    error,
                    "_workbench_diagnostic_head_sequence",
                    view.head_sequence,
                )
                setattr(
                    error,
                    "_workbench_diagnostic_head_transaction_sha256",
                    view.head_transaction_sha256,
                )
            except Exception:
                pass
            raise
        return view

    def _assert_finalization_view_with_fresh_evidence(
        self,
        view: LifecycleView,
        *,
        allow_unclosed_children: bool = False,
    ) -> None:
        self._assert_finalization_view(
            view,
            allow_unclosed_children=allow_unclosed_children,
        )
        by_domain = {item.domain: item for item in view.barrier_evidence}
        for domain in BARRIER_DOMAINS:
            evidence = by_domain[domain]
            verifier = self._barrier_evidence_verifiers.get(domain)
            if verifier is None:
                raise FinalizationBlockedError(
                    f"{domain} barrier has no production freshness verifier"
                )
            try:
                fresh = verifier(evidence, view)
            except Exception as exc:
                raise FinalizationBlockedError(
                    f"{domain} barrier freshness verification failed"
                ) from exc
            if not fresh:
                raise FinalizationBlockedError(
                    f"{domain} barrier evidence is stale at the source head"
                )

    @staticmethod
    def _unclosed_child_assignment_ids(view: LifecycleView) -> tuple[str, ...]:
        terminal = {
            ChildWorkDisposition.COMPLETED,
            ChildWorkDisposition.FAILED,
            ChildWorkDisposition.CANCELLED,
            ChildWorkDisposition.LOST,
        }
        return tuple(
            sorted(
                assignment.assignment_id
                for assignment in view.child_assignments
                if (
                    assignment.work_disposition not in terminal
                    or assignment.resource_state is not ChildResourceState.RELEASED
                    or assignment.child_name_lease.state is not NameLeaseState.RELEASED
                    or assignment.child_result_record_id is None
                )
            )
        )

    @classmethod
    def _assert_finalization_view(
        cls,
        view: LifecycleView,
        *,
        allow_unclosed_children: bool = False,
    ) -> None:
        if view.open_effect_start_authorizations:
            raise FinalizationBlockedError(
                "open effect-start authorization blocks finalization"
            )
        if view.open_consultation is not None:
            raise FinalizationBlockedError("open consultation blocks finalization")
        unclosed = cls._unclosed_child_assignment_ids(view)
        if unclosed and not allow_unclosed_children:
            raise FinalizationBlockedError(
                "Child settlement obligations block finalization: "
                + ", ".join(unclosed)
            )
        if allow_unclosed_children:
            unclosed_set = set(unclosed)
            published_prefixes = tuple(
                f"{item.assignment_id}-" for item in view.child_assignments
            )
            for assignment in view.child_assignments:
                if assignment.assignment_id not in unclosed_set:
                    continue
                if assignment.work_disposition is ChildWorkDisposition.STARTING:
                    raise FinalizationBlockedError(
                        "an undispatched Child cannot be detached at Main completion: "
                        + assignment.assignment_id
                    )
                if assignment.work_disposition in {
                    ChildWorkDisposition.RUNNING,
                    ChildWorkDisposition.REPORTING,
                } and (
                    assignment.resource_state not in {
                        ChildResourceState.LEASED,
                        ChildResourceState.RELEASING,
                    }
                    or assignment.current_session_id is None
                    or assignment.current_generation < 1
                ):
                    raise FinalizationBlockedError(
                        "detached Child lacks an exact live runtime fence: "
                        + assignment.assignment_id
                    )
        by_domain = {item.domain: item for item in view.barrier_evidence}
        for domain in BARRIER_DOMAINS:
            evidence = by_domain.get(domain)
            if domain == "child" and allow_unclosed_children:
                if evidence is None or evidence.generation != view.generation:
                    raise FinalizationBlockedError(
                        "child obligations lack durable evidence"
                    )
                if any(
                    not any(ref.startswith(prefix) for prefix in published_prefixes)
                    for ref in evidence.open_obligation_refs
                ):
                    raise FinalizationBlockedError(
                        "child barrier contains an obligation outside published assignments"
                    )
                if unclosed and not evidence.open_obligation_refs:
                    raise FinalizationBlockedError(
                        "child barrier and detached assignment ledger disagree"
                    )
                continue
            if (
                evidence is None
                or evidence.generation != view.generation
                or not evidence.closed
                or evidence.open_obligation_refs
            ):
                raise FinalizationBlockedError(
                    f"{domain} obligations lack closed durable evidence"
                )

    def record_controller_terminal_closure(
        self,
        execution_id: str,
        *,
        disposition: TerminalDisposition,
        reason_code: str,
        reason: str,
        plan_revision_id: str | None,
        plan_sha256: str | None,
        open_step_ids: tuple[str, ...] = (),
        cause_refs: tuple[str, ...] = (),
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView:
        if disposition is TerminalDisposition.COMPLETED:
            raise ValueError("controller closure cannot claim successful completion")
        view = self.read_lifecycle_view(execution_id)
        existing = view.controller_terminal_closure
        if existing is not None:
            requested = {
                "disposition": disposition,
                "reason_code": reason_code,
                "reason": reason,
                "plan_revision_id": plan_revision_id,
                "plan_sha256": plan_sha256,
                "open_step_ids": open_step_ids,
                "cause_refs": cause_refs,
            }
            if any(getattr(existing, key) != value for key, value in requested.items()):
                raise LifecycleCommandConflictError(
                    "controller terminal closure is already bound to another reason"
                )
            return view

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            if (
                current.task_execution.lifecycle_state
                is not TaskLifecycleState.CANCELLING
                or not current.cancel_intent_recorded
            ):
                raise LifecycleConflictError(
                    "controller terminal closure requires durable cancellation"
                )
            if current.controller_terminal_closure is not None:
                raise LifecycleConflictError(
                    "controller terminal closure was committed concurrently"
                )
            self._assert_finalization_view_with_fresh_evidence(current)
            at = max(
                occurred_at_unix_ms,
                current.task_execution.updated_at_unix_ms,
            )
            values = {
                "schema_version": LIFECYCLE_SCHEMA_VERSION,
                "task_execution_id": execution_id,
                "generation": current.generation,
                "disposition": disposition,
                "reason_code": reason_code,
                "reason": reason,
                "plan_revision_id": plan_revision_id,
                "plan_sha256": plan_sha256,
                "open_step_ids": open_step_ids,
                "cause_refs": cause_refs,
                "occurred_at_unix_ms": at,
            }
            closure = ControllerTerminalClosure(
                **values,
                closure_sha256=canonical_sha256(
                    {
                        **values,
                        "disposition": disposition.value,
                        "open_step_ids": list(open_step_ids),
                        "cause_refs": list(cause_refs),
                    }
                ),
            )
            event = LedgerEvent.create(
                event_id=_event_id(command_id, CONTROLLER_TERMINAL_CLOSURE_EVENT),
                event_type=CONTROLLER_TERMINAL_CLOSURE_EVENT,
                payload=closure.model_dump(mode="json"),
                task_execution_id=execution_id,
                agent_owner=current.main_agent.identity.as_ref(),
                occurred_at_unix_ms=at,
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": at,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={"updated_at_unix_ms": at}
                ),
                extra_events=(event,),
                new_generation=current.generation,
            )

        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command_id,
            operation="lifecycle.controller_terminal_closure",
            command_payload={
                "disposition": disposition.value,
                "reason_code": reason_code,
                "reason": reason,
                "plan_revision_id": plan_revision_id,
                "plan_sha256": plan_sha256,
                "open_step_ids": list(open_step_ids),
                "cause_refs": list(cause_refs),
                "occurred_at_unix_ms": occurred_at_unix_ms,
            },
            mutation=build,
            committed_at_unix_ms=occurred_at_unix_ms,
        )

    def enter_finalizing(
        self,
        execution_id: str,
        *,
        command_id: str,
        occurred_at_unix_ms: int,
        allow_unclosed_children: bool = False,
    ) -> LifecycleView:
        view = self.read_lifecycle_view(execution_id)

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            # This runs while the same lifecycle writer lock protects the CAS
            # below, so no child intent can land between freshness validation
            # and the transition to FINALIZING.
            self._assert_finalization_view_with_fresh_evidence(
                current,
                allow_unclosed_children=allow_unclosed_children,
            )
            if current.task_execution.lifecycle_state not in {
                TaskLifecycleState.ACTIVE,
                TaskLifecycleState.CANCELLING,
            }:
                raise LifecycleConflictError(
                    "finalizing requires active or cancelling lifecycle state"
                )
            if (
                current.task_execution.lifecycle_state
                is TaskLifecycleState.CANCELLING
                and current.controller_terminal_closure is None
            ):
                raise FinalizationBlockedError(
                    "cancelling finalization lacks a controller terminal closure"
                )
            evidence_digest = canonical_sha256(
                [item.model_dump(mode="json") for item in current.barrier_evidence]
            )
            event = LedgerEvent.create(
                event_id=_event_id(command_id, FINALIZATION_GUARD_EVENT),
                event_type=FINALIZATION_GUARD_EVENT,
                payload={
                    "generation": current.generation,
                    "barrier_evidence_sha256": evidence_digest,
                    "allow_unclosed_children": allow_unclosed_children,
                },
                task_execution_id=execution_id,
                agent_owner=current.main_agent.identity.as_ref(),
                occurred_at_unix_ms=occurred_at_unix_ms,
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "lifecycle_state": TaskLifecycleState.FINALIZING,
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": occurred_at_unix_ms,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={
                        "state": AgentLogicalState.FINALIZING,
                        "updated_at_unix_ms": occurred_at_unix_ms,
                    }
                ),
                extra_events=(event,),
                new_generation=current.generation,
            )

        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command_id,
            operation="lifecycle.enter_finalizing",
            command_payload={
                "occurred_at_unix_ms": occurred_at_unix_ms,
                "allow_unclosed_children": allow_unclosed_children,
            },
            mutation=build,
            committed_at_unix_ms=occurred_at_unix_ms,
        )

    def commit_terminal_from_final_candidate(
        self,
        execution_id: str,
        *,
        final_store,
        candidate_id: str,
        command_id: str,
        _startup_source_head_sha256: str | None = None,
    ) -> LifecycleView:
        """Commit the sole terminal transition from an immutable durable candidate."""

        from .store.final_records import FinalLedgerStore

        if type(final_store) is not FinalLedgerStore:
            raise LifecycleAuthorizationError(
                "terminal transition requires the canonical FinalLedgerStore"
            )
        if final_store.data_root != self.task_store.data_root:
            raise LifecycleAuthorizationError(
                "terminal candidate belongs to another canonical data root"
            )
        candidate = final_store.load_final_candidate(
            execution_id=execution_id,
            candidate_id=candidate_id,
        )
        if candidate is None:
            raise FinalizationBlockedError(
                "terminal transition lacks a durable FinalLedger candidate"
            )
        if candidate.terminal_command_id != command_id:
            raise LifecycleCommandConflictError(
                "terminal command is not bound to the durable candidate"
            )
        record = candidate.record
        view = self.read_lifecycle_view(execution_id)

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            final_store.assert_candidate_authorizes_terminal(
                candidate=candidate,
                lifecycle_view=current,
            )
            if current.task_execution.lifecycle_state is not TaskLifecycleState.FINALIZING:
                raise LifecycleConflictError(
                    "terminal transition requires FINALIZING TaskExecution"
                )
            guard = current.finalization_guard
            if guard is None:
                raise FinalizationBlockedError(
                    "terminal transition lacks its durable finalization guard"
                )
            if (
                guard.generation != current.generation
                or guard.committed_sequence
                != record.finalization_barrier_sequence
                or guard.occurred_at_unix_ms
                != record.finalization_barrier_at_unix_ms
            ):
                raise FinalizationBlockedError(
                    "terminal candidate does not bind the durable finalization guard"
                )
            at = record.finalized_at_unix_ms
            if at < current.task_execution.updated_at_unix_ms:
                raise LifecycleConflictError(
                    "terminal candidate timestamp predates the canonical task head"
                )
            released_sessions = tuple(
                session.model_copy(
                    update={
                        "state": AgentSessionState.RELEASED,
                        "last_committed_sequence": sequence,
                        "ended_at_unix_ms": at,
                    }
                )
                for session in current.agent_sessions
                if session.state
                in {
                    AgentSessionState.LEASED,
                    AgentSessionState.RUNNING,
                    AgentSessionState.RELEASING,
                }
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "lifecycle_state": TaskLifecycleState.TERMINAL,
                        "terminal_disposition": record.terminal_disposition,
                        "final_ledger_record_id": record.final_record_id,
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": at,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={
                        "state": AgentLogicalState.TERMINAL,
                        "current_session_id": None,
                        "updated_at_unix_ms": at,
                    }
                ),
                agent_sessions=released_sessions,
                new_generation=current.generation,
            )

        return self._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command_id,
            operation="lifecycle.commit_terminal",
            command_payload={
                "candidate_id": candidate.candidate_id,
                "candidate_sha256": candidate.candidate_sha256,
                "final_record_id": record.final_record_id,
            },
            mutation=build,
            committed_at_unix_ms=record.finalized_at_unix_ms,
            _startup_target_ref=(
                candidate.candidate_id
                if _startup_source_head_sha256 is not None
                else None
            ),
            _startup_source_head_sha256=_startup_source_head_sha256,
        )


def read_lifecycle_view(
    task_store: TaskExecutionStore,
    execution_id: str,
) -> LifecycleView:
    return LifecycleController(task_store).read_lifecycle_view(execution_id)


__all__ = [
    "BARRIER_DOMAINS",
    "BARRIER_EVIDENCE_EVENT",
    "CHILD_CONTROLLER_AUTHORITY_REF",
    "COMMAND_RECEIPT_EVENT",
    "BarrierDomainEvidence",
    "BarrierEvidenceVerifier",
    "CANCEL_INTENT_EVENT",
    "CONSULTATION_OPENED_EVENT",
    "CONSULTATION_OBLIGATION_EVIDENCE_EVENT",
    "CONSULTATION_REPLIED_EVENT",
    "CONSULTATION_EXPIRED_EVENT",
    "CONTROLLER_TERMINAL_CLOSURE_EVENT",
    "ControllerTerminalClosure",
    "FINALIZATION_GUARD_EVENT",
    "DomainMutationFact",
    "DomainMutationVerifier",
    "DomainEventFoldResult",
    "DomainEventRecord",
    "DomainEventView",
    "EFFECT_START_AUTHORIZED_EVENT",
    "EFFECT_START_RECEIPT_EVENT",
    "EffectLeaseFence",
    "EffectStartAuthorization",
    "EffectStartAuthorizationFact",
    "EffectStartAuthorityRegistration",
    "EffectStartClaimRequest",
    "EffectStartCommitFact",
    "EffectStartConflictError",
    "EffectStartFencePort",
    "EffectStartIntentVerifier",
    "EffectStartKind",
    "EffectStartReceipt",
    "EffectStartRequest",
    "EffectStartSink",
    "EffectStartSinkClaim",
    "EffectStartVerificationContext",
    "ProviderEffectStartRequest",
    "ToolEffectStartRequest",
    "ConsultationDeliveryEffectStartRequest",
    "FinalizationBlockedError",
    "FinalizationGuardEvidence",
    "LifecycleAuthorizationError",
    "LifecycleCommandConflictError",
    "LifecycleCommandCommitOutcome",
    "LifecycleConflictError",
    "LifecycleController",
    "LifecycleError",
    "LifecycleCommandReceipt",
    "LifecycleQueueNotifier",
    "LifecycleView",
    "PerTaskMutationProposal",
    "ConsultationObligationEvidence",
    "ConsultationObligationEvidenceVerifier",
    "ConsultationReplyVerifier",
    "ConsultationTimeoutResolution",
    "SLOT_OCCUPYING_STATES",
    "read_lifecycle_view",
]
