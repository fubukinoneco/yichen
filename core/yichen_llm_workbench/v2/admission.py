from __future__ import annotations

import hashlib
import os
import re
import threading
import time
import traceback
from collections.abc import Callable, Iterable, Iterator, Mapping
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Literal, Protocol

from pydantic import Field, field_validator, model_validator

from .config import (
    ChildModelSelectionPolicy,
    ConfigError,
    RoleModelDefaults,
    SETTING_EFFECTS,
    SettingEffectCategory,
    WorkbenchV2Settings,
    materialize_compression_target_tokens,
)
from .contracts import (
    AgentLogicalState,
    ErrorEnvelope,
    FinalLedgerRecord,
    MainAgent,
    TaskExecution,
    TaskLifecycleState,
    TaskOriginEnvelope,
    TaskPhase,
    TaskSubmitDisposition,
    TaskSubmitRequest,
    TaskSubmitResponse,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN, TitleSourcePolicySnapshot
from .lifecycle import (
    _CrossProcessFileLock,
    _atomic_write_json,
    _canonical_root,
    _read_json_object,
)
from .leases import MainSessionLeaseManager
from .name_catalog import NameCatalog, NamePool
from .scheduler import DurableMainScheduler
from .store import (
    MAIN_AGENT_SNAPSHOT_EVENT,
    TASK_SNAPSHOT_EVENT,
    FinalLedgerStore,
    IdentityAllocator,
    IdentityReservation,
    LedgerConflictError,
    LedgerEvent,
    LedgerSealedError,
    NamePoolExhaustedError,
    StoreError,
    TaskExecutionStore,
    TaskIdentityPublicationEvidence,
)
from .store.store import _StartupAuthorityGate, _StartupMutationGrant


ADMISSION_SCHEMA_VERSION: Literal["2.0"] = "2.0"
POOL_EXHAUSTION_RETRY_DELAY_MS = 5_000


class AdmissionError(RuntimeError):
    code = "llm.workbench.v2.admission_error"


class AdmissionAuthenticationError(AdmissionError):
    code = "llm.workbench.v2.admission_authentication_failed"


class AdmissionConflictError(AdmissionError):
    code = "llm.workbench.v2.admission_conflict"


class AdmissionRecoveryError(AdmissionError):
    code = "llm.workbench.v2.admission_recovery_failed"


class B04StartupRecoveryBlocker(WorkbenchV2Contract):
    blocker_kind: Literal[
        "missing_task_snapshot",
        "terminal_finalization_pending",
        "finalized_live_cleanup_pending",
        "authority_changed_during_recovery",
        "startup_inventory_corrupt",
        "downstream_recovery_not_composed",
        "downstream_recovery_failed",
    ]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    lifecycle_state: TaskLifecycleState | None = None
    final_record_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    diagnostic: str | None = Field(default=None, max_length=2_048)


@dataclass(frozen=True, slots=True)
class _StartupExecutionAuthority:
    task_execution_id: str
    fingerprint: str
    lifecycle_state: TaskLifecycleState | None
    task_final_record_id: str | None
    durable_final_record_id: str | None


@dataclass(frozen=True, slots=True)
class _StartupAuthoritySnapshot:
    execution_ids: tuple[str, ...]
    executions: tuple[_StartupExecutionAuthority, ...]


class _StartupAuthorityChanged(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class _AdmissionPublicationReceipt:
    task_execution_id: str
    scoped_external_idempotency_key: str
    intent_authority_sha256: str
    reservation_id: str
    publication_evidence: TaskIdentityPublicationEvidence
    first_transaction_generation: int
    initial_task_snapshot_sha256: str
    initial_main_agent_snapshot_sha256: str
    task_directory_identity_sha256: str


@dataclass(frozen=True, slots=True)
class _AdmissionRecoveryBatch:
    responses: tuple[TaskSubmitResponse, ...]
    publications: tuple[_AdmissionPublicationReceipt, ...]


_B04_DOWNSTREAM_PHASES = (
    "open_effect_authorizations",
    "provider_attempts",
    "b09_attempts",
    "b08_sagas_and_outbox",
)
_B04_DOWNSTREAM_COMPOSITION_CAPABILITY = object()


@dataclass(frozen=True, slots=True)
class _B04DownstreamObligation:
    data_root: Path
    task_execution_id: str
    obligation_ref: str
    source_head_transaction_sha256: str
    authority_sha256: str


class _B04DownstreamRecoveryAdapter:
    __slots__ = ("_coordinator", "_root")

    phase: str

    def __init__(self, coordinator: "B04StartupRecoveryCoordinator") -> None:
        self._coordinator = coordinator
        self._root = coordinator.task_store.data_root

    def read(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[_B04DownstreamObligation, ...]:
        raise NotImplementedError

    def recover(self, execution_ids: tuple[str, ...]) -> None:
        raise NotImplementedError


class _B04OpenEffectRecoveryAdapter(_B04DownstreamRecoveryAdapter):
    __slots__ = ("_queue",)
    phase = "open_effect_authorizations"

    def __init__(
        self,
        coordinator: "B04StartupRecoveryCoordinator",
        queue: object,
    ) -> None:
        super().__init__(coordinator)
        from .effect_queue import DurableEffectClaimQueue
        from .lifecycle import LifecycleController

        lifecycle = coordinator.lease_manager.lifecycle
        if (
            type(queue) is not DurableEffectClaimQueue
            or queue.data_root != self._root
            or type(lifecycle) is not LifecycleController
            or lifecycle.task_store is not coordinator.task_store
        ):
            raise AdmissionRecoveryError(
                "open-effect recovery adapter is foreign or incomplete"
            )
        self._queue = queue

    def read(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[_B04DownstreamObligation, ...]:
        return self._coordinator._read_open_effect_obligations(execution_ids)

    def recover(self, execution_ids: tuple[str, ...]) -> None:
        lifecycle = self._coordinator.lease_manager.lifecycle
        for execution_id in execution_ids:
            view = lifecycle.read_lifecycle_view(execution_id)
            for authorization in view.open_effect_start_authorizations:
                registration = lifecycle._effect_start_authorities.get(
                    authorization.authority_ref
                )
                if registration is None or registration.sink is not self._queue:
                    raise AdmissionRecoveryError(
                        "open effect authorization lacks its exact managed queue"
                    )
                lifecycle._recover_open_effect_authorization_for_startup(
                    authorization,
                    queue=self._queue,
                )


class _B04ProviderAttemptRecoveryAdapter(_B04DownstreamRecoveryAdapter):
    __slots__ = ("_port",)
    phase = "provider_attempts"

    def __init__(
        self,
        coordinator: "B04StartupRecoveryCoordinator",
        port: object,
    ) -> None:
        super().__init__(coordinator)
        from .provider_runtime import (
            ProviderStartupRecoveryPort,
            _provider_startup_recovery_port_is_production,
        )

        if port is None:
            attempts_root = self._root / "v2_provider_attempts" / "attempts"
            if attempts_root.exists() and any(attempts_root.iterdir()):
                raise AdmissionRecoveryError(
                    "provider recovery port is required for durable Attempts"
                )
            self._port = None
            return
        executor = getattr(port, "_executor", None)
        if (
            type(port) is not ProviderStartupRecoveryPort
            or getattr(executor, "_task_store", None) is not coordinator.task_store
            or getattr(getattr(executor, "_authority", None), "data_root", None)
            != self._root
            or not _provider_startup_recovery_port_is_production(
                port,
                task_store=coordinator.task_store,
            )
        ):
            raise AdmissionRecoveryError(
                "provider recovery requires the exact same-root startup port"
            )
        self._port = port

    def read(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[_B04DownstreamObligation, ...]:
        if self._port is None:
            return ()
        return tuple(
            _B04DownstreamObligation(
                data_root=self._root,
                task_execution_id=item.identity.execution_id,
                obligation_ref=item.identity.identity_sha256,
                source_head_transaction_sha256=(
                    item.source_head_transaction_sha256
                ),
                authority_sha256=item.authority_sha256,
            )
            for item in self._port.read_obligations(execution_ids)
        )

    def recover(self, execution_ids: tuple[str, ...]) -> None:
        if self._port is None:
            attempts_root = self._root / "v2_provider_attempts" / "attempts"
            if attempts_root.exists() and any(attempts_root.iterdir()):
                raise AdmissionRecoveryError(
                    "provider Attempts appeared without their recovery port"
                )
            return
        for obligation in self._port.read_obligations(execution_ids):
            self._port.recover_obligation(obligation)


class _B04B09AttemptRecoveryAdapter(_B04DownstreamRecoveryAdapter):
    __slots__ = ("_gateways",)
    phase = "b09_attempts"

    def __init__(
        self,
        coordinator: "B04StartupRecoveryCoordinator",
        gateways: Mapping[str, object],
    ) -> None:
        super().__init__(coordinator)
        if type(gateways) is not dict or any(
            not isinstance(key, str) or not key for key in gateways
        ):
            raise AdmissionRecoveryError(
                "B09 recovery requires an exact per-Task gateway map"
            )
        self._gateways = dict(gateways)

    def _ledger(self, execution_id: str):
        from .tools.execution_gateway import B03DurableToolAttemptLedger

        return B03DurableToolAttemptLedger(
            store=self._coordinator.task_store,
            execution_id=execution_id,
        )

    def read(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[_B04DownstreamObligation, ...]:
        obligations: list[_B04DownstreamObligation] = []
        for execution_id in execution_ids:
            head = self._coordinator.task_store.load_head(execution_id)
            if head.transaction_sha256 is None:
                raise AdmissionRecoveryError("B09 Attempt lacks a canonical head")
            for record in self._ledger(execution_id).list_open_attempts():
                obligations.append(
                    _B04DownstreamObligation(
                        data_root=self._root,
                        task_execution_id=execution_id,
                        obligation_ref=record.invocation.attempt_ref,
                        source_head_transaction_sha256=head.transaction_sha256,
                        authority_sha256=record.record_sha256,
                    )
                )
        return tuple(obligations)

    def recover(self, execution_ids: tuple[str, ...]) -> None:
        from .tools.execution_gateway import (
            B03DurableToolAttemptLedger,
            UnifiedToolExecutionGateway,
        )

        for execution_id in execution_ids:
            if not self._ledger(execution_id).list_open_attempts():
                continue
            gateway = self._gateways.get(execution_id)
            ledger = getattr(gateway, "_ledger", None)
            if (
                type(gateway) is not UnifiedToolExecutionGateway
                or type(ledger) is not B03DurableToolAttemptLedger
                or ledger._store is not self._coordinator.task_store
                or ledger._execution_id != execution_id
            ):
                raise AdmissionRecoveryError(
                    "B09 open Attempt lacks its exact durable gateway"
                )
            head = self._coordinator.task_store.load_head(execution_id)
            if head.transaction_sha256 is None:
                raise AdmissionRecoveryError(
                    "B09 recovery lacks its canonical source head"
                )
            gateway._recover_open_attempts_for_b04_startup(
                source_head_sha256=head.transaction_sha256,
            )


class _B04B08RecoveryAdapter(_B04DownstreamRecoveryAdapter):
    __slots__ = ("_controllers",)
    phase = "b08_sagas_and_outbox"

    def __init__(
        self,
        coordinator: "B04StartupRecoveryCoordinator",
        controllers: Mapping[str, object],
    ) -> None:
        super().__init__(coordinator)
        if type(controllers) is not dict or any(
            not isinstance(key, str) or not key for key in controllers
        ):
            raise AdmissionRecoveryError(
                "B08 recovery requires an exact per-Task controller map"
            )
        self._controllers = dict(controllers)

    def _has_child_facts(self, execution_id: str) -> bool:
        return any(
            event.event_type.startswith("b08.")
            or event.event_type.startswith("child.")
            or event.event_type.startswith("completion.")
            for transaction in self._coordinator.task_store.read_transactions(
                execution_id
            )
            for event in transaction.events
        )

    def _controller(self, execution_id: str):
        from .delegation import ChildDelegationController

        controller = self._controllers.get(execution_id)
        if (
            type(controller) is not ChildDelegationController
            or controller.task_store is not self._coordinator.task_store
            or controller.lifecycle is not self._coordinator.lease_manager.lifecycle
        ):
            raise AdmissionRecoveryError(
                "B08 durable facts lack their exact Child controller"
            )
        return controller

    def read(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[_B04DownstreamObligation, ...]:
        from .delegation import child_startup_recovery_open_refs

        obligations: list[_B04DownstreamObligation] = []
        for execution_id in execution_ids:
            if not self._has_child_facts(execution_id):
                continue
            controller = self._controller(execution_id)
            view = controller.lifecycle.read_lifecycle_view(execution_id)
            head = self._coordinator.task_store.load_head(execution_id)
            if head.transaction_sha256 is None:
                raise AdmissionRecoveryError("B08 saga lacks a canonical head")
            for obligation_ref in child_startup_recovery_open_refs(
                view=view,
                task_store=controller.task_store,
                identity_allocator=controller.identity_allocator,
                budget_port=controller.budget_port,
            ):
                obligations.append(
                    _B04DownstreamObligation(
                        data_root=self._root,
                        task_execution_id=execution_id,
                        obligation_ref=obligation_ref,
                        source_head_transaction_sha256=head.transaction_sha256,
                        authority_sha256=canonical_sha256(
                            [execution_id, obligation_ref, head.transaction_sha256]
                        ),
                    )
                )
        return tuple(obligations)

    def recover(self, execution_ids: tuple[str, ...]) -> None:
        for execution_id in execution_ids:
            if self._has_child_facts(execution_id):
                self._controller(execution_id).recover_execution_sagas(execution_id)


@dataclass(frozen=True, slots=True)
class B04StartupQuarantinedObligation:
    phase: str
    task_execution_id: str
    obligation_ref: str
    source_head_transaction_sha256: str
    authority_sha256: str


@dataclass(frozen=True, slots=True)
class _B04DownstreamClosureReceipt:
    phase: str
    data_root_sha256: str
    execution_ids_sha256: str
    startup_epoch: int
    startup_nonce: str
    task_authority_sha256: str
    source_obligations_sha256: str
    closed_obligation_refs: tuple[str, ...]
    quarantined_obligations: tuple[B04StartupQuarantinedObligation, ...]
    retirement_bindings_sha256: str
    remaining_obligations_sha256: str
    previous_receipt_sha256: str | None
    receipt_sha256: str
    _issuer: object


class B04StartupDownstreamRecoveryPort:
    """Caller-held managed component composition with no phase authority."""

    __slots__ = (
        "_adapters",
        "_consumed",
        "_coordinator",
        "_root",
        "_scope",
    )

    def __init__(
        self,
        *,
        coordinator: "B04StartupRecoveryCoordinator",
        scope: object,
        root: Path,
        adapters: tuple[_B04DownstreamRecoveryAdapter, ...],
        _capability: object,
    ) -> None:
        if (
            _capability is not _B04_DOWNSTREAM_COMPOSITION_CAPABILITY
            or tuple(type(item) for item in adapters)
            != (
                _B04OpenEffectRecoveryAdapter,
                _B04ProviderAttemptRecoveryAdapter,
                _B04B09AttemptRecoveryAdapter,
                _B04B08RecoveryAdapter,
            )
            or tuple(item.phase for item in adapters) != _B04_DOWNSTREAM_PHASES
            or any(
                item._coordinator is not coordinator or item._root != root
                for item in adapters
            )
        ):
            raise AdmissionRecoveryError(
                "startup downstream composition is not trusted or complete"
            )
        self._adapters = adapters
        self._consumed = False
        self._coordinator = coordinator
        self._root = root
        self._scope = scope


def _build_b04_b09_recovery_scope_broker():
    """Bind read-only B12 queries to the exact live official B09 phase."""

    active = threading.local()

    @contextmanager
    def scope(port: object, adapter: object, execution_ids: tuple[str, ...]):
        if getattr(active, "binding", None) is not None:
            raise AdmissionRecoveryError("B09 startup recovery scope cannot nest")
        if (
            type(port) is not _B04BoundStartupDownstreamRecoveryPort
            or type(adapter) is not _B04B09AttemptRecoveryAdapter
            or port._coordinator is not adapter._coordinator
            or port._root != adapter._root
            or port._adapters[2] is not adapter
            or not port._lease.is_held_by(port._coordinator)
            or len(port._receipts) != 2
            or execution_ids != port._execution_ids
        ):
            raise AdmissionRecoveryError("B09 startup recovery scope is foreign")
        active.binding = (port, adapter, execution_ids, threading.get_ident())
        try:
            yield
        finally:
            del active.binding

    def is_current(
        gateway: object,
        execution_id: str,
    ) -> bool:
        binding = getattr(active, "binding", None)
        if not isinstance(binding, tuple) or len(binding) != 4:
            return False
        port, adapter, execution_ids, thread_id = binding
        return bool(
            type(port) is _B04BoundStartupDownstreamRecoveryPort
            and type(adapter) is _B04B09AttemptRecoveryAdapter
            and thread_id == threading.get_ident()
            and port._coordinator is adapter._coordinator
            and port._adapters[2] is adapter
            and port._lease.is_held_by(port._coordinator)
            and len(port._receipts) == 2
            and execution_ids == port._execution_ids
            and execution_id in execution_ids
            and adapter._gateways.get(execution_id) is gateway
        )

    return scope, is_current


(
    _b04_b09_recovery_scope,
    _b04_b09_gateway_recovery_is_current,
) = _build_b04_b09_recovery_scope_broker()
del _build_b04_b09_recovery_scope_broker


def _build_b04_b08_recovery_scope_broker():
    """Bind Child recovery writes to the exact live official B08 phase."""

    active = threading.local()

    @contextmanager
    def scope(port: object, adapter: object, execution_ids: tuple[str, ...]):
        if getattr(active, "binding", None) is not None:
            raise AdmissionRecoveryError("B08 startup recovery scope cannot nest")
        if (
            type(port) is not _B04BoundStartupDownstreamRecoveryPort
            or type(adapter) is not _B04B08RecoveryAdapter
            or port._coordinator is not adapter._coordinator
            or port._root != adapter._root
            or port._adapters[3] is not adapter
            or not port._lease.is_held_by(port._coordinator)
            or len(port._receipts) != 3
            or execution_ids != port._execution_ids
        ):
            raise AdmissionRecoveryError("B08 startup recovery scope is foreign")
        active.binding = (port, adapter, execution_ids, threading.get_ident())
        try:
            yield
        finally:
            del active.binding

    def is_current(controller: object, execution_id: str) -> bool:
        binding = getattr(active, "binding", None)
        if not isinstance(binding, tuple) or len(binding) != 4:
            return False
        port, adapter, execution_ids, thread_id = binding
        return bool(
            type(port) is _B04BoundStartupDownstreamRecoveryPort
            and type(adapter) is _B04B08RecoveryAdapter
            and thread_id == threading.get_ident()
            and port._coordinator is adapter._coordinator
            and port._adapters[3] is adapter
            and port._lease.is_held_by(port._coordinator)
            and len(port._receipts) == 3
            and execution_ids == port._execution_ids
            and execution_id in execution_ids
            and adapter._controllers.get(execution_id) is controller
        )

    return scope, is_current


(
    _b04_b08_recovery_scope,
    _b04_b08_controller_recovery_is_current,
) = _build_b04_b08_recovery_scope_broker()
del _build_b04_b08_recovery_scope_broker


class _B04BoundStartupDownstreamRecoveryPort:
    """Official-pipeline-only three-phase downstream runner."""

    __slots__ = (
        "_adapters",
        "_coordinator",
        "_close_previous_tasks",
        "_execution_ids",
        "_lease",
        "_receipt_issuer",
        "_receipts",
        "_retirement_bindings",
        "_root",
    )

    def __init__(
        self,
        *,
        coordinator: "B04StartupRecoveryCoordinator",
        lease: "_B04StartupAuthorityLease",
        root: Path,
        adapters: tuple[_B04DownstreamRecoveryAdapter, ...],
        close_previous_tasks: bool = False,
    ) -> None:
        if (
            tuple(type(item) for item in adapters)
            != (
                _B04OpenEffectRecoveryAdapter,
                _B04ProviderAttemptRecoveryAdapter,
                _B04B09AttemptRecoveryAdapter,
                _B04B08RecoveryAdapter,
            )
            or tuple(item.phase for item in adapters) != _B04_DOWNSTREAM_PHASES
            or any(
                item._coordinator is not coordinator or item._root != root
                for item in adapters
            )
        ):
            raise AdmissionRecoveryError(
                "startup downstream composition is not trusted or complete"
            )
        self._coordinator = coordinator
        self._close_previous_tasks = close_previous_tasks
        self._execution_ids: tuple[str, ...] | None = None
        self._lease = lease
        self._root = root
        self._adapters = adapters
        self._receipt_issuer = object()
        self._receipts: list[_B04DownstreamClosureReceipt] = []
        self._retirement_bindings: tuple[dict[str, object], ...] = ()

    def _verify_retirement_bindings(self, execution_ids: tuple[str, ...]) -> str:
        if not self._close_previous_tasks:
            if self._retirement_bindings:
                raise AdmissionRecoveryError("ordinary recovery cannot quarantine obligations")
            return canonical_sha256([])
        if tuple(item["task_execution_id"] for item in self._retirement_bindings) != execution_ids:
            raise AdmissionRecoveryError("startup quarantine has foreign Task ownership")
        lifecycle = self._coordinator.lease_manager.lifecycle
        for binding in self._retirement_bindings:
            view = lifecycle.read_lifecycle_view(binding["task_execution_id"])
            if (view.head_transaction_sha256 != binding["head_transaction_sha256"]
                    or view.task_execution.lifecycle_state.value != binding["lifecycle_state"]
                    or view.cancel_intent_recorded != binding["cancel_intent_recorded"]
                    or view.cancel_requested_by != binding["cancel_requested_by"]
                    or not ((view.cancel_intent_recorded and view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING)
                            or view.task_execution.lifecycle_state in {
                                TaskLifecycleState.FINALIZING, TaskLifecycleState.TERMINAL,
                            })):
                raise AdmissionRecoveryError("startup quarantine retirement authority changed")
        return canonical_sha256(list(self._retirement_bindings))

    @staticmethod
    def _quarantine_body(obligations):
        return [{
            "phase": item.phase,
            "task_execution_id": item.task_execution_id,
            "obligation_ref": item.obligation_ref,
            "source_head_transaction_sha256": item.source_head_transaction_sha256,
            "authority_sha256": item.authority_sha256,
        } for item in obligations]

    @staticmethod
    def _authority_sha256(authority: _StartupAuthoritySnapshot) -> str:
        return canonical_sha256(
            [
                {
                    "task_execution_id": item.task_execution_id,
                    "fingerprint": item.fingerprint,
                }
                for item in authority.executions
            ]
        )

    def _read_all(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[tuple[_B04DownstreamObligation, ...], ...]:
        snapshots: list[tuple[_B04DownstreamObligation, ...]] = []
        allowed_ids = set(execution_ids)
        for adapter in self._adapters:
            observed = adapter.read(execution_ids)
            if type(observed) is not tuple:
                raise AdmissionRecoveryError(
                    "startup downstream verifier returned an untyped inventory"
                )
            seen: set[tuple[str, str]] = set()
            expected_sources: dict[tuple[str, str], str | None] = {}
            if adapter.phase == "open_effect_authorizations":
                lifecycle = self._coordinator.lease_manager.lifecycle
                for execution_id in execution_ids:
                    view = lifecycle.read_lifecycle_view(execution_id)
                    for authorization in view.open_effect_start_authorizations:
                        expected_sources[
                            (
                                execution_id,
                                authorization.authorization_payload_sha256,
                            )
                        ] = authorization.authorized_head_transaction_sha256
            else:
                for execution_id in execution_ids:
                    current_head = self._coordinator.task_store.load_head(
                        execution_id
                    ).transaction_sha256
                    for obligation in observed:
                        if obligation.task_execution_id == execution_id:
                            expected_sources[
                                (execution_id, obligation.obligation_ref)
                            ] = current_head
            for obligation in observed:
                if (
                    not isinstance(obligation, _B04DownstreamObligation)
                    or obligation.data_root != self._root
                    or obligation.task_execution_id not in allowed_ids
                    or obligation.source_head_transaction_sha256
                    != expected_sources.get(
                        (
                            obligation.task_execution_id,
                            obligation.obligation_ref,
                        )
                    )
                    or not obligation.obligation_ref
                    or re.fullmatch(
                        r"[0-9a-f]{64}", obligation.source_head_transaction_sha256
                    )
                    is None
                    or re.fullmatch(r"[0-9a-f]{64}", obligation.authority_sha256)
                    is None
                    or (obligation.task_execution_id, obligation.obligation_ref)
                    in seen
                ):
                    raise AdmissionRecoveryError(
                        "startup downstream obligation inventory is invalid"
                    )
                seen.add((obligation.task_execution_id, obligation.obligation_ref))
            snapshots.append(
                tuple(
                    sorted(
                        observed,
                        key=lambda item: (
                            item.task_execution_id,
                            item.obligation_ref,
                        ),
                    )
                )
            )
        return tuple(snapshots)

    @staticmethod
    def _obligations_sha256(
        obligations: tuple[_B04DownstreamObligation, ...],
    ) -> str:
        return canonical_sha256(
            [
                {
                    "task_execution_id": item.task_execution_id,
                    "obligation_ref": item.obligation_ref,
                    "source_head_transaction_sha256": (
                        item.source_head_transaction_sha256
                    ),
                    "authority_sha256": item.authority_sha256,
                }
                for item in obligations
            ]
        )

    def run_phase(
        self,
        phase: str,
        execution_ids: tuple[str, ...],
        authority: _StartupAuthoritySnapshot,
        _b09_scope=_b04_b09_recovery_scope,
        _b08_scope=_b04_b08_recovery_scope,
    ) -> _B04DownstreamClosureReceipt:
        try:
            phase_index = _B04_DOWNSTREAM_PHASES.index(phase)
        except ValueError as exc:
            raise AdmissionRecoveryError(
                "startup downstream phase is unknown"
            ) from exc
        if (
            self._coordinator is not self._lease._coordinator
            or not self._lease.is_held_by(self._coordinator)
            or phase_index != len(self._receipts)
            or execution_ids != authority.execution_ids
            or (
                self._execution_ids is not None
                and execution_ids != self._execution_ids
            )
        ):
            raise AdmissionRecoveryError(
                "startup downstream port is foreign, stale, or out of order"
            )
        before = self._read_all(execution_ids)
        if self._execution_ids is None:
            self._execution_ids = execution_ids
        before_phase = before[phase_index]
        runner = self._adapters[phase_index].recover
        binding_sha256 = self._obligations_sha256(before_phase)
        source_head_sha256 = canonical_sha256(
            [
                {
                    "task_execution_id": item.task_execution_id,
                    "source_head_transaction_sha256": (
                        item.source_head_transaction_sha256
                    ),
                }
                for item in before_phase
            ]
        )
        mutation_grants: tuple[_StartupMutationGrant, ...] = ()
        if phase == "open_effect_authorizations":
            mutation_grants = tuple(
                grant
                for item in before_phase
                for grant in (
                    _StartupMutationGrant(
                        operation="lifecycle.effect.recover",
                        target_ref=item.obligation_ref,
                        source_head_sha256=item.source_head_transaction_sha256,
                    ),
                    _StartupMutationGrant(
                        operation="effect_queue.claim.recover",
                        target_ref=item.obligation_ref,
                        source_head_sha256=item.source_head_transaction_sha256,
                    ),
                )
            )
            if self._close_previous_tasks:
                mutation_grants = (*mutation_grants, *(
                    _StartupMutationGrant(
                        operation="lifecycle.effect.recover",
                        target_ref=item.task_execution_id,
                        source_head_sha256=item.fingerprint,
                    )
                    for item in authority.executions
                ))
        elif phase == "provider_attempts":
            mutation_grants = tuple(
                grant
                for item in before_phase
                for grant in (
                    _StartupMutationGrant(
                        operation="provider.attempt.recover",
                        target_ref=item.obligation_ref,
                        source_head_sha256=item.source_head_transaction_sha256,
                    ),
                    _StartupMutationGrant(
                        operation="task.artifact.provider.recover",
                        target_ref=item.obligation_ref,
                        source_head_sha256=item.source_head_transaction_sha256,
                    ),
                )
            )
        elif phase == "b09_attempts":
            source_by_execution: dict[str, str] = {}
            for item in before_phase:
                existing = source_by_execution.setdefault(
                    item.task_execution_id,
                    item.source_head_transaction_sha256,
                )
                if existing != item.source_head_transaction_sha256:
                    raise AdmissionRecoveryError(
                        "B09 startup obligations disagree on their source head"
                    )
            mutation_grants = tuple(
                _StartupMutationGrant(
                    operation="task.b09.recover",
                    target_ref=execution_id,
                    source_head_sha256=source_head,
                )
                for execution_id, source_head in sorted(
                    source_by_execution.items()
                )
            )
        elif phase == "b08_sagas_and_outbox":
            source_by_execution: dict[str, str] = {}
            for item in before_phase:
                existing = source_by_execution.setdefault(
                    item.task_execution_id,
                    item.source_head_transaction_sha256,
                )
                if existing != item.source_head_transaction_sha256:
                    raise AdmissionRecoveryError(
                        "B08 startup obligations disagree on their source head"
                    )
            mutation_grants = tuple(
                _StartupMutationGrant(
                    operation="task.b08.recover",
                    target_ref=execution_id,
                    source_head_sha256=source_head,
                )
                for execution_id, source_head in sorted(
                    source_by_execution.items()
                )
            )

        if self._close_previous_tasks:
            mutation_grants = tuple(
                grant for item in authority.executions for grant in (
                    _StartupMutationGrant(
                        operation="lifecycle.effect.recover",
                        target_ref=item.task_execution_id,
                        source_head_sha256=item.fingerprint,
                    ),
                    _StartupMutationGrant(
                        operation="identity.startup.retire_names",
                        target_ref=item.task_execution_id,
                        source_head_sha256=item.fingerprint,
                    ),
                )
            ) if phase == "open_effect_authorizations" else ()

        def run_authorized_phase():
            if phase == "open_effect_authorizations" and self._close_previous_tasks:
                bindings = []
                for item in authority.executions:
                    view = self._coordinator.lease_manager.lifecycle.read_lifecycle_view(
                        item.task_execution_id
                    )
                    stopped = self._coordinator.lease_manager.lifecycle._abort_previous_task_for_startup(
                        item.task_execution_id,
                        source_head_sha256=item.fingerprint,
                        occurred_at_unix_ms=view.task_execution.updated_at_unix_ms,
                    )
                    self._coordinator.admission.identity_allocator._retire_task_name_occupancy_for_startup(
                        item.task_execution_id, source_head_sha256=item.fingerprint,
                        stopped_head_sha256=stopped.head_transaction_sha256,
                        lifecycle=self._coordinator.lease_manager.lifecycle,
                    )
                    bindings.append({
                        "task_execution_id": item.task_execution_id,
                        "source_authority_sha256": item.fingerprint,
                        "head_transaction_sha256": stopped.head_transaction_sha256,
                        "lifecycle_state": stopped.task_execution.lifecycle_state.value,
                        "cancel_intent_recorded": stopped.cancel_intent_recorded,
                        "cancel_requested_by": stopped.cancel_requested_by,
                    })
                self._retirement_bindings = tuple(bindings)
            if self._close_previous_tasks:
                self._verify_retirement_bindings(execution_ids)
                return None
            if phase == "b09_attempts":
                with _b09_scope(
                    self,
                    self._adapters[phase_index],
                    execution_ids,
                ):
                    return runner(execution_ids)
            if phase == "b08_sagas_and_outbox":
                with _b08_scope(
                    self,
                    self._adapters[phase_index],
                    execution_ids,
                ):
                    return runner(execution_ids)
            return runner(execution_ids)

        self._lease.run_phase(
            phase=phase,
            binding_payload={
                "obligations_sha256": binding_sha256,
                "execution_ids": list(execution_ids),
                "close_previous_tasks": self._close_previous_tasks,
                "obligations": [
                    {
                        "task_execution_id": item.task_execution_id,
                        "obligation_ref": item.obligation_ref,
                        "authority_sha256": item.authority_sha256,
                    }
                    for item in before_phase
                ],
            },
            source_head_payload={
                "source_heads_sha256": source_head_sha256,
                "task_authority_sha256": self._authority_sha256(authority),
                "source_heads": [
                    {
                        "task_execution_id": item.task_execution_id,
                        "obligation_ref": item.obligation_ref,
                        "source_head_transaction_sha256": (
                            item.source_head_transaction_sha256
                        ),
                    }
                    for item in before_phase
                ],
            },
            runner_ref=f"B04StartupDownstreamRecoveryPort.{phase}",
            runner=run_authorized_phase,
            mutation_grants=mutation_grants,
        )
        after = self._read_all(execution_ids)
        retirement_bindings_sha256 = self._verify_retirement_bindings(execution_ids)
        if not self._close_previous_tasks and any(after[index] for index in range(phase_index + 1)):
            raise AdmissionRecoveryError(
                f"{phase} did not close its exact durable obligations"
            )
        remaining_refs = {(item.task_execution_id, item.obligation_ref) for item in after[phase_index]}
        closed_refs = tuple(
            canonical_sha256([item.task_execution_id, item.obligation_ref])
            for item in before[phase_index]
            if (item.task_execution_id, item.obligation_ref) not in remaining_refs
        )
        quarantined = tuple(B04StartupQuarantinedObligation(
            phase=phase, task_execution_id=item.task_execution_id,
            obligation_ref=item.obligation_ref,
            source_head_transaction_sha256=item.source_head_transaction_sha256,
            authority_sha256=item.authority_sha256,
        ) for item in after[phase_index]) if self._close_previous_tasks else ()
        prior_sha256 = self._receipts[-1].receipt_sha256 if self._receipts else None
        body = {
            "phase": phase,
            "data_root_sha256": canonical_sha256(str(self._root)),
            "execution_ids_sha256": canonical_sha256(list(execution_ids)),
            "startup_epoch": self._lease._startup_epoch,
            "startup_nonce": self._lease._nonce,
            "task_authority_sha256": self._authority_sha256(authority),
            "source_obligations_sha256": self._obligations_sha256(
                before[phase_index]
            ),
            "closed_obligation_refs": list(closed_refs),
            "quarantined_obligations": self._quarantine_body(quarantined),
            "retirement_bindings_sha256": retirement_bindings_sha256,
            "remaining_obligations_sha256": canonical_sha256(
                [self._obligations_sha256(items) for items in after]
            ),
            "previous_receipt_sha256": prior_sha256,
        }
        receipt = _B04DownstreamClosureReceipt(
            phase=phase,
            data_root_sha256=str(body["data_root_sha256"]),
            execution_ids_sha256=str(body["execution_ids_sha256"]),
            startup_epoch=int(body["startup_epoch"]),
            startup_nonce=str(body["startup_nonce"]),
            task_authority_sha256=str(body["task_authority_sha256"]),
            source_obligations_sha256=str(body["source_obligations_sha256"]),
            closed_obligation_refs=closed_refs,
            quarantined_obligations=quarantined,
            retirement_bindings_sha256=retirement_bindings_sha256,
            remaining_obligations_sha256=str(
                body["remaining_obligations_sha256"]
            ),
            previous_receipt_sha256=(
                str(prior_sha256) if prior_sha256 is not None else None
            ),
            receipt_sha256=canonical_sha256(body),
            _issuer=self._receipt_issuer,
        )
        self._receipts.append(receipt)
        return receipt

    def verify_complete(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[_B04DownstreamClosureReceipt, ...]:
        previous_receipt_sha256: str | None = None
        for expected_phase, receipt in zip(
            _B04_DOWNSTREAM_PHASES,
            self._receipts,
            strict=False,
        ):
            if (
                type(receipt) is not _B04DownstreamClosureReceipt
                or receipt._issuer is not self._receipt_issuer
            ):
                raise AdmissionRecoveryError(
                    "startup downstream closure receipt is forged or stale"
                )
            body = {
                "phase": receipt.phase,
                "data_root_sha256": receipt.data_root_sha256,
                "execution_ids_sha256": receipt.execution_ids_sha256,
                "startup_epoch": receipt.startup_epoch,
                "startup_nonce": receipt.startup_nonce,
                "task_authority_sha256": receipt.task_authority_sha256,
                "source_obligations_sha256": receipt.source_obligations_sha256,
                "closed_obligation_refs": list(receipt.closed_obligation_refs),
                "quarantined_obligations": self._quarantine_body(receipt.quarantined_obligations),
                "retirement_bindings_sha256": receipt.retirement_bindings_sha256,
                "remaining_obligations_sha256": (
                    receipt.remaining_obligations_sha256
                ),
                "previous_receipt_sha256": receipt.previous_receipt_sha256,
            }
            if (
                receipt.phase != expected_phase
                or receipt.data_root_sha256 != canonical_sha256(str(self._root))
                or receipt.execution_ids_sha256
                != canonical_sha256(list(execution_ids))
                or receipt.startup_epoch != self._lease._startup_epoch
                or receipt.startup_nonce != self._lease._nonce
                or receipt.previous_receipt_sha256
                != previous_receipt_sha256
                or receipt.receipt_sha256 != canonical_sha256(body)
            ):
                raise AdmissionRecoveryError(
                    "startup downstream closure receipt is forged or stale"
                )
            previous_receipt_sha256 = receipt.receipt_sha256
        inventory = self._read_all(execution_ids)
        retirement_digest = self._verify_retirement_bindings(execution_ids)
        quarantined = tuple(tuple(B04StartupQuarantinedObligation(
            phase=phase, task_execution_id=item.task_execution_id,
            obligation_ref=item.obligation_ref,
            source_head_transaction_sha256=item.source_head_transaction_sha256,
            authority_sha256=item.authority_sha256,
        ) for item in items) for phase, items in zip(_B04_DOWNSTREAM_PHASES, inventory))
        if (
            not self._lease.is_held_by(self._coordinator)
            or execution_ids != self._execution_ids
            or tuple(receipt.phase for receipt in self._receipts)
            != _B04_DOWNSTREAM_PHASES
            or (not self._close_previous_tasks and any(inventory))
            or any(receipt.retirement_bindings_sha256 != retirement_digest for receipt in self._receipts)
            or (self._close_previous_tasks and tuple(receipt.quarantined_obligations for receipt in self._receipts) != quarantined)
        ):
            raise AdmissionRecoveryError(
                "startup downstream closure receipts are incomplete or stale"
            )
        return tuple(self._receipts)


del _b04_b09_recovery_scope
del _b04_b08_recovery_scope


@dataclass(frozen=True, slots=True)
class B04StartupRecoveryResult:
    startup_state: Literal["blocked", "handoff_complete"]
    retention_record_ids: tuple[str, ...]
    finalizations: tuple[object, ...]
    live_inventory_execution_ids: tuple[str, ...]
    mutable_task_execution_ids: tuple[str, ...]
    pending_mutable_task_execution_ids: tuple[str, ...]
    startup_blockers: tuple[B04StartupRecoveryBlocker, ...]
    admission_responses: tuple[TaskSubmitResponse, ...]
    scheduler: object | None
    leases: tuple[object, ...]
    completed_recovery_phases: tuple[str, ...]
    quarantined_obligations: tuple[B04StartupQuarantinedObligation, ...] = ()


_B04_STARTUP_CAPABILITY = object()


class _B04StartupAuthorityLease:
    __slots__ = (
        "_active",
        "_coordinator",
        "_in_progress_record_sha256",
        "_nonce",
        "_phase",
        "_request_handoff",
        "_run_phase",
        "_startup_epoch",
        "_thread_id",
    )

    def __init__(
        self,
        coordinator: "B04StartupRecoveryCoordinator",
        *,
        run_phase: Callable[..., object] | None = None,
        request_handoff: Callable[..., None] | None = None,
        startup_epoch: int = 0,
        startup_nonce: str = "",
        in_progress_record_sha256: str = "",
        _capability: object | None = None,
    ) -> None:
        if (
            _capability is not _B04_STARTUP_CAPABILITY
            or not callable(run_phase)
            or not callable(request_handoff)
            or type(startup_epoch) is not int
            or startup_epoch < 1
            or not startup_nonce
            or not in_progress_record_sha256
        ):
            raise AdmissionRecoveryError("startup authority issuer is not trusted")
        self._active = True
        self._coordinator = coordinator
        self._in_progress_record_sha256 = in_progress_record_sha256
        self._nonce = startup_nonce
        self._phase = "acquired"
        self._request_handoff = request_handoff
        self._run_phase = run_phase
        self._startup_epoch = startup_epoch
        self._thread_id = threading.get_ident()

    def release(self) -> None:
        self._active = False

    def is_held_by(self, coordinator: "B04StartupRecoveryCoordinator") -> bool:
        held = (
            self._active
            and self._coordinator is coordinator
            and self._thread_id == threading.get_ident()
        )
        return held

    def transition(self, expected: str, resulting: str) -> None:
        if not self.is_held_by(self._coordinator) or self._phase != expected:
            raise AdmissionRecoveryError(
                "startup phase token is forged, stale, or already consumed"
            )
        self._phase = resulting

    def run_phase(self, **kwargs):
        if not self.is_held_by(self._coordinator):
            raise AdmissionRecoveryError(
                "startup phase runner is outside the official pipeline"
            )
        return self._run_phase(**kwargs)

    def request_handoff(self, **kwargs) -> None:
        if not self.is_held_by(self._coordinator):
            raise AdmissionRecoveryError(
                "startup handoff is outside the official pipeline"
            )
        self._request_handoff(**kwargs)


@dataclass(frozen=True, slots=True)
class _StartupPreparedData:
    retention: tuple[str, ...]
    finalizations: tuple[object, ...]
    authority: _StartupAuthoritySnapshot
    mutable_candidates: tuple[str, ...]
    recovered_tasks: tuple[str, ...]
    blockers: tuple[B04StartupRecoveryBlocker, ...]
    admissions: tuple[TaskSubmitResponse, ...]
    completed_phases: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class _B04StartupPipelineRequest:
    mutable_execution_ids: tuple[str, ...] | None
    scope: object
    downstream_port: B04StartupDownstreamRecoveryPort | None
    close_previous_tasks: bool = False


class B04StartupPreparation:
    __slots__ = ("_consumed", "_coordinator", "_data", "_lease")

    def __init__(
        self,
        *,
        coordinator: "B04StartupRecoveryCoordinator",
        lease: _B04StartupAuthorityLease,
        data: _StartupPreparedData,
        _capability: object,
    ) -> None:
        if _capability is not _B04_STARTUP_CAPABILITY:
            raise AdmissionRecoveryError("startup preparation issuer is not trusted")
        self._consumed = False
        self._coordinator = coordinator
        self._lease = lease
        self._data = data


class B04StartupDownstreamRecovery:
    __slots__ = (
        "_consumed",
        "_coordinator",
        "_data",
        "_downstream_port",
        "_lease",
    )

    def __init__(
        self,
        *,
        coordinator: "B04StartupRecoveryCoordinator",
        lease: _B04StartupAuthorityLease,
        data: _StartupPreparedData,
        downstream_port: _B04BoundStartupDownstreamRecoveryPort | None,
        _capability: object,
    ) -> None:
        if _capability is not _B04_STARTUP_CAPABILITY:
            raise AdmissionRecoveryError("startup downstream issuer is not trusted")
        self._consumed = False
        self._coordinator = coordinator
        self._lease = lease
        self._data = data
        self._downstream_port = downstream_port


class TrustedOriginAuthenticator(Protocol):
    def authenticate(self, origin: TaskOriginEnvelope) -> TaskOriginEnvelope: ...


class TrustedTaskPortTitleResolver(Protocol):
    def resolve_title(
        self,
        request: TaskSubmitRequest,
        origin: TaskOriginEnvelope,
    ) -> TitleSourcePolicySnapshot: ...


AdmissionFaultInjector = Callable[[str, str], None]


class AdmissionScope(WorkbenchV2Contract):
    agent_authority_namespace: str = Field(min_length=1, max_length=192)
    owner_namespace: str = Field(min_length=1, max_length=192)
    owner_id: str = Field(min_length=1, max_length=192)
    origin_kind: str = Field(min_length=1, max_length=64)
    caller_ref: str = Field(min_length=1, max_length=192)
    task_port_ref: str = Field(min_length=1, max_length=192)
    caller_idempotency_key: str = Field(min_length=1, max_length=200)


def admission_scope(
    *,
    agent_authority_namespace: str,
    origin: TaskOriginEnvelope,
    request: TaskSubmitRequest,
) -> AdmissionScope:
    if not origin.authenticated or origin.envelope_kind != "trusted_task_origin":
        raise AdmissionAuthenticationError("admission origin is not trusted")
    if agent_authority_namespace != origin.owner.owner_namespace:
        raise AdmissionAuthenticationError(
            "Agent authority namespace does not match authenticated owner"
        )
    return AdmissionScope(
        agent_authority_namespace=agent_authority_namespace,
        owner_namespace=origin.owner.owner_namespace,
        owner_id=origin.owner.owner_id,
        origin_kind=origin.origin_kind.value,
        caller_ref=origin.caller_ref,
        task_port_ref=request.task_port_ref,
        caller_idempotency_key=request.caller_idempotency_key,
    )


def derive_scoped_external_idempotency_key(
    *,
    agent_authority_namespace: str,
    origin: TaskOriginEnvelope,
    request: TaskSubmitRequest,
) -> str:
    """Hash exactly the stable authenticated admission scope; omit auth context."""

    scope = admission_scope(
        agent_authority_namespace=agent_authority_namespace,
        origin=origin,
        request=request,
    )
    return canonical_sha256(scope)


class AdmissionTaskSettingsSnapshot(WorkbenchV2Contract):
    """The complete NEXT_TASK settings fact captured by first admission intent."""

    schema_version: Literal["1.0"] = "1.0"
    settings_revision: int = Field(ge=1)
    default_main_model_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    role_default_model_refs: RoleModelDefaults
    allowed_child_model_refs: tuple[str, ...] = Field(max_length=4_096)
    child_model_selection_policy: ChildModelSelectionPolicy
    default_reasoning_option_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    compression_target_tokens: int = Field(ge=1)
    snapshot_sha256: str = Field(pattern=SHA256_PATTERN)

    @classmethod
    def from_settings(
        cls,
        settings: WorkbenchV2Settings,
    ) -> "AdmissionTaskSettingsSnapshot":
        if type(settings) is not WorkbenchV2Settings:
            raise AdmissionConflictError("admission settings source is foreign")
        frozen_fields = {
            "default_main_model_ref",
            "role_default_model_refs",
            "allowed_child_model_refs",
            "child_model_selection_policy",
            "default_reasoning_option_ref",
            "compression_target_tokens",
        }
        configured_next_task_fields = {
            field_name
            for field_name, effect in SETTING_EFFECTS.items()
            if effect is SettingEffectCategory.NEXT_TASK
        }
        if frozen_fields != configured_next_task_fields:
            raise AdmissionConflictError(
                "admission snapshot does not cover every NEXT_TASK setting"
            )
        if settings.default_main_model_ref is None:
            raise AdmissionConflictError(
                "admission requires a configured default MainAgent model"
            )
        values = {
            "schema_version": "1.0",
            "settings_revision": settings.revision,
            "default_main_model_ref": settings.default_main_model_ref,
            "role_default_model_refs": settings.role_default_model_refs,
            "allowed_child_model_refs": settings.allowed_child_model_refs,
            "child_model_selection_policy": settings.child_model_selection_policy,
            "default_reasoning_option_ref": settings.default_reasoning_option_ref,
            "compression_target_tokens": settings.compression_target_tokens,
        }
        digest_material = {
            **values,
            "role_default_model_refs": (
                settings.role_default_model_refs.model_dump(mode="json")
            ),
            "allowed_child_model_refs": list(
                settings.allowed_child_model_refs
            ),
            "child_model_selection_policy": (
                settings.child_model_selection_policy.value
            ),
        }
        return cls(
            **values,
            snapshot_sha256=canonical_sha256(digest_material),
        )

    @field_validator("allowed_child_model_refs")
    @classmethod
    def validate_child_model_refs(
        cls,
        value: tuple[str, ...],
    ) -> tuple[str, ...]:
        if len(set(value)) != len(value):
            raise ValueError("admission Child model refs are not unique")
        if any(re.fullmatch(REFERENCE_PATTERN, item) is None for item in value):
            raise ValueError("admission Child model ref is invalid")
        return value

    @field_validator("compression_target_tokens")
    @classmethod
    def validate_compression_target_tokens(cls, value: int) -> int:
        try:
            return materialize_compression_target_tokens(value)
        except ConfigError as error:
            raise ValueError(
                "admission compression target is outside the managed range"
            ) from error

    @model_validator(mode="after")
    def validate_snapshot(self) -> "AdmissionTaskSettingsSnapshot":
        unsigned = self.model_dump(mode="json", exclude={"snapshot_sha256"})
        if canonical_sha256(unsigned) != self.snapshot_sha256:
            raise ValueError("admission Task settings digest does not match")
        return self


class AdmissionIntent(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = ADMISSION_SCHEMA_VERSION
    scoped_external_idempotency_key: str = Field(pattern=SHA256_PATTERN)
    scope: AdmissionScope
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    request: TaskSubmitRequest
    trusted_origin: TaskOriginEnvelope
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    admission_ordinal: int = Field(ge=1)
    title_snapshot: TitleSourcePolicySnapshot
    task_settings_snapshot: "AdmissionTaskSettingsSnapshot"
    reservation_id: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    task_ledger_sequence: int | None = Field(default=None, ge=1)
    admitted_response: TaskSubmitResponse | None = None
    created_at_unix_ms: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_intent(self) -> "AdmissionIntent":
        if canonical_sha256(self.scope) != self.scoped_external_idempotency_key:
            raise ValueError("AdmissionIntent scope digest is invalid")
        if canonical_sha256(self.request) != self.request_sha256:
            raise ValueError("AdmissionIntent request digest is invalid")
        if self.scope.task_port_ref != self.request.task_port_ref:
            raise ValueError("AdmissionIntent scope and request ports disagree")
        if self.scope.caller_idempotency_key != self.request.caller_idempotency_key:
            raise ValueError("AdmissionIntent scope and request keys disagree")
        if self.title_snapshot.task_port_ref != self.request.task_port_ref:
            raise ValueError("AdmissionIntent title policy belongs to another port")
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("AdmissionIntent update time predates creation")
        if self.admitted_response is not None:
            response = self.admitted_response
            if (
                not response.admitted
                or response.execution_id != self.execution_id
                or response.caller_idempotency_key != self.request.caller_idempotency_key
                or response.task_port_ref != self.request.task_port_ref
                or response.title_snapshot != self.title_snapshot
                or self.reservation_id is None
                or self.task_ledger_sequence is None
            ):
                raise ValueError("AdmissionIntent successful response is inconsistent")
        return self


class RetiredAdmissionMarker(WorkbenchV2Contract):
    """Minimal durable idempotency fact after readable Task history expires."""

    schema_version: Literal["2.0"] = ADMISSION_SCHEMA_VERSION
    record_kind: Literal["retired_admission_marker"] = "retired_admission_marker"
    scoped_external_idempotency_key: str = Field(pattern=SHA256_PATTERN)
    scope: AdmissionScope
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    admitted_response: TaskSubmitResponse
    final_record_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    retired_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_marker(self) -> "RetiredAdmissionMarker":
        response = self.admitted_response
        if (
            canonical_sha256(self.scope) != self.scoped_external_idempotency_key
            or response.execution_id != self.execution_id
            or response.caller_idempotency_key
            != self.scope.caller_idempotency_key
            or response.task_port_ref != self.scope.task_port_ref
            or not response.admitted
            or not response.idempotency_key_bound
        ):
            raise ValueError("retired admission marker is inconsistent")
        return self

    def validate_against_final_record(
        self,
        record: FinalLedgerRecord,
    ) -> "RetiredAdmissionMarker":
        if (
            self.execution_id != record.task_execution_id
            or self.final_record_id != record.final_record_id
            or self.final_record_sha256 != canonical_sha256(record)
            or self.retired_at_unix_ms < record.finalized_at_unix_ms
        ):
            raise ValueError("retired admission marker is not bound to FinalLedger")
        return self


class AdmissionSnapshot(WorkbenchV2Contract):
    """Read-only admission facts exposed to later controller batches."""

    schema_version: Literal["2.0"] = ADMISSION_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    request: TaskSubmitRequest
    title_snapshot: TitleSourcePolicySnapshot
    task_settings_snapshot: "AdmissionTaskSettingsSnapshot"

    @model_validator(mode="after")
    def validate_snapshot(self) -> "AdmissionSnapshot":
        if canonical_sha256(self.request) != self.request_sha256:
            raise ValueError("AdmissionSnapshot request digest does not match")
        if self.title_snapshot.task_port_ref != self.request.task_port_ref:
            raise ValueError("AdmissionSnapshot title belongs to another Task port")
        return self


class AdmissionSnapshotPort(Protocol):
    def read_admission_snapshot(
        self,
        execution_id: str,
    ) -> AdmissionSnapshot | None: ...


class _AdmissionSnapshotUnavailable(LookupError):
    """A missing snapshot must not become a resident negative lookup."""


def _now_ms() -> int:
    return time.time_ns() // 1_000_000


def _execution_id(
    scoped_key: str,
    runtime_instance_ref: str | None = None,
) -> str:
    if runtime_instance_ref is None:
        return f"task-{scoped_key[:48]}"
    instance_sha256 = canonical_sha256(runtime_instance_ref)
    return f"task-{scoped_key[:32]}{instance_sha256[:16]}"


def _intent_event_id(prefix: str, scoped_key: str) -> str:
    return f"{prefix}-{scoped_key[:48]}"


class AdmissionController:
    """Crash-recoverable MainAgent admission rooted in B03 durable evidence."""

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        identity_allocator: IdentityAllocator,
        name_catalog: NameCatalog,
        title_resolver: TrustedTaskPortTitleResolver,
        origin_authenticator: TrustedOriginAuthenticator,
        scheduler: DurableMainScheduler,
        task_settings_provider: Callable[[], WorkbenchV2Settings],
        task_settings_preflight: Callable[[WorkbenchV2Settings], None] | None = None,
        wall_clock: Callable[[], datetime | int | str] | None = None,
        now_ms: Callable[[], int] | None = None,
        fault_injector: AdmissionFaultInjector | None = None,
        runtime_instance_ref: str | None = None,
    ) -> None:
        roots = {
            _canonical_root(task_store.data_root),
            _canonical_root(identity_allocator.data_root),
            _canonical_root(scheduler.data_root),
        }
        if len(roots) != 1:
            raise AdmissionConflictError("B03/B04 stores use different canonical roots")
        self.data_root = roots.pop()
        self.task_store = task_store
        self.identity_allocator = identity_allocator
        self.name_catalog = name_catalog
        self.title_resolver = title_resolver
        self.origin_authenticator = origin_authenticator
        self.scheduler = scheduler
        if not callable(task_settings_provider):
            raise AdmissionConflictError(
                "admission Task settings provider is not callable"
            )
        self.task_settings_provider = task_settings_provider
        if task_settings_preflight is not None and not callable(
            task_settings_preflight
        ):
            raise AdmissionConflictError(
                "admission Task settings preflight is not callable"
            )
        self.task_settings_preflight = task_settings_preflight
        self._wall_clock = wall_clock or (lambda: datetime.now(timezone.utc))
        self._now_ms = now_ms or _now_ms
        self.fault_injector = fault_injector
        if runtime_instance_ref is not None:
            from .runtime_instances import validate_runtime_instance_ref

            runtime_instance_ref = validate_runtime_instance_ref(
                runtime_instance_ref
            )
        self._runtime_instance_ref = runtime_instance_ref
        self._root = self.data_root / "b04" / "admission"
        self._intent_root = self._root / "intents"
        self._history_root = self._root / "history"
        self._lock_root = self._root / ".locks"
        for path in (
            self._root,
            self._intent_root,
            self._history_root,
            self._lock_root,
        ):
            path.mkdir(parents=True, exist_ok=True)
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            task_store.task_lock_root,
            authority_paths=(
                self._root,
                self._intent_root,
                self._history_root,
                self._lock_root,
            ),
        )
        self._startup_gate.initialize_empty_root()

    def _intent_path(self, scoped_key: str) -> Path:
        return self._intent_root / f"{scoped_key}.json"

    def _lock_path(self, scoped_key: str) -> Path:
        return self._lock_root / f"{scoped_key}.lock"

    def _load_record_locked(
        self,
        scoped_key: str,
    ) -> AdmissionIntent | RetiredAdmissionMarker | None:
        payload = _read_json_object(self._intent_path(scoped_key))
        if payload is None:
            return None
        try:
            record_kind = payload.get("record_kind")
            if record_kind is None:
                record = AdmissionIntent.model_validate_json(
                    canonical_json_bytes(payload)
                )
            elif record_kind == "retired_admission_marker":
                record = RetiredAdmissionMarker.model_validate_json(
                    canonical_json_bytes(payload)
                )
            else:
                raise ValueError("unknown admission record kind")
        except ValueError as exc:
            raise AdmissionRecoveryError("durable admission record is invalid") from exc
        if record.scoped_external_idempotency_key != scoped_key:
            raise AdmissionRecoveryError("admission record was stored under another scope")
        return record

    def _load_intent_locked(self, scoped_key: str) -> AdmissionIntent | None:
        record = self._load_record_locked(scoped_key)
        return record if type(record) is AdmissionIntent else None

    def _save_intent_locked(self, intent: AdmissionIntent) -> AdmissionIntent:
        _atomic_write_json(
            self._intent_path(intent.scoped_external_idempotency_key),
            intent,
        )
        return intent

    def compact_retired_execution(
        self,
        record: FinalLedgerRecord,
        *,
        retired_at_unix_ms: int,
    ) -> bool:
        """Replace a completed full intent with its immutable replay marker."""

        if type(record) is not FinalLedgerRecord:
            raise TypeError("admission retirement requires an exact FinalLedgerRecord")
        if type(retired_at_unix_ms) is not int or retired_at_unix_ms < 0:
            raise ValueError("admission retirement time must be a non-negative integer")
        execution_prefix = record.task_execution_id.removeprefix("task-")
        if (
            not record.task_execution_id.startswith("task-")
            or len(execution_prefix) != 48
            or any(
                character not in "0123456789abcdef"
                for character in execution_prefix
            )
        ):
            return False
        with self._startup_gate.runtime_fence():
            matches: list[Path] = []
            scope_prefix = execution_prefix[:32]
            for path in sorted(self._intent_root.glob(f"{scope_prefix}*.json")):
                scoped_key = path.stem
                if len(scoped_key) != 64:
                    raise AdmissionRecoveryError(
                        "admission intent filename is invalid"
                    )
                candidate = self._load_record_locked(scoped_key)
                if (
                    isinstance(candidate, (AdmissionIntent, RetiredAdmissionMarker))
                    and candidate.execution_id == record.task_execution_id
                ):
                    matches.append(path)
            if len(matches) > 1:
                raise AdmissionRecoveryError(
                    "TaskExecution has multiple durable admission mappings"
                )
            if not matches:
                return False
            scoped_key = matches[0].stem
            with _CrossProcessFileLock(self._lock_path(scoped_key)):
                current = self._load_record_locked(scoped_key)
                if type(current) is RetiredAdmissionMarker:
                    try:
                        current.validate_against_final_record(record)
                    except ValueError as exc:
                        raise AdmissionRecoveryError(
                            "retired admission marker conflicts with FinalLedger"
                        ) from exc
                    return False
                if type(current) is not AdmissionIntent:
                    raise AdmissionRecoveryError(
                        "admission retirement lost its durable intent"
                    )
                if (
                    current.execution_id != record.task_execution_id
                    or current.admitted_response is None
                ):
                    raise AdmissionRecoveryError(
                        "only a completed admitted intent can be retired"
                    )
                marker = RetiredAdmissionMarker(
                    scoped_external_idempotency_key=(
                        current.scoped_external_idempotency_key
                    ),
                    scope=current.scope,
                    request_sha256=current.request_sha256,
                    execution_id=current.execution_id,
                    admitted_response=current.admitted_response,
                    final_record_id=record.final_record_id,
                    final_record_sha256=canonical_sha256(record),
                    retired_at_unix_ms=max(
                        retired_at_unix_ms,
                        record.finalized_at_unix_ms,
                    ),
                )
                _atomic_write_json(self._intent_path(scoped_key), marker)
                recovered = self._load_record_locked(scoped_key)
                if recovered != marker:
                    raise AdmissionRecoveryError(
                        "retired admission marker failed read-after-write verification"
                    )
                return True

    def read_admission_snapshot(
        self,
        execution_id: str,
    ) -> AdmissionSnapshot | None:
        """Reuse frozen admission facts, never task lifecycle or cancellation state."""

        cached = getattr(self.task_store, "_cached_live_value", None)
        if not callable(cached):
            return self._read_cold_admission_snapshot(execution_id)

        def accept() -> AdmissionSnapshot:
            snapshot = self._read_cold_admission_snapshot(execution_id)
            if snapshot is None:
                raise _AdmissionSnapshotUnavailable
            return snapshot

        try:
            snapshot = cached(
                execution_id,
                "admission.accepted-snapshot.v1",
                self,
                accept,
                immutable=True,
                replace_namespace=True,
            )
        except _AdmissionSnapshotUnavailable:
            return None
        if type(snapshot) is not AdmissionSnapshot:
            raise AdmissionRecoveryError("resident admission snapshot is invalid")
        return snapshot

    def _read_cold_admission_snapshot(
        self,
        execution_id: str,
    ) -> AdmissionSnapshot | None:
        """Accept durable input once per live task owner; cold stores still reread."""

        if not self._intent_root.exists():
            return None
        matches: list[AdmissionIntent] = []
        for path in sorted(self._intent_root.glob("*.json")):
            scoped_key = path.stem
            if len(scoped_key) != 64:
                raise AdmissionRecoveryError("admission intent filename is invalid")
            # Intent replacement is atomic; the read-only port must not acquire
            # a writer lock that could invert a caller's admission lock order.
            intent = self._load_intent_locked(scoped_key)
            if intent is not None and intent.execution_id == execution_id:
                matches.append(intent)
        if len(matches) > 1:
            raise AdmissionRecoveryError(
                "TaskExecution has multiple durable AdmissionIntent mappings"
            )
        if not matches:
            return None
        intent = matches[0]
        if self.task_store.has_live_task(execution_id):
            try:
                projections = self.task_store._read_projections_in_scope(
                    execution_id
                )
                if projections is None:
                    projections = self.task_store.canonical_projections(execution_id)
                projection, _inbox = projections
            except (LedgerConflictError, LedgerSealedError) as error:
                raise AdmissionRecoveryError(
                    "admission settings cannot bind to the live Task"
                ) from error
            task = projection.task_execution
            if (
                task is None
                or task.admission_task_settings_sha256
                != intent.task_settings_snapshot.snapshot_sha256
            ):
                raise AdmissionRecoveryError(
                    "admission settings differ from the canonical Task"
                )
        return AdmissionSnapshot(
            execution_id=intent.execution_id,
            request_sha256=intent.request_sha256,
            request=intent.request,
            title_snapshot=intent.title_snapshot,
            task_settings_snapshot=intent.task_settings_snapshot,
        )

    def _archive_intent_locked(self, intent: AdmissionIntent, reason: str) -> None:
        path = self._intent_path(intent.scoped_external_idempotency_key)
        if not path.exists():
            return
        self._history_root.mkdir(parents=True, exist_ok=True)
        digest = hashlib.sha256(
            f"{intent.request_sha256}\0{reason}".encode("utf-8")
        ).hexdigest()
        destination = self._history_root / (
            f"{intent.scoped_external_idempotency_key}-{intent.admission_ordinal}-{digest[:16]}.json"
        )
        os.replace(path, destination)

    def _fault(self, stage: str, execution_id: str) -> None:
        if self.fault_injector is not None:
            self.fault_injector(stage, execution_id)

    def authenticate_origin(self, origin: TaskOriginEnvelope) -> TaskOriginEnvelope:
        """Validate a trusted adapter origin for admission and standard Task reads."""

        try:
            trusted = self.origin_authenticator.authenticate(origin)
        except Exception as exc:
            raise AdmissionAuthenticationError("trusted origin authentication failed") from exc
        if (
            trusted.envelope_kind != "trusted_task_origin"
            or not trusted.authenticated
            or trusted.owner != origin.owner
            or trusted.origin_kind != origin.origin_kind
            or trusted.caller_ref != origin.caller_ref
        ):
            raise AdmissionAuthenticationError(
                "origin authenticator changed stable authority facts"
            )
        return trusted

    def submit(
        self,
        request: TaskSubmitRequest,
        *,
        origin: TaskOriginEnvelope,
        agent_authority_namespace: str | None = None,
    ) -> TaskSubmitResponse:
        with self._startup_gate.runtime_fence():
            return self._submit_unfenced(
                request,
                origin=origin,
                agent_authority_namespace=agent_authority_namespace,
            )

    def _submit_unfenced(
        self,
        request: TaskSubmitRequest,
        *,
        origin: TaskOriginEnvelope,
        agent_authority_namespace: str | None,
    ) -> TaskSubmitResponse:
        trusted = self.authenticate_origin(origin)
        namespace = agent_authority_namespace or trusted.owner.owner_namespace
        scope = admission_scope(
            agent_authority_namespace=namespace,
            origin=trusted,
            request=request,
        )
        scoped_key = canonical_sha256(scope)
        request_digest = canonical_sha256(request)
        with _CrossProcessFileLock(self._lock_path(scoped_key)):
            durable_record = self._load_record_locked(scoped_key)
            if type(durable_record) is RetiredAdmissionMarker:
                if durable_record.scope != scope:
                    raise AdmissionRecoveryError(
                        "retired admission marker scope conflicts"
                    )
                if durable_record.request_sha256 != request_digest:
                    raise AdmissionConflictError(
                        "idempotency scope is already bound to another request"
                    )
                return durable_record.admitted_response
            intent = (
                durable_record
                if type(durable_record) is AdmissionIntent
                else None
            )
            if intent is not None and intent.request_sha256 != request_digest:
                reservation = self.identity_allocator.main_reservation_by_external_key(
                    namespace=namespace,
                    scoped_external_idempotency_key=scoped_key,
                )
                if (
                    intent.admitted_response is not None
                    or reservation is not None
                    or self.task_store.has_live_task(intent.execution_id)
                ):
                    raise AdmissionConflictError(
                        "idempotency scope is already bound to another request"
                    )
                self._archive_intent_locked(intent, "superseded-before-binding")
                self.scheduler.abandon_admission_ordinal(
                    scoped_key, intent.admission_ordinal
                )
                intent = None
            if intent is None:
                title = self.title_resolver.resolve_title(request, trusted)
                if title.task_port_ref != request.task_port_ref:
                    raise AdmissionConflictError(
                        "registered Task-port resolver returned another port"
                    )
                try:
                    current_settings = self.task_settings_provider()
                    if self.task_settings_preflight is not None:
                        self.task_settings_preflight(current_settings)
                    task_settings = AdmissionTaskSettingsSnapshot.from_settings(
                        current_settings
                    )
                except AdmissionError:
                    raise
                except Exception as error:
                    raise AdmissionConflictError(
                        "admission Task settings could not be frozen"
                    ) from error
                at = self._now_ms()
                ordinal = self.scheduler.reserve_admission_ordinal(scoped_key)
                intent = AdmissionIntent(
                    scoped_external_idempotency_key=scoped_key,
                    scope=scope,
                    request_sha256=request_digest,
                    request=request,
                    trusted_origin=trusted,
                    execution_id=_execution_id(
                        scoped_key,
                        self._runtime_instance_ref,
                    ),
                    admission_ordinal=ordinal,
                    title_snapshot=title,
                    task_settings_snapshot=task_settings,
                    created_at_unix_ms=at,
                    updated_at_unix_ms=at,
                )
                self._save_intent_locked(intent)
                self._fault("after_intent_commit", intent.execution_id)
            elif intent.scope != scope:
                raise AdmissionConflictError("durable AdmissionIntent scope conflicts")
            if intent.admitted_response is not None:
                return intent.admitted_response
            return self._continue_intent_locked(intent)

    def _continue_intent_locked(
        self,
        intent: AdmissionIntent,
        *,
        startup_source_head_sha256: str | None = None,
    ) -> TaskSubmitResponse:
        namespace = intent.scope.agent_authority_namespace
        scoped_key = intent.scoped_external_idempotency_key
        reservation = self.identity_allocator.main_reservation_by_external_key(
            namespace=namespace,
            scoped_external_idempotency_key=scoped_key,
        )
        try:
            if reservation is None:
                reserve = (
                    self.identity_allocator.reserve_main
                    if startup_source_head_sha256 is None
                    else self.identity_allocator._reserve_main_for_startup
                )
                reserve_arguments = {
                    "namespace": namespace,
                    "task_execution_id": intent.execution_id,
                    "scoped_external_idempotency_key": scoped_key,
                    "catalog": self.name_catalog.snapshots_for_allocator(
                        pool=NamePool.MAIN
                    ),
                    "wall_clock": self._wall_clock(),
                    "reserved_at_unix_ms": intent.created_at_unix_ms,
                }
                if startup_source_head_sha256 is not None:
                    reserve_arguments["source_head_sha256"] = (
                        startup_source_head_sha256
                    )
                reservation = reserve(**reserve_arguments)
                self._fault("after_reservation", intent.execution_id)
        except NamePoolExhaustedError:
            self._archive_intent_locked(intent, "name-pool-exhausted")
            if startup_source_head_sha256 is None:
                self.scheduler.abandon_admission_ordinal(
                    scoped_key, intent.admission_ordinal
                )
            else:
                self.scheduler._abandon_admission_ordinal_for_startup(
                    scoped_key,
                    intent.admission_ordinal,
                    task_execution_id=intent.execution_id,
                    source_head_sha256=startup_source_head_sha256,
                )
            retry_at = self._now_ms() + POOL_EXHAUSTION_RETRY_DELAY_MS
            return TaskSubmitResponse(
                schema_version="2.0",
                operation="llm.task.submit.result",
                caller_idempotency_key=intent.request.caller_idempotency_key,
                task_port_ref=intent.request.task_port_ref,
                disposition=TaskSubmitDisposition.AGENT_NAME_POOL_EXHAUSTED,
                admitted=False,
                idempotency_key_bound=False,
                retryable=True,
                retry_after_unix_ms=retry_at,
                execution_id=None,
                main_agent_identity=None,
                main_name_snapshot=None,
                title_snapshot=None,
                error=ErrorEnvelope(
                    code="agent_name_pool_exhausted",
                    message="No MainAgent name is currently available.",
                    retryable=True,
                    details={},
                    cause_ref=None,
                ),
            )
        assert reservation is not None
        if (
            reservation.task_execution_id != intent.execution_id
            or reservation.scoped_external_idempotency_key != scoped_key
        ):
            raise AdmissionConflictError("allocator reservation conflicts with AdmissionIntent")

        if (
            reservation.published_to_task_ledger
            and self._task_authority_is_closed(intent.execution_id)
        ):
            assert reservation.published_task_ledger_sequence is not None
            response = self._admitted_response(intent, reservation)
            self._save_intent_locked(
                intent.model_copy(
                    update={
                        "reservation_id": reservation.reservation_id,
                        "task_ledger_sequence": (
                            reservation.published_task_ledger_sequence
                        ),
                        "admitted_response": response,
                        "updated_at_unix_ms": max(
                            intent.updated_at_unix_ms, self._now_ms()
                        ),
                    }
                )
            )
            return response

        task_sequence = self._publish_task_aggregate(
            intent,
            reservation,
            startup_source_head_sha256=startup_source_head_sha256,
        )
        self._fault("after_task_publication", intent.execution_id)
        if startup_source_head_sha256 is None:
            published = self.identity_allocator.mark_published(
                namespace=namespace,
                reservation_id=reservation.reservation_id,
                task_ledger_sequence=task_sequence,
                task_store=self.task_store,
                committed_at_unix_ms=intent.created_at_unix_ms,
            )
        else:
            published = self.identity_allocator._mark_published_for_startup(
                namespace=namespace,
                reservation_id=reservation.reservation_id,
                task_execution_id=intent.execution_id,
                task_ledger_sequence=task_sequence,
                task_store=self.task_store,
                source_head_sha256=startup_source_head_sha256,
                committed_at_unix_ms=intent.created_at_unix_ms,
            )
        self._fault("after_allocator_publication", intent.execution_id)
        response = self._admitted_response(intent, published)
        admitted_intent = intent.model_copy(
            update={
                "reservation_id": published.reservation_id,
                "task_ledger_sequence": task_sequence,
                "admitted_response": response,
                "updated_at_unix_ms": max(intent.updated_at_unix_ms, self._now_ms()),
            }
        )
        self._save_intent_locked(admitted_intent)
        self._fault("after_admitted_intent_commit", intent.execution_id)
        self._enqueue_if_mutable(
            admitted_intent,
            startup_source_head_sha256=startup_source_head_sha256,
        )
        self._fault("after_response_commit", intent.execution_id)
        return response

    def _task_authority_is_closed(self, execution_id: str) -> bool:
        if not self.task_store.has_live_task(execution_id):
            if FinalLedgerStore(self.data_root).load_record(execution_id) is not None:
                return True
            raise AdmissionRecoveryError(
                "published admission lacks both live Task and FinalLedger authority"
            )
        if FinalLedgerStore(self.data_root).load_record(execution_id) is not None:
            return True
        try:
            projection, _inbox = self.task_store.canonical_projections(execution_id)
        except (LedgerConflictError, LedgerSealedError):
            if FinalLedgerStore(self.data_root).load_record(execution_id) is not None:
                return True
            if not self.task_store.has_live_task(execution_id):
                raise AdmissionRecoveryError(
                    "published admission lost live Task authority without FinalLedger"
                )
            raise
        task = projection.task_execution
        if task is None:
            raise AdmissionRecoveryError(
                "published admission lacks canonical TaskExecution"
            )
        return bool(
            task.lifecycle_state is TaskLifecycleState.TERMINAL
            or task.final_ledger_record_id is not None
        )

    def _enqueue_if_mutable(
        self,
        intent: AdmissionIntent,
        *,
        startup_source_head_sha256: str | None = None,
    ) -> None:
        if self._task_authority_is_closed(intent.execution_id):
            return
        try:
            if startup_source_head_sha256 is None:
                self.scheduler.enqueue_admitted(
                    intent.execution_id,
                    scoped_key=intent.scoped_external_idempotency_key,
                    admission_ordinal=intent.admission_ordinal,
                )
            else:
                self.scheduler._enqueue_admitted_for_startup(
                    intent.execution_id,
                    scoped_key=intent.scoped_external_idempotency_key,
                    admission_ordinal=intent.admission_ordinal,
                    source_head_sha256=startup_source_head_sha256,
                )
        except (LedgerConflictError, LedgerSealedError):
            if self._task_authority_is_closed(intent.execution_id):
                return
            raise

    def _publish_task_aggregate(
        self,
        intent: AdmissionIntent,
        reservation: IdentityReservation,
        *,
        startup_source_head_sha256: str | None = None,
    ) -> int:
        task, main = self._initial_task_and_main(intent, reservation)
        at = reservation.reserved_at_unix_ms
        owner = reservation.identity.as_ref()
        events = (
            LedgerEvent.create(
                event_id=_intent_event_id("admit-task", intent.scoped_external_idempotency_key),
                event_type=TASK_SNAPSHOT_EVENT,
                payload=task.model_dump(mode="json"),
                task_execution_id=intent.execution_id,
                agent_owner=owner,
                occurred_at_unix_ms=at,
            ),
            LedgerEvent.create(
                event_id=_intent_event_id("admit-main", intent.scoped_external_idempotency_key),
                event_type=MAIN_AGENT_SNAPSHOT_EVENT,
                payload=main.model_dump(mode="json"),
                task_execution_id=intent.execution_id,
                agent_owner=owner,
                occurred_at_unix_ms=at,
            ),
        )
        if startup_source_head_sha256 is None:
            transaction = self.task_store.commit(
                intent.execution_id,
                events,
                expected_sequence=0,
                expected_generation=0,
                new_generation=0,
                idempotency_key=(
                    f"admit-{intent.scoped_external_idempotency_key}"
                ),
                committed_at_unix_ms=at,
            )
        else:
            transaction = self.task_store._commit_admission_recovery(
                intent.execution_id,
                events,
                expected_sequence=0,
                expected_generation=0,
                new_generation=0,
                idempotency_key=(
                    f"admit-{intent.scoped_external_idempotency_key}"
                ),
                committed_at_unix_ms=at,
                source_head_sha256=startup_source_head_sha256,
            )
        return transaction.sequence

    @staticmethod
    def _initial_task_and_main(
        intent: AdmissionIntent,
        reservation: IdentityReservation,
    ) -> tuple[TaskExecution, MainAgent]:
        at = reservation.reserved_at_unix_ms
        task = TaskExecution(
            schema_version="2.0",
            execution_id=intent.execution_id,
            external_task_ref=intent.request.external_task_ref,
            caller_idempotency_key=intent.request.caller_idempotency_key,
            task_port_ref=intent.request.task_port_ref,
            owner=intent.trusted_origin.owner,
            origin=intent.trusted_origin,
            agent_authority_namespace=intent.scope.agent_authority_namespace,
            main_agent_identity=reservation.identity,
            admission_task_settings_sha256=(
                intent.task_settings_snapshot.snapshot_sha256
            ),
            goal=intent.request.goal,
            acceptance_contract=intent.request.acceptance_contract,
            lifecycle_state=TaskLifecycleState.QUEUED,
            terminal_disposition=None,
            phase=TaskPhase.INITIALIZING,
            generation=0,
            ledger_sequence=1,
            current_plan_revision_id=None,
            open_consultation_request_id=None,
            final_ledger_record_id=None,
            created_at_unix_ms=at,
            updated_at_unix_ms=at,
        )
        main = MainAgent(
            schema_version="2.0",
            task_execution_id=intent.execution_id,
            task_port_ref=intent.request.task_port_ref,
            identity=reservation.identity,
            name_lease=reservation.name_lease,
            title_snapshot=intent.title_snapshot,
            state=AgentLogicalState.READY,
            current_session_id=None,
            current_generation=0,
            created_at_unix_ms=at,
            updated_at_unix_ms=at,
        )
        return task, main

    @staticmethod
    def _admitted_response(
        intent: AdmissionIntent,
        reservation: IdentityReservation,
    ) -> TaskSubmitResponse:
        return TaskSubmitResponse(
            schema_version="2.0",
            operation="llm.task.submit.result",
            caller_idempotency_key=intent.request.caller_idempotency_key,
            task_port_ref=intent.request.task_port_ref,
            disposition=TaskSubmitDisposition.ADMITTED,
            admitted=True,
            idempotency_key_bound=True,
            retryable=False,
            retry_after_unix_ms=None,
            execution_id=intent.execution_id,
            main_agent_identity=reservation.identity,
            main_name_snapshot=reservation.name_lease.name_snapshot,
            title_snapshot=intent.title_snapshot,
            error=None,
        )

    @staticmethod
    def _intent_authority_sha256(intent: AdmissionIntent) -> str:
        return canonical_sha256(
            {
                "scoped_external_idempotency_key": (
                    intent.scoped_external_idempotency_key
                ),
                "scope": intent.scope.model_dump(mode="json"),
                "request_sha256": intent.request_sha256,
                "request": intent.request.model_dump(mode="json"),
                "trusted_origin": intent.trusted_origin.model_dump(mode="json"),
                "execution_id": intent.execution_id,
                "admission_ordinal": intent.admission_ordinal,
                "title_snapshot": intent.title_snapshot.model_dump(mode="json"),
                "task_settings_snapshot": (
                    intent.task_settings_snapshot.model_dump(mode="json")
                ),
                "created_at_unix_ms": intent.created_at_unix_ms,
            }
        )

    def _publication_receipt_locked(
        self,
        *,
        intent: AdmissionIntent,
        reservation: IdentityReservation,
    ) -> _AdmissionPublicationReceipt:
        evidence = reservation.publication_evidence
        if not isinstance(evidence, TaskIdentityPublicationEvidence):
            raise AdmissionRecoveryError(
                "new Main admission lacks exact Task publication evidence"
            )
        transactions = self.task_store.read_transactions(intent.execution_id)
        if (
            evidence.task_execution_id != intent.execution_id
            or evidence.ledger_sequence != 1
            or len(transactions) != 1
            or transactions[0].sequence != 1
            or transactions[0].generation != 0
            or transactions[0].transaction_sha256 != evidence.transaction_sha256
        ):
            raise AdmissionRecoveryError(
                "new admission Task head advanced beyond its exact publication"
            )
        durable_evidence = self.task_store.identity_publication_evidence(
            intent.execution_id,
            ledger_sequence=1,
            identity=reservation.identity,
            name_lease=reservation.name_lease,
        )
        if durable_evidence != evidence:
            raise AdmissionRecoveryError(
                "allocator and Task publication evidence disagree"
            )
        initial_task, initial_main = self._initial_task_and_main(intent, reservation)
        initial_task_sha256 = canonical_sha256(initial_task)
        initial_main_sha256 = canonical_sha256(initial_main)
        if (
            evidence.task_snapshot_payload_sha256 != initial_task_sha256
            or evidence.main_agent_snapshot_payload_sha256
            != initial_main_sha256
        ):
            raise AdmissionRecoveryError(
                "new admission publication differs from its initial Task/Main snapshots"
            )
        return _AdmissionPublicationReceipt(
            task_execution_id=intent.execution_id,
            scoped_external_idempotency_key=(
                intent.scoped_external_idempotency_key
            ),
            intent_authority_sha256=self._intent_authority_sha256(intent),
            reservation_id=reservation.reservation_id,
            publication_evidence=evidence,
            first_transaction_generation=transactions[0].generation,
            initial_task_snapshot_sha256=initial_task_sha256,
            initial_main_agent_snapshot_sha256=initial_main_sha256,
            task_directory_identity_sha256=(
                self.task_store._task_directory_identity(intent.execution_id)
            ),
        )

    def _validate_publication_receipt(
        self,
        receipt: _AdmissionPublicationReceipt,
    ) -> None:
        scoped_key = receipt.scoped_external_idempotency_key
        with _CrossProcessFileLock(self._lock_path(scoped_key)):
            intent = self._load_intent_locked(scoped_key)
            if (
                intent is None
                or intent.execution_id != receipt.task_execution_id
                or intent.reservation_id != receipt.reservation_id
                or intent.admitted_response is None
                or intent.admitted_response.execution_id != receipt.task_execution_id
                or self._intent_authority_sha256(intent)
                != receipt.intent_authority_sha256
            ):
                raise AdmissionRecoveryError(
                    "admission publication receipt lost its durable intent binding"
                )
            reservation = self.identity_allocator.main_reservation_by_external_key(
                namespace=intent.scope.agent_authority_namespace,
                scoped_external_idempotency_key=scoped_key,
            )
            if (
                reservation is None
                or reservation.reservation_id != receipt.reservation_id
                or not reservation.published_to_task_ledger
                or reservation.publication_evidence != receipt.publication_evidence
            ):
                raise AdmissionRecoveryError(
                    "admission publication receipt lost allocator authority"
                )
            current = self._publication_receipt_locked(
                intent=intent,
                reservation=reservation,
            )
            if current != receipt:
                raise AdmissionRecoveryError(
                    "admission publication receipt authority changed"
                )

    def _startup_recovery_source_head_sha256(self) -> str:
        facts: list[dict[str, str]] = []
        if not self._intent_root.exists():
            return canonical_sha256(facts)
        for path in sorted(self._intent_root.glob("*.json")):
            scoped_key = path.stem
            with _CrossProcessFileLock(self._lock_path(scoped_key)):
                intent = self._load_intent_locked(scoped_key)
            if intent is not None:
                facts.append(
                    {
                        "scoped_key": scoped_key,
                        "intent_sha256": canonical_sha256(intent),
                    }
                )
        return canonical_sha256(facts)

    def _startup_pending_execution_ids(self) -> tuple[str, ...]:
        execution_ids: list[str] = []
        if not self._intent_root.exists():
            return ()
        for path in sorted(self._intent_root.glob("*.json")):
            scoped_key = path.stem
            with _CrossProcessFileLock(self._lock_path(scoped_key)):
                intent = self._load_intent_locked(scoped_key)
            if intent is not None and intent.admitted_response is None:
                execution_ids.append(intent.execution_id)
        return tuple(execution_ids)

    def _startup_intent_execution_ids(self) -> tuple[str, ...]:
        execution_ids: list[str] = []
        if not self._intent_root.exists():
            return ()
        for path in sorted(self._intent_root.glob("*.json")):
            scoped_key = path.stem
            with _CrossProcessFileLock(self._lock_path(scoped_key)):
                intent = self._load_intent_locked(scoped_key)
            if intent is not None:
                execution_ids.append(intent.execution_id)
        return tuple(execution_ids)

    def _recover_pending_with_publications(
        self,
        *,
        startup_source_head_sha256: str | None = None,
    ) -> _AdmissionRecoveryBatch:
        if startup_source_head_sha256 is None:
            with self._startup_gate.runtime_fence():
                return self._recover_pending_with_publications_unfenced(
                    startup_source_head_sha256=None
                )
        return self._recover_pending_with_publications_unfenced(
            startup_source_head_sha256=startup_source_head_sha256
        )

    def _recover_pending_with_publications_unfenced(
        self,
        *,
        startup_source_head_sha256: str | None,
    ) -> _AdmissionRecoveryBatch:
        if (
            startup_source_head_sha256 is not None
            and self._startup_recovery_source_head_sha256()
            != startup_source_head_sha256
        ):
            raise AdmissionRecoveryError(
                "startup admission source head changed"
            )
        if not self._intent_root.exists():
            return _AdmissionRecoveryBatch(responses=(), publications=())
        responses: list[TaskSubmitResponse] = []
        publications: list[_AdmissionPublicationReceipt] = []
        for path in sorted(self._intent_root.glob("*.json")):
            scoped_key = path.stem
            if len(scoped_key) != 64:
                raise AdmissionRecoveryError("admission intent filename is invalid")
            with _CrossProcessFileLock(self._lock_path(scoped_key)):
                intent = self._load_intent_locked(scoped_key)
                if intent is None:
                    continue
                recovery_fence = (
                    nullcontext()
                    if startup_source_head_sha256 is None
                    else self._startup_gate.recovery_mutation_fence(
                        operation="admission.intent.recover",
                        target_ref=intent.execution_id,
                        source_head_sha256=startup_source_head_sha256,
                    )
                )
                with recovery_fence:
                    if intent.admitted_response is not None:
                        self._enqueue_if_mutable(
                            intent,
                            startup_source_head_sha256=(
                                startup_source_head_sha256
                            ),
                        )
                        responses.append(intent.admitted_response)
                        continue
                    before = (
                        self.identity_allocator.main_reservation_by_external_key(
                            namespace=intent.scope.agent_authority_namespace,
                            scoped_external_idempotency_key=scoped_key,
                        )
                    )
                    was_published = bool(
                        before is not None and before.published_to_task_ledger
                    )
                    response = self._continue_intent_locked(
                        intent,
                        startup_source_head_sha256=(
                            startup_source_head_sha256
                        ),
                    )
                    responses.append(response)
                    after = (
                        self.identity_allocator.main_reservation_by_external_key(
                            namespace=intent.scope.agent_authority_namespace,
                            scoped_external_idempotency_key=scoped_key,
                        )
                    )
                    if (
                        not was_published
                        and after is not None
                        and after.published_to_task_ledger
                    ):
                        publications.append(
                            self._publication_receipt_locked(
                                intent=intent,
                                reservation=after,
                            )
                        )
        return _AdmissionRecoveryBatch(
            responses=tuple(responses),
            publications=tuple(publications),
        )

    def recover_pending(self) -> tuple[TaskSubmitResponse, ...]:
        return self._recover_pending_with_publications().responses


class _LegacyB04StartupRecoveryCoordinator:
    """Run final/retention recovery before any mutable B04 authority resumes."""

    def __init__(
        self,
        *,
        final_store: FinalLedgerStore,
        task_store: TaskExecutionStore,
        admission: AdmissionController,
        scheduler: DurableMainScheduler,
        lease_manager: MainSessionLeaseManager,
    ) -> None:
        roots = {
            _canonical_root(final_store.data_root),
            _canonical_root(task_store.data_root),
            admission.data_root,
            scheduler.data_root,
            lease_manager.data_root,
        }
        if len(roots) != 1:
            raise AdmissionRecoveryError("startup recovery stores use different roots")
        self.final_store = final_store
        self.task_store = task_store
        self.admission = admission
        self.scheduler = scheduler
        self.lease_manager = lease_manager
        self._startup_authority_lock_path = (
            task_store.task_lock_root / "startup-authority.lock"
        )

    @contextmanager
    def startup_authority(self) -> Iterator[object]:
        """Hold the same-root single-writer lease through startup handoff."""

        startup_root = self._startup_authority_lock_path.parent
        try:
            if (
                self.task_store._is_redirected_path(startup_root)
                or not startup_root.is_dir()
                or startup_root.resolve(strict=True) != startup_root.absolute()
                or startup_root.parent != self.task_store.task_root
                or self.task_store._is_redirected_path(
                    self._startup_authority_lock_path
                )
            ):
                raise AdmissionRecoveryError(
                    "startup authority fence is not directly contained"
                )
        except AdmissionRecoveryError:
            raise
        except OSError as exc:
            raise AdmissionRecoveryError(
                "startup authority fence cannot be inspected"
            ) from exc
        with _CrossProcessFileLock(self._startup_authority_lock_path):
            lease = _B04StartupAuthorityLease(self)
            try:
                yield lease
            finally:
                lease.release()

    def _require_startup_authority(self, authority: object | None) -> None:
        if not (
            isinstance(authority, _B04StartupAuthorityLease)
            and authority.is_held_by(self)
        ):
            raise AdmissionRecoveryError(
                "startup recovery requires a held same-root startup authority lease"
            )

    def _capture_startup_authority(self) -> _StartupAuthoritySnapshot:
        execution_ids = self.task_store.list_live_execution_ids()
        executions: list[_StartupExecutionAuthority] = []
        for execution_id in execution_ids:
            (
                fingerprint,
                lifecycle_state,
                task_final_record_id,
                durable_final_record_id,
            ) = self.task_store._startup_authority_snapshot(execution_id)
            executions.append(
                _StartupExecutionAuthority(
                    task_execution_id=execution_id,
                    fingerprint=fingerprint,
                    lifecycle_state=lifecycle_state,
                    task_final_record_id=task_final_record_id,
                    durable_final_record_id=durable_final_record_id,
                )
            )
        confirmed_execution_ids = self.task_store.list_live_execution_ids()
        if confirmed_execution_ids != execution_ids:
            raise _StartupAuthorityChanged(
                "live TaskExecution inventory changed while it was captured"
            )
        return _StartupAuthoritySnapshot(
            execution_ids=execution_ids,
            executions=tuple(executions),
        )

    @staticmethod
    def _authority_blockers(
        expected: _StartupAuthoritySnapshot,
        current: _StartupAuthoritySnapshot | None,
    ) -> tuple[B04StartupRecoveryBlocker, ...]:
        expected_by_id = {
            item.task_execution_id: item for item in expected.executions
        }
        current_by_id = (
            {item.task_execution_id: item for item in current.executions}
            if current is not None
            else {}
        )
        changed_ids = {
            *expected_by_id.keys(),
            *current_by_id.keys(),
        }
        changed_ids = {
            execution_id
            for execution_id in changed_ids
            if expected_by_id.get(execution_id) != current_by_id.get(execution_id)
        }
        if not changed_ids:
            changed_ids = {"startup-authority"}
        blockers: list[B04StartupRecoveryBlocker] = []
        for execution_id in sorted(changed_ids):
            item = current_by_id.get(execution_id) or expected_by_id.get(execution_id)
            blockers.append(
                B04StartupRecoveryBlocker(
                    blocker_kind="authority_changed_during_recovery",
                    task_execution_id=execution_id,
                    lifecycle_state=(
                        item.lifecycle_state if item is not None else None
                    ),
                    final_record_id=(
                        (
                            item.durable_final_record_id
                            or item.task_final_record_id
                        )
                        if item is not None
                        else None
                    ),
                )
            )
        return tuple(blockers)

    def _revalidate_startup_authority(
        self,
        expected: _StartupAuthoritySnapshot,
    ) -> tuple[
        _StartupAuthoritySnapshot | None,
        tuple[B04StartupRecoveryBlocker, ...],
    ]:
        try:
            current = self._capture_startup_authority()
        except (_StartupAuthorityChanged, StoreError, OSError, ValueError):
            return None, self._authority_blockers(expected, None)
        if current != expected:
            return current, self._authority_blockers(expected, current)
        return current, ()

    def _adopt_admission_authority(
        self,
        expected: _StartupAuthoritySnapshot,
        admissions: tuple[TaskSubmitResponse, ...],
    ) -> tuple[
        _StartupAuthoritySnapshot | None,
        tuple[B04StartupRecoveryBlocker, ...],
    ]:
        try:
            current = self._capture_startup_authority()
        except (_StartupAuthorityChanged, StoreError, OSError, ValueError):
            return None, self._authority_blockers(expected, None)
        expected_by_id = {
            item.task_execution_id: item for item in expected.executions
        }
        current_by_id = {
            item.task_execution_id: item for item in current.executions
        }
        admitted_execution_ids = {
            response.execution_id
            for response in admissions
            if response.execution_id is not None
        }
        unauthorized_change = False
        for execution_id, expected_item in expected_by_id.items():
            if current_by_id.get(execution_id) != expected_item:
                unauthorized_change = True
                break
        if not unauthorized_change:
            for execution_id in current_by_id.keys() - expected_by_id.keys():
                item = current_by_id[execution_id]
                if (
                    execution_id not in admitted_execution_ids
                    or item.lifecycle_state is None
                    or item.lifecycle_state is TaskLifecycleState.TERMINAL
                    or item.durable_final_record_id is not None
                ):
                    unauthorized_change = True
                    break
        if unauthorized_change:
            return current, self._authority_blockers(expected, current)
        return current, ()

    @staticmethod
    def _blocked_result(
        *,
        retention: tuple[str, ...],
        finalizations: tuple[object, ...],
        authority: _StartupAuthoritySnapshot,
        mutable_candidates: tuple[str, ...],
        recovered_tasks: tuple[str, ...],
        blockers: tuple[B04StartupRecoveryBlocker, ...],
        admissions: tuple[TaskSubmitResponse, ...] = (),
        leases: tuple[object, ...] = (),
        completed_recovery_phases: tuple[str, ...] = (),
    ) -> dict[str, object]:
        blocked_execution_ids = tuple(
            dict.fromkeys(blocker.task_execution_id for blocker in blockers)
        )
        return {
            "retention_record_ids": retention,
            "finalizations": finalizations,
            "live_inventory_execution_ids": authority.execution_ids,
            "mutable_task_execution_ids": recovered_tasks,
            "pending_mutable_task_execution_ids": tuple(
                execution_id
                for execution_id in mutable_candidates
                if execution_id not in recovered_tasks
            ),
            "skipped_finalized_execution_ids": blocked_execution_ids,
            "startup_blockers": blockers,
            "startup_ready": False,
            "admission_responses": admissions,
            "scheduler": None,
            "leases": leases,
            "completed_recovery_phases": completed_recovery_phases,
        }

    def recover(
        self,
        mutable_execution_ids: Iterable[str] | None = None,
        *,
        startup_authority: object | None = None,
    ) -> dict[str, object]:
        self._require_startup_authority(startup_authority)
        retention: tuple[str, ...] = ()
        finalizations = self.final_store.recover_finalizations(task_store=self.task_store)
        try:
            authority = self._capture_startup_authority()
        except (_StartupAuthorityChanged, StoreError, OSError, ValueError):
            authority = _StartupAuthoritySnapshot(execution_ids=(), executions=())
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=(),
                recovered_tasks=(),
                blockers=self._authority_blockers(authority, None),
                completed_recovery_phases=("retention", "finalizations"),
            )
        inventory_execution_ids = authority.execution_ids
        if mutable_execution_ids is not None:
            supplied_execution_ids = tuple(mutable_execution_ids)
            if (
                any(not isinstance(item, str) for item in supplied_execution_ids)
                or len(set(supplied_execution_ids)) != len(supplied_execution_ids)
                or set(supplied_execution_ids) != set(inventory_execution_ids)
            ):
                raise AdmissionRecoveryError(
                    "supplied startup TaskExecution IDs do not equal the canonical live inventory"
                )

        mutable_candidates: list[str] = []
        blockers: list[B04StartupRecoveryBlocker] = []
        for item in authority.executions:
            execution_id = item.task_execution_id
            if item.durable_final_record_id is not None:
                blockers.append(
                    B04StartupRecoveryBlocker(
                        blocker_kind="finalized_live_cleanup_pending",
                        task_execution_id=execution_id,
                        lifecycle_state=item.lifecycle_state,
                        final_record_id=item.durable_final_record_id,
                    )
                )
                continue
            if item.lifecycle_state is None:
                blockers.append(
                    B04StartupRecoveryBlocker(
                        blocker_kind="missing_task_snapshot",
                        task_execution_id=execution_id,
                    )
                )
                continue
            if item.lifecycle_state is TaskLifecycleState.TERMINAL:
                blockers.append(
                    B04StartupRecoveryBlocker(
                        blocker_kind="terminal_finalization_pending",
                        task_execution_id=execution_id,
                        lifecycle_state=item.lifecycle_state,
                        final_record_id=item.task_final_record_id,
                    )
                )
                continue
            mutable_candidates.append(execution_id)

        recovered_tasks: list[str] = []
        if not blockers:
            for execution_id in mutable_candidates:
                try:
                    self.task_store.recover_task(execution_id)
                except LedgerConflictError:
                    _current, changed = self._revalidate_startup_authority(authority)
                    blockers.extend(
                        changed
                        or (
                            B04StartupRecoveryBlocker(
                                blocker_kind="authority_changed_during_recovery",
                                task_execution_id=execution_id,
                            ),
                        )
                    )
                    break
                recovered_tasks.append(execution_id)

        if blockers:
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=tuple(mutable_candidates),
                recovered_tasks=tuple(recovered_tasks),
                blockers=tuple(blockers),
                completed_recovery_phases=("retention", "finalizations"),
            )

        _current, blockers_after_mutable = self._revalidate_startup_authority(authority)
        if blockers_after_mutable:
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=tuple(mutable_candidates),
                recovered_tasks=tuple(recovered_tasks),
                blockers=blockers_after_mutable,
                completed_recovery_phases=(
                    "retention",
                    "finalizations",
                    "mutable_tasks",
                ),
            )

        admissions = self.admission.recover_pending()
        admitted_authority, blockers_after_admission = self._adopt_admission_authority(
            authority,
            admissions,
        )
        if blockers_after_admission or admitted_authority is None:
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=admitted_authority or authority,
                mutable_candidates=tuple(mutable_candidates),
                recovered_tasks=tuple(recovered_tasks),
                blockers=(
                    blockers_after_admission
                    or self._authority_blockers(authority, None)
                ),
                admissions=admissions,
                completed_recovery_phases=(
                    "retention",
                    "finalizations",
                    "mutable_tasks",
                    "admission",
                ),
            )
        authority = admitted_authority
        _current, blockers_before_scheduler = self._revalidate_startup_authority(
            authority
        )
        if blockers_before_scheduler:
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=tuple(mutable_candidates),
                recovered_tasks=tuple(recovered_tasks),
                blockers=blockers_before_scheduler,
                admissions=admissions,
                completed_recovery_phases=(
                    "retention",
                    "finalizations",
                    "mutable_tasks",
                    "admission",
                ),
            )
        scheduler = self.scheduler.recover()
        _current, blockers_after_scheduler = self._revalidate_startup_authority(
            authority
        )
        if blockers_after_scheduler:
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=tuple(mutable_candidates),
                recovered_tasks=tuple(recovered_tasks),
                blockers=blockers_after_scheduler,
                admissions=admissions,
                completed_recovery_phases=(
                    "retention",
                    "finalizations",
                    "mutable_tasks",
                    "admission",
                    "scheduler",
                ),
            )
        _current, blockers_before_leases = self._revalidate_startup_authority(authority)
        if blockers_before_leases:
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=tuple(mutable_candidates),
                recovered_tasks=tuple(recovered_tasks),
                blockers=blockers_before_leases,
                admissions=admissions,
                completed_recovery_phases=(
                    "retention",
                    "finalizations",
                    "mutable_tasks",
                    "admission",
                    "scheduler",
                ),
            )
        leases = self.lease_manager.recover(tuple(recovered_tasks))
        _current, blockers_after_leases = self._revalidate_startup_authority(authority)
        if blockers_after_leases:
            return self._blocked_result(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=tuple(mutable_candidates),
                recovered_tasks=tuple(recovered_tasks),
                blockers=blockers_after_leases,
                admissions=admissions,
                leases=leases,
                completed_recovery_phases=(
                    "retention",
                    "finalizations",
                    "mutable_tasks",
                    "admission",
                    "scheduler",
                    "leases",
                ),
            )
        return {
            "retention_record_ids": retention,
            "finalizations": finalizations,
            "live_inventory_execution_ids": authority.execution_ids,
            "mutable_task_execution_ids": tuple(recovered_tasks),
            "pending_mutable_task_execution_ids": (),
            "skipped_finalized_execution_ids": (),
            "startup_blockers": (),
            "startup_ready": True,
            "admission_responses": admissions,
            "scheduler": scheduler,
            "leases": leases,
            "completed_recovery_phases": (
                "retention",
                "finalizations",
                "mutable_tasks",
                "admission",
                "scheduler",
                "leases",
            ),
        }


class B04StartupRecoveryCoordinator:
    """Lease-bound, single-consumption startup recovery and scheduler handoff."""

    __slots__ = (
        "_sealed",
        "admission",
        "final_store",
        "finalization_resolver",
        "lease_manager",
        "scheduler",
        "task_store",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        final_store: FinalLedgerStore,
        task_store: TaskExecutionStore,
        admission: AdmissionController,
        scheduler: DurableMainScheduler,
        lease_manager: MainSessionLeaseManager,
        finalization_resolver: object | None = None,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        roots = {
            _canonical_root(final_store.data_root),
            _canonical_root(task_store.data_root),
            admission.data_root,
            scheduler.data_root,
            lease_manager.data_root,
        }
        if len(roots) != 1:
            raise AdmissionRecoveryError("startup recovery stores use different roots")
        self.final_store = final_store
        self.task_store = task_store
        self.admission = admission
        self.scheduler = scheduler
        self.lease_manager = lease_manager
        if finalization_resolver is not None:
            from .kernel import _kernel_finalization_resolver_is_exact

            if not _kernel_finalization_resolver_is_exact(
                finalization_resolver,
                task_store=task_store,
                lifecycle=lease_manager.lifecycle,
                final_store=final_store,
                identity_allocator=admission.identity_allocator,
            ):
                raise AdmissionRecoveryError(
                    "startup finalization resolver is not kernel-owned"
                )
        self.finalization_resolver = finalization_resolver

        task_store._register_b04_startup_coordinator(self)
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise AdmissionRecoveryError("startup coordinator composition is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("startup coordinator cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("startup coordinator cannot be copied")

    def __reduce__(self):
        raise TypeError("startup coordinator cannot be serialized")

    def _candidate_verifier_for_startup(self):
        resolver = self.finalization_resolver
        from .kernel import _kernel_finalization_resolver_is_exact

        if resolver is None or not _kernel_finalization_resolver_is_exact(
            resolver,
            task_store=self.task_store,
            lifecycle=self.lease_manager.lifecycle,
            final_store=self.final_store,
            identity_allocator=self.admission.identity_allocator,
        ):
            raise AdmissionRecoveryError(
                "durable FinalLedger candidates require the original kernel authority resolver"
            )
        return resolver.verify_candidate

    def _candidate_session_releaser_for_startup(self):
        resolver = self.finalization_resolver
        from .kernel import _kernel_finalization_resolver_is_exact

        if resolver is None or not _kernel_finalization_resolver_is_exact(
            resolver,
            task_store=self.task_store,
            lifecycle=self.lease_manager.lifecycle,
            final_store=self.final_store,
            identity_allocator=self.admission.identity_allocator,
        ):
            raise AdmissionRecoveryError(
                "durable FinalLedger candidates require the original kernel session releaser"
            )
        return resolver.release_candidate_session

    def _b04_official_startup_pipeline(
        self,
        request: object,
        *,
        run_phase: Callable[..., object],
        request_handoff: Callable[..., None],
        startup_epoch: int,
        startup_nonce: str,
        startup_in_progress_record_sha256: str,
    ) -> B04StartupRecoveryResult:
        """Class-defined pipeline invoked only by the exact registered Task store."""

        if (
            type(request) is not _B04StartupPipelineRequest
            or (
                request.mutable_execution_ids is not None
                and (
                    type(request.mutable_execution_ids) is not tuple
                    or any(
                        type(item) is not str
                        for item in request.mutable_execution_ids
                    )
                )
            )
        ):
            raise AdmissionRecoveryError(
                "registered startup pipeline request is not official"
            )
        scope = self._require_startup_authority(request.scope)
        lease = _B04StartupAuthorityLease(
            self,
            run_phase=run_phase,
            request_handoff=request_handoff,
            startup_epoch=startup_epoch,
            startup_nonce=startup_nonce,
            in_progress_record_sha256=startup_in_progress_record_sha256,
            _capability=_B04_STARTUP_CAPABILITY,
        )
        downstream_port: _B04BoundStartupDownstreamRecoveryPort | None = None
        composition = request.downstream_port
        if (
            type(composition) is B04StartupDownstreamRecoveryPort
            and composition._coordinator is self
            and composition._scope is scope
            and composition._root == self.task_store.data_root
            and not composition._consumed
        ):
            composition._consumed = True
            downstream_port = _B04BoundStartupDownstreamRecoveryPort(
                coordinator=self,
                lease=lease,
                root=self.task_store.data_root,
                adapters=composition._adapters,
                close_previous_tasks=request.close_previous_tasks,
            )
        try:
            preparation = type(self)._prepare_official(
                self,
                lease,
                request.mutable_execution_ids,
            )
            downstream = type(self)._recover_downstream_official(
                self,
                preparation,
                downstream_port=downstream_port,
            )
            return type(self)._complete_handoff_official(
                self, downstream, close_previous_tasks=request.close_previous_tasks
            )
        finally:
            lease.release()

    def _read_open_effect_obligations(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[_B04DownstreamObligation, ...]:
        obligations: list[_B04DownstreamObligation] = []
        for execution_id in execution_ids:
            view = self.lease_manager.lifecycle.read_lifecycle_view(execution_id)
            for authorization in view.open_effect_start_authorizations:
                source_head = authorization.authorized_head_transaction_sha256
                if source_head is None:
                    raise AdmissionRecoveryError(
                        "open effect authorization has no canonical source head"
                    )
                obligations.append(
                    _B04DownstreamObligation(
                        data_root=self.task_store.data_root,
                        task_execution_id=execution_id,
                        obligation_ref=authorization.authorization_payload_sha256,
                        source_head_transaction_sha256=source_head,
                        authority_sha256=canonical_sha256(authorization),
                    )
                )
        return tuple(obligations)

    def _compose_downstream_recovery_port(
        self,
        *,
        startup_authority: object,
        effect_queue: object,
        provider_recovery_port: object,
        b09_gateways: Mapping[str, object],
        b08_controllers: Mapping[str, object],
    ) -> B04StartupDownstreamRecoveryPort:
        """Seal exact managed provider/B09/B08 recovery components for one lease."""

        scope = self._require_startup_authority(startup_authority)
        adapters = (
            _B04OpenEffectRecoveryAdapter(self, effect_queue),
            _B04ProviderAttemptRecoveryAdapter(self, provider_recovery_port),
            _B04B09AttemptRecoveryAdapter(self, b09_gateways),
            _B04B08RecoveryAdapter(self, b08_controllers),
        )
        return B04StartupDownstreamRecoveryPort(
            coordinator=self,
            scope=scope,
            root=self.task_store.data_root,
            adapters=adapters,
            _capability=_B04_DOWNSTREAM_COMPOSITION_CAPABILITY,
        )

    @contextmanager
    def startup_authority(self) -> Iterator[object]:
        with self.task_store._b04_registered_startup_scope(self) as scope:
            yield scope

    def _require_startup_authority(
        self, authority: object | None
    ) -> object:
        try:
            self.task_store._b04_validate_registered_startup_scope(
                self,
                authority,
            )
        except StoreError as exc:
            raise AdmissionRecoveryError(
                "startup recovery requires the currently held same-root authority"
            ) from exc
        return authority

    def _capture_startup_authority_once(self) -> _StartupAuthoritySnapshot:
        execution_ids = self.task_store.list_live_execution_ids()
        executions: list[_StartupExecutionAuthority] = []
        for execution_id in execution_ids:
            (
                fingerprint,
                lifecycle_state,
                task_final_record_id,
                durable_final_record_id,
            ) = self.task_store._startup_authority_snapshot(execution_id)
            executions.append(
                _StartupExecutionAuthority(
                    task_execution_id=execution_id,
                    fingerprint=fingerprint,
                    lifecycle_state=lifecycle_state,
                    task_final_record_id=task_final_record_id,
                    durable_final_record_id=durable_final_record_id,
                )
            )
        if self.task_store.list_live_execution_ids() != execution_ids:
            raise _StartupAuthorityChanged(
                "live TaskExecution inventory changed during snapshot capture"
            )
        return _StartupAuthoritySnapshot(
            execution_ids=execution_ids,
            executions=tuple(executions),
        )

    def _capture_startup_authority(self) -> _StartupAuthoritySnapshot:
        # Two complete folds make each item part of one stable cut rather than
        # trusting an early item after later paths have been inspected.
        first = self._capture_startup_authority_once()
        second = self._capture_startup_authority_once()
        if first != second:
            raise _StartupAuthorityChanged(
                "canonical startup authority changed during consistent-cut capture"
            )
        return second

    @staticmethod
    def _authority_blockers(
        expected: _StartupAuthoritySnapshot,
        current: _StartupAuthoritySnapshot | None,
        *,
        diagnostic: str | None = None,
    ) -> tuple[B04StartupRecoveryBlocker, ...]:
        expected_by_id = {
            item.task_execution_id: item for item in expected.executions
        }
        current_by_id = (
            {item.task_execution_id: item for item in current.executions}
            if current is not None
            else {}
        )
        changed_ids = {
            execution_id
            for execution_id in {*expected_by_id, *current_by_id}
            if expected_by_id.get(execution_id) != current_by_id.get(execution_id)
        }
        if not changed_ids:
            changed_ids = {"startup-authority"}
        blockers: list[B04StartupRecoveryBlocker] = []
        for execution_id in sorted(changed_ids):
            item = current_by_id.get(execution_id) or expected_by_id.get(execution_id)
            blockers.append(
                B04StartupRecoveryBlocker(
                    blocker_kind="authority_changed_during_recovery",
                    task_execution_id=execution_id,
                    lifecycle_state=(item.lifecycle_state if item else None),
                    final_record_id=(
                        item.durable_final_record_id or item.task_final_record_id
                        if item
                        else None
                    ),
                    diagnostic=(diagnostic[:2_048] if diagnostic else None),
                )
            )
        return tuple(blockers)

    @staticmethod
    def _classify_authority(
        authority: _StartupAuthoritySnapshot,
    ) -> tuple[tuple[str, ...], tuple[B04StartupRecoveryBlocker, ...]]:
        mutable: list[str] = []
        blockers: list[B04StartupRecoveryBlocker] = []
        for item in authority.executions:
            if item.durable_final_record_id is not None:
                blockers.append(
                    B04StartupRecoveryBlocker(
                        blocker_kind="finalized_live_cleanup_pending",
                        task_execution_id=item.task_execution_id,
                        lifecycle_state=item.lifecycle_state,
                        final_record_id=item.durable_final_record_id,
                    )
                )
            elif item.lifecycle_state is None:
                blockers.append(
                    B04StartupRecoveryBlocker(
                        blocker_kind="missing_task_snapshot",
                        task_execution_id=item.task_execution_id,
                    )
                )
            elif item.lifecycle_state is TaskLifecycleState.TERMINAL:
                blockers.append(
                    B04StartupRecoveryBlocker(
                        blocker_kind="terminal_finalization_pending",
                        task_execution_id=item.task_execution_id,
                        lifecycle_state=item.lifecycle_state,
                        final_record_id=item.task_final_record_id,
                    )
                )
            else:
                mutable.append(item.task_execution_id)
        return tuple(mutable), tuple(blockers)

    def _adopt_admission_publications(
        self,
        expected: _StartupAuthoritySnapshot,
        batch: _AdmissionRecoveryBatch,
    ) -> tuple[
        _StartupAuthoritySnapshot | None,
        tuple[B04StartupRecoveryBlocker, ...],
    ]:
        try:
            receipts = {
                receipt.task_execution_id: receipt for receipt in batch.publications
            }
            if len(receipts) != len(batch.publications):
                raise AdmissionRecoveryError(
                    "admission recovery returned duplicate publication receipts"
                )
            for receipt in batch.publications:
                self.admission._validate_publication_receipt(receipt)
            current = self._capture_startup_authority()
            expected_by_id = {
                item.task_execution_id: item for item in expected.executions
            }
            current_by_id = {
                item.task_execution_id: item for item in current.executions
            }
            if any(
                current_by_id.get(execution_id) != item
                for execution_id, item in expected_by_id.items()
            ):
                raise _StartupAuthorityChanged(
                    "existing Task authority changed during admission recovery"
                )
            new_ids = current_by_id.keys() - expected_by_id.keys()
            if new_ids != receipts.keys():
                raise _StartupAuthorityChanged(
                    "new Task inventory is not exactly authorized by this recovery"
                )
            for execution_id in new_ids:
                item = current_by_id[execution_id]
                if (
                    item.lifecycle_state is None
                    or item.lifecycle_state is TaskLifecycleState.TERMINAL
                    or item.task_final_record_id is not None
                    or item.durable_final_record_id is not None
                    or self.task_store._task_directory_identity(execution_id)
                    != receipts[execution_id].task_directory_identity_sha256
                ):
                    raise _StartupAuthorityChanged(
                        "new admission authority is terminal, finalized, or replaced"
                    )
            return current, ()
        except (
            AdmissionRecoveryError,
            StoreError,
            OSError,
            ValueError,
            _StartupAuthorityChanged,
        ) as exc:
            return None, self._authority_blockers(
                expected,
                None,
                diagnostic=str(exc),
            )

    @staticmethod
    def _result(
        data: _StartupPreparedData,
        *,
        startup_state: Literal["blocked", "handoff_complete"],
        scheduler: object | None = None,
        leases: tuple[object, ...] = (),
        quarantined_obligations: tuple[B04StartupQuarantinedObligation, ...] = (),
    ) -> B04StartupRecoveryResult:
        return B04StartupRecoveryResult(
            startup_state=startup_state,
            retention_record_ids=data.retention,
            finalizations=data.finalizations,
            live_inventory_execution_ids=data.authority.execution_ids,
            mutable_task_execution_ids=data.recovered_tasks,
            pending_mutable_task_execution_ids=tuple(
                execution_id
                for execution_id in data.mutable_candidates
                if execution_id not in data.recovered_tasks
            ),
            startup_blockers=data.blockers,
            admission_responses=data.admissions,
            scheduler=scheduler,
            leases=leases,
            completed_recovery_phases=data.completed_phases,
            quarantined_obligations=quarantined_obligations,
        )

    def _prepare_official(
        self,
        lease: _B04StartupAuthorityLease,
        mutable_execution_ids: Iterable[str] | None = None,
    ) -> B04StartupPreparation:
        lease.transition("acquired", "preparing")
        retention: tuple[str, ...] = ()
        finalizations: tuple[object, ...] = ()
        authority = _StartupAuthoritySnapshot(execution_ids=(), executions=())
        mutable_candidates: tuple[str, ...] = ()
        recovered_tasks: list[str] = []
        admissions: tuple[TaskSubmitResponse, ...] = ()
        blockers: tuple[B04StartupRecoveryBlocker, ...] = ()
        phases: list[str] = []
        try:
            retention = lease.run_phase(
                phase="retention",
                binding_payload={"root": str(self.task_store.data_root)},
                source_head_payload={"cleanup": "weekly-driver"},
                runner_ref="weekly_retention_owned_by_task_driver",
                runner=lambda: (),
            )
            phases.append("retention")

            finalization_source_head = (
                self.final_store._startup_finalization_source_head_sha256(
                    task_store=self.task_store
                )
            )
            finalization_records = self.final_store.list_records()
            finalization_candidates = self.final_store.list_final_candidates()
            finalization_execution_ids = tuple(
                sorted(
                    {
                        *(item.task_execution_id for item in finalization_records),
                        *(
                            item.task_execution_id
                            for item in finalization_candidates
                        ),
                    }
                )
            )
            candidate_verifier = None
            candidate_session_releaser = None
            if finalization_candidates:
                candidate_verifier = self._candidate_verifier_for_startup()
                candidate_session_releaser = (
                    self._candidate_session_releaser_for_startup()
                )

            def finalization_runner():
                values = {
                    "task_store": self.task_store,
                    "source_head_sha256": finalization_source_head,
                }
                if finalization_candidates:
                    values.update(
                        lifecycle_controller=self.lease_manager.lifecycle,
                        identity_allocator=self.admission.identity_allocator,
                        candidate_verifier=candidate_verifier,
                        candidate_session_releaser=candidate_session_releaser,
                    )
                return self.final_store._recover_finalizations_for_startup(**values)

            finalizations = lease.run_phase(
                phase="finalizations",
                binding_payload={"root": str(self.task_store.data_root)},
                source_head_payload={
                    "canonical_source_head_sha256": finalization_source_head,
                },
                runner_ref="FinalLedgerStore._recover_finalizations_for_startup",
                runner=finalization_runner,
                mutation_grants=(
                    _StartupMutationGrant(
                        operation="final.finalizations.recover",
                        target_ref=self.final_store._startup_target_ref(),
                        source_head_sha256=finalization_source_head,
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="lifecycle.effect.recover",
                            target_ref=candidate.candidate_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for candidate in finalization_candidates
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="task.finalization.seal",
                            target_ref=execution_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for execution_id in finalization_execution_ids
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="identity.finalization.release",
                            target_ref=execution_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for execution_id in finalization_execution_ids
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="task.finalization.delete",
                            target_ref=execution_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for execution_id in finalization_execution_ids
                    ),
                ),
            )
            phases.append("finalizations")

            authority = lease.run_phase(
                phase="live_inventory",
                binding_payload={"root": str(self.task_store.data_root)},
                source_head_payload={
                    "startup_record_sha256": (
                        lease._in_progress_record_sha256
                    ),
                },
                runner_ref="B04StartupRecoveryCoordinator._capture_startup_authority",
                runner=self._capture_startup_authority,
            )
            phases.append("live_inventory")
            if mutable_execution_ids is not None:
                supplied = tuple(mutable_execution_ids)
                if (
                    any(not isinstance(item, str) for item in supplied)
                    or len(set(supplied)) != len(supplied)
                    or set(supplied) != set(authority.execution_ids)
                ):
                    raise AdmissionRecoveryError(
                        "supplied startup TaskExecution IDs do not equal the canonical live inventory"
                    )
            mutable_candidates, blockers = self._classify_authority(authority)
            if not blockers:
                mutable_source_heads = {
                    item.task_execution_id: item.fingerprint
                    for item in authority.executions
                    if item.task_execution_id in mutable_candidates
                }

                def recover_mutable_tasks_runner():
                    reports = []
                    for execution_id in mutable_candidates:
                        reports.append(
                            self.task_store._recover_task_for_startup(
                                execution_id,
                                source_head_sha256=mutable_source_heads[
                                    execution_id
                                ],
                            )
                        )
                    return tuple(reports)

                lease.run_phase(
                    phase="mutable_tasks",
                    binding_payload={
                        "task_execution_ids": list(mutable_candidates),
                    },
                    source_head_payload=mutable_source_heads,
                    runner_ref="TaskExecutionStore._recover_task_for_startup",
                    runner=recover_mutable_tasks_runner,
                    mutation_grants=tuple(
                        _StartupMutationGrant(
                            operation="task.recover",
                            target_ref=execution_id,
                            source_head_sha256=mutable_source_heads[execution_id],
                        )
                        for execution_id in mutable_candidates
                    ),
                )
                recovered_tasks.extend(mutable_candidates)
                current = self._capture_startup_authority()
                if current != authority:
                    blockers = self._authority_blockers(authority, current)
                else:
                    phases.append("mutable_tasks")
            if not blockers:
                admission_source_head = (
                    self.admission._startup_recovery_source_head_sha256()
                )
                pending_execution_ids = (
                    self.admission._startup_pending_execution_ids()
                )
                intent_execution_ids = (
                    self.admission._startup_intent_execution_ids()
                )

                def admission_runner():
                    return self.admission._recover_pending_with_publications(
                        startup_source_head_sha256=admission_source_head
                    )

                batch = lease.run_phase(
                    phase="admission",
                    binding_payload={
                        "execution_ids": list(authority.execution_ids),
                    },
                    source_head_payload={
                        "canonical_source_head_sha256": admission_source_head,
                    },
                    runner_ref="AdmissionController._recover_pending_with_publications",
                    runner=admission_runner,
                    mutation_grants=(
                        *(
                            _StartupMutationGrant(
                                operation="admission.intent.recover",
                                target_ref=execution_id,
                                source_head_sha256=admission_source_head,
                            )
                            for execution_id in intent_execution_ids
                        ),
                        *(
                            grant
                            for execution_id in pending_execution_ids
                            for grant in (
                                _StartupMutationGrant(
                                    operation="task.admission.recover",
                                    target_ref=execution_id,
                                    source_head_sha256=admission_source_head,
                                ),
                                _StartupMutationGrant(
                                    operation="identity.admission.reserve",
                                    target_ref=execution_id,
                                    source_head_sha256=admission_source_head,
                                ),
                                _StartupMutationGrant(
                                    operation="identity.admission.publish",
                                    target_ref=execution_id,
                                    source_head_sha256=admission_source_head,
                                ),
                            )
                        ),
                        *(
                            grant
                            for execution_id in intent_execution_ids
                            for grant in (
                                _StartupMutationGrant(
                                    operation="scheduler.admission.enqueue",
                                    target_ref=execution_id,
                                    source_head_sha256=admission_source_head,
                                ),
                                _StartupMutationGrant(
                                    operation="scheduler.admission.abandon",
                                    target_ref=execution_id,
                                    source_head_sha256=admission_source_head,
                                ),
                            )
                        )
                    ),
                )
                admissions = batch.responses
                adopted, blockers = self._adopt_admission_publications(
                    authority,
                    batch,
                )
                if adopted is not None and not blockers:
                    authority = adopted
                    mutable_candidates, blockers = self._classify_authority(authority)
                    recovered_tasks = list(mutable_candidates)
                    phases.append("admission")
        except AdmissionRecoveryError as exc:
            lease._phase = "prepared"
            if str(exc).startswith("supplied startup TaskExecution IDs"):
                raise
            blockers = (
                B04StartupRecoveryBlocker(
                    blocker_kind="startup_inventory_corrupt",
                    task_execution_id="startup-authority",
                    diagnostic=str(exc)[:2_048],
                ),
            )
        except _StartupAuthorityChanged as exc:
            blockers = self._authority_blockers(
                authority,
                None,
                diagnostic=str(exc),
            )
        except (StoreError, OSError, ValueError):
            blockers = (
                B04StartupRecoveryBlocker(
                    blocker_kind="startup_inventory_corrupt",
                    task_execution_id="startup-authority",
                    diagnostic=traceback.format_exc(limit=8)[-2_048:],
                ),
            )
        lease._phase = "prepared"
        return B04StartupPreparation(
            coordinator=self,
            lease=lease,
            data=_StartupPreparedData(
                retention=retention,
                finalizations=finalizations,
                authority=authority,
                mutable_candidates=mutable_candidates,
                recovered_tasks=tuple(recovered_tasks),
                blockers=blockers,
                admissions=admissions,
                completed_phases=tuple(phases),
            ),
            _capability=_B04_STARTUP_CAPABILITY,
        )

    def _consume_preparation(
        self, preparation: object
    ) -> tuple[_B04StartupAuthorityLease, _StartupPreparedData]:
        if (
            not isinstance(preparation, B04StartupPreparation)
            or preparation._coordinator is not self
            or preparation._consumed
        ):
            raise AdmissionRecoveryError(
                "startup preparation is forged or already consumed"
            )
        lease = preparation._lease
        if not lease.is_held_by(self):
            raise AdmissionRecoveryError(
                "startup preparation lost its official pipeline authority"
            )
        lease.transition("prepared", "downstream_running")
        preparation._consumed = True
        return lease, preparation._data

    def _recover_downstream_official(
        self,
        preparation: B04StartupPreparation,
        *,
        downstream_port: _B04BoundStartupDownstreamRecoveryPort | None,
    ) -> B04StartupDownstreamRecovery:
        lease, data = self._consume_preparation(preparation)
        blockers = list(data.blockers)
        authority = data.authority
        phases = list(data.completed_phases)
        if not blockers and (
            type(downstream_port) is not _B04BoundStartupDownstreamRecoveryPort
            or downstream_port._coordinator is not self
            or downstream_port._lease is not lease
        ):
            blockers.append(
                B04StartupRecoveryBlocker(
                    blocker_kind="downstream_recovery_not_composed",
                    task_execution_id="startup-authority",
                    diagnostic=(
                        "open effect, provider, B09 Attempt, and B08 saga/outbox recovery port is required"
                    ),
                )
            )
        for phase in _B04_DOWNSTREAM_PHASES:
            if blockers or downstream_port is None:
                break
            try:
                downstream_port.run_phase(
                    phase,
                    authority.execution_ids,
                    authority,
                )
                current = self._capture_startup_authority()
                if current.execution_ids != authority.execution_ids:
                    raise _StartupAuthorityChanged(
                        f"{phase} changed the physical Task inventory"
                    )
                authority = current
                phases.append(phase)
            except Exception as exc:
                blockers.append(
                    B04StartupRecoveryBlocker(
                        blocker_kind="downstream_recovery_failed",
                        task_execution_id="startup-authority",
                        diagnostic=f"{phase}: {exc}"[:2_048],
                    )
                )
        lease.transition("downstream_running", "downstream_complete")
        return B04StartupDownstreamRecovery(
            coordinator=self,
            lease=lease,
            data=_StartupPreparedData(
                retention=data.retention,
                finalizations=data.finalizations,
                authority=authority,
                mutable_candidates=data.mutable_candidates,
                recovered_tasks=data.recovered_tasks,
                blockers=tuple(blockers),
                admissions=data.admissions,
                completed_phases=tuple(phases),
            ),
            downstream_port=(
                downstream_port
                if type(downstream_port)
                is _B04BoundStartupDownstreamRecoveryPort
                else None
            ),
            _capability=_B04_STARTUP_CAPABILITY,
        )

    def _consume_downstream(
        self, downstream: object
    ) -> tuple[
        _B04StartupAuthorityLease,
        _StartupPreparedData,
        _B04BoundStartupDownstreamRecoveryPort | None,
    ]:
        if (
            not isinstance(downstream, B04StartupDownstreamRecovery)
            or downstream._coordinator is not self
            or downstream._consumed
        ):
            raise AdmissionRecoveryError(
                "startup downstream recovery is forged or already consumed"
            )
        lease = downstream._lease
        if not lease.is_held_by(self):
            raise AdmissionRecoveryError(
                "startup downstream result lost official pipeline authority"
            )
        lease.transition("downstream_complete", "completing")
        downstream._consumed = True
        return lease, downstream._data, downstream._downstream_port

    def _complete_handoff_official(
        self,
        downstream: B04StartupDownstreamRecovery,
        *,
        close_previous_tasks: bool = False,
    ) -> B04StartupRecoveryResult:
        lease, data, downstream_port = self._consume_downstream(downstream)
        if data.blockers:
            lease._phase = "blocked"
            return self._result(data, startup_state="blocked")
        authority = data.authority
        phases = list(data.completed_phases)
        blockers: tuple[B04StartupRecoveryBlocker, ...] = ()
        scheduler_snapshot: object | None = None
        leases: tuple[object, ...] = ()
        finalizations = data.finalizations
        downstream_receipts: tuple[_B04DownstreamClosureReceipt, ...] = ()
        try:
            if downstream_port is None:
                raise AdmissionRecoveryError(
                    "startup downstream recovery is not composed"
                )
            downstream_receipts = downstream_port.verify_complete(
                authority.execution_ids
            )
            finalization_source_head = (
                self.final_store._startup_finalization_source_head_sha256(
                    task_store=self.task_store
                )
            )
            finalization_records = self.final_store.list_records()
            finalization_candidates = self.final_store.list_final_candidates()
            finalization_execution_ids = tuple(
                sorted(
                    {
                        *(item.task_execution_id for item in finalization_records),
                        *(
                            item.task_execution_id
                            for item in finalization_candidates
                        ),
                    }
                )
            )
            candidate_verifier = None
            candidate_session_releaser = None
            if finalization_candidates:
                candidate_verifier = self._candidate_verifier_for_startup()
                candidate_session_releaser = (
                    self._candidate_session_releaser_for_startup()
                )

            def finalization_sweep_runner():
                values = {
                    "task_store": self.task_store,
                    "source_head_sha256": finalization_source_head,
                }
                if finalization_candidates:
                    values.update(
                        lifecycle_controller=self.lease_manager.lifecycle,
                        identity_allocator=self.admission.identity_allocator,
                        candidate_verifier=candidate_verifier,
                        candidate_session_releaser=candidate_session_releaser,
                    )
                return self.final_store._recover_finalizations_for_startup(**values)

            sweep = lease.run_phase(
                phase="finalization_sweep",
                binding_payload={
                    "execution_ids": list(authority.execution_ids),
                },
                source_head_payload={
                    "canonical_source_head_sha256": finalization_source_head,
                },
                runner_ref="FinalLedgerStore._recover_finalizations_for_startup.sweep",
                runner=finalization_sweep_runner,
                mutation_grants=(
                    _StartupMutationGrant(
                        operation="final.finalizations.recover",
                        target_ref=self.final_store._startup_target_ref(),
                        source_head_sha256=finalization_source_head,
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="lifecycle.effect.recover",
                            target_ref=candidate.candidate_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for candidate in finalization_candidates
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="task.finalization.seal",
                            target_ref=execution_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for execution_id in finalization_execution_ids
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="identity.finalization.release",
                            target_ref=execution_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for execution_id in finalization_execution_ids
                    ),
                    *(
                        _StartupMutationGrant(
                            operation="task.finalization.delete",
                            target_ref=execution_id,
                            source_head_sha256=finalization_source_head,
                        )
                        for execution_id in finalization_execution_ids
                    ),
                ),
            )
            finalizations = (*finalizations, *sweep)
            phases.append("finalization_sweep")
            current = self._capture_startup_authority()
            if not set(current.execution_ids).issubset(authority.execution_ids):
                raise _StartupAuthorityChanged(
                    "finalization sweep introduced a new TaskExecution"
                )
            mutable, residual = self._classify_authority(current)
            if residual:
                blockers = residual
            else:
                authority = current

                confirmed = lease.run_phase(
                    phase="canonical_revalidation",
                    binding_payload={
                        "expected_authority_sha256": (
                            _B04BoundStartupDownstreamRecoveryPort._authority_sha256(
                                authority
                            )
                        ),
                    },
                    source_head_payload={
                        item.task_execution_id: item.fingerprint
                        for item in authority.executions
                    },
                    runner_ref=(
                        "B04StartupRecoveryCoordinator._capture_startup_authority.final"
                    ),
                    runner=self._capture_startup_authority,
                )
                if confirmed != authority:
                    raise _StartupAuthorityChanged(
                        "final canonical startup revalidation changed"
                    )
                phases.append("canonical_revalidation")
                scheduler_source_head = (
                    self.scheduler._startup_recovery_source_head_sha256()
                )

                def scheduler_runner():
                    return self.scheduler._recover_for_startup(
                        source_head_sha256=scheduler_source_head,
                        retire_execution_ids=(
                            authority.execution_ids if close_previous_tasks else ()
                        ),
                    )

                scheduler_snapshot = lease.run_phase(
                    phase="scheduler",
                    binding_payload={
                        "execution_ids": list(authority.execution_ids),
                    },
                    source_head_payload={
                        "canonical_source_head_sha256": scheduler_source_head,
                        "task_authority": {
                            item.task_execution_id: item.fingerprint
                            for item in authority.executions
                        },
                    },
                    runner_ref="DurableMainScheduler._recover_for_startup",
                    runner=scheduler_runner,
                    mutation_grants=(
                        _StartupMutationGrant(
                            operation="scheduler.recover",
                            target_ref=self.scheduler._startup_target_ref(),
                            source_head_sha256=scheduler_source_head,
                        ),
                    ),
                )
                if self._capture_startup_authority() != authority:
                    raise _StartupAuthorityChanged(
                        "canonical authority changed during scheduler recovery"
                    )
                phases.append("scheduler")

                lease_source_heads = {
                    item.task_execution_id: item.fingerprint
                    for item in authority.executions
                    if item.task_execution_id in mutable
                }

                def lease_runner():
                    return self.lease_manager.recover(
                        mutable,
                        _startup_source_heads=lease_source_heads,
                    )

                leases = lease.run_phase(
                    phase="leases",
                    binding_payload={"execution_ids": list(mutable)},
                    source_head_payload=lease_source_heads,
                    runner_ref="MainSessionLeaseManager.recover",
                    runner=lease_runner,
                    mutation_grants=tuple(
                        _StartupMutationGrant(
                            operation="lease.recover",
                            target_ref=execution_id,
                            source_head_sha256=lease_source_heads[execution_id],
                        )
                        for execution_id in mutable
                    ),
                )
                if self._capture_startup_authority() != authority:
                    raise _StartupAuthorityChanged(
                        "canonical authority changed during lease recovery"
                    )
                phases.append("leases")
                downstream_receipts = downstream_port.verify_complete(
                    authority.execution_ids
                )
                if self._capture_startup_authority() != authority:
                    raise _StartupAuthorityChanged(
                        "canonical authority changed during final downstream verification"
                    )
        except (StoreError, AdmissionError, OSError, ValueError, _StartupAuthorityChanged) as exc:
            blockers = self._authority_blockers(
                authority,
                None,
                diagnostic=str(exc),
            )
            scheduler_snapshot = None
        completed_data = _StartupPreparedData(
            retention=data.retention,
            finalizations=finalizations,
            authority=authority,
            mutable_candidates=data.mutable_candidates,
            recovered_tasks=data.recovered_tasks,
            blockers=blockers,
            admissions=data.admissions,
            completed_phases=tuple(phases),
        )
        if blockers:
            lease._phase = "blocked"
            return self._result(completed_data, startup_state="blocked", leases=leases)
        final_inventory_json = canonical_json_bytes(
            [
                {
                    "task_execution_id": item.task_execution_id,
                    "fingerprint": item.fingerprint,
                    "lifecycle_state": (
                        item.lifecycle_state.value
                        if item.lifecycle_state is not None
                        else None
                    ),
                    "task_final_record_id": item.task_final_record_id,
                    "durable_final_record_id": item.durable_final_record_id,
                }
                for item in authority.executions
            ]
        )
        downstream_receipts_json = canonical_json_bytes(
            [
                {
                    "phase": receipt.phase,
                    "data_root_sha256": receipt.data_root_sha256,
                    "execution_ids_sha256": receipt.execution_ids_sha256,
                    "startup_epoch": receipt.startup_epoch,
                    "startup_nonce": receipt.startup_nonce,
                    "task_authority_sha256": receipt.task_authority_sha256,
                    "source_obligations_sha256": (
                        receipt.source_obligations_sha256
                    ),
                    "closed_obligation_refs": list(
                        receipt.closed_obligation_refs
                    ),
                    "quarantined_obligations": downstream_port._quarantine_body(receipt.quarantined_obligations),
                    "retirement_bindings_sha256": receipt.retirement_bindings_sha256,
                    "remaining_obligations_sha256": (
                        receipt.remaining_obligations_sha256
                    ),
                    "previous_receipt_sha256": (
                        receipt.previous_receipt_sha256
                    ),
                    "receipt_sha256": receipt.receipt_sha256,
                }
                for receipt in downstream_receipts
            ]
        )
        lease.request_handoff(
            expected_final_inventory_json=final_inventory_json,
            downstream_receipts_json=downstream_receipts_json,
        )
        lease._phase = "complete"
        return self._result(
            completed_data,
            startup_state="handoff_complete",
            scheduler=scheduler_snapshot,
            leases=leases,
            quarantined_obligations=tuple(item for receipt in downstream_receipts for item in receipt.quarantined_obligations),
        )

    def recover(
        self,
        mutable_execution_ids: Iterable[str] | None = None,
        *,
        startup_authority: object | None = None,
        downstream_port: B04StartupDownstreamRecoveryPort | None = None,
        _close_previous_tasks: bool = False,
    ) -> B04StartupRecoveryResult:
        scope = self._require_startup_authority(startup_authority)
        execution_ids = (
            None
            if mutable_execution_ids is None
            else tuple(mutable_execution_ids)
        )
        result = self.task_store._b04_run_registered_startup_pipeline(
            self,
            scope,
            _B04StartupPipelineRequest(
                mutable_execution_ids=execution_ids,
                scope=scope,
                downstream_port=downstream_port,
                close_previous_tasks=_close_previous_tasks,
            ),
        )
        if type(result) is not B04StartupRecoveryResult:
            raise AdmissionRecoveryError(
                "registered startup pipeline returned an invalid result"
            )
        return result


__all__ = [
    "ADMISSION_SCHEMA_VERSION",
    "AdmissionAuthenticationError",
    "AdmissionConflictError",
    "AdmissionController",
    "AdmissionError",
    "AdmissionIntent",
    "AdmissionRecoveryError",
    "RetiredAdmissionMarker",
    "AdmissionScope",
    "AdmissionSnapshot",
    "AdmissionSnapshotPort",
    "AdmissionTaskSettingsSnapshot",
    "B04StartupRecoveryCoordinator",
    "B04StartupRecoveryBlocker",
    "B04StartupRecoveryResult",
    "POOL_EXHAUSTION_RETRY_DELAY_MS",
    "TrustedOriginAuthenticator",
    "TrustedTaskPortTitleResolver",
    "admission_scope",
    "derive_scoped_external_idempotency_key",
]
