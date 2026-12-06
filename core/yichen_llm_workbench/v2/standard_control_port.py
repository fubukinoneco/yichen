from __future__ import annotations

from collections.abc import Callable, Iterator, Mapping
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass
from typing import Any

from pydantic import ValidationError

from .budget import (
    AdministrativeFuseDisposition,
    AdministrativeFuseRequest,
    B06Error,
    BudgetGovernor,
    BudgetLimitVector,
    ReservationTerminalState,
)
from .contracts import (
    BudgetSummary,
    BudgetVector,
    FinalLedgerRecord,
    FrameworkBudgetProjection,
    TaskLifecycleState,
    TaskLookupDisposition,
    canonical_json_bytes,
    canonical_sha256,
)
from .control_settings import (
    ControlSettingsError,
    ControlSettingsService,
    DurableSettingsApplyReceipt,
    SettingsAuthorityExceeded,
    SettingsIdempotencyConflict,
    SettingsModelUnavailable,
    SettingsPatchInvalid,
    SettingsReceiptCapacityExhausted,
    SettingsRevisionConflict,
)
from .lifecycle import (
    CANCEL_INTENT_EVENT,
    LifecycleCommandConflictError,
    LifecycleController,
    LifecycleError,
)
from .measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    BudgetMeasurement,
    RemainingBudgetVector,
)
from .scheduler import DurableMainScheduler, SchedulerError
from .artifacts import sanitize_projection_text
from .standard_port_contracts import (
    CONTROL_CATALOG_READ_AUTHORITY,
    CONTROL_DIAGNOSTICS_AUTHORITY,
    CONTROL_MANAGED_CATALOG_READ_AUTHORITY,
    CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY,
    CONTROL_MODEL_OPTIONS_READ_AUTHORITY,
    CONTROL_SETTINGS_READ_AUTHORITY,
    CONTROL_SETTINGS_WRITE_AUTHORITY,
    CONTROL_TASK_CANCEL_AUTHORITY,
    CONTROL_TASK_FUSE_AUTHORITY,
    CONTROL_TASK_OBSERVATION_READ_AUTHORITY,
    ControlCommandDescriptor,
    ControlCommandMode,
    ControlDisclosureClass,
    ControlDiagnosticView,
    ControlEffectBoundary,
    ControlRiskClass,
    ControlSettingsApplyDisposition,
    ControlTaskCancelDisposition,
    ControlTaskFuseDisposition,
    ControlTaskScope,
    MAX_CONTROL_MONITOR_ITEMS,
    StandardControlApplyRequest,
    StandardControlApplyResponse,
    StandardControlCatalogRequest,
    StandardControlCatalogResponse,
    StandardControlDiagnosticsCaptureRequest,
    StandardControlDiagnosticsCaptureResponse,
    StandardControlDiagnosticsRequest,
    StandardControlDiagnosticsResponse,
    StandardControlBudgetProjection,
    StandardControlChildProjection,
    StandardControlEffectAttemptProjection,
    StandardControlErrorSummaryProjection,
    StandardControlCallerGrant,
    StandardControlCommandReceiptProjection,
    StandardControlHealthProjection,
    StandardControlLedgerProjection,
    StandardControlMainAgentProjection,
    StandardControlManagedCatalogGetRequest,
    StandardControlManagedCatalogReconfigureRequest,
    StandardControlModelSettingsProjection,
    StandardControlRequest,
    StandardControlResponse,
    StandardControlSettingsProjection,
    StandardControlSettingChangeProjection,
    StandardControlSnapshotRequest,
    StandardControlSnapshotResponse,
    StandardControlTaskCancelRequest,
    StandardControlTaskCancelResponse,
    StandardControlTaskFuseRequest,
    StandardControlTaskFuseResponse,
    StandardControlTaskObservationGetRequest,
    StandardControlTaskObservationGetResponse,
    StandardControlTaskObservationListRequest,
    StandardControlTaskObservationListResponse,
    StandardControlTaskTranscriptRequest,
    StandardControlTaskTranscriptResponse,
    TranscriptHistoryState,
    StandardControlTaskProgressProjection,
    StandardControlTaskStateProjection,
    StandardControlTaskTimingProjection,
    StandardControlWorkerFailureProjection,
    StandardNameCatalogHealthProjection,
    StandardPortAuthorizationError,
    StandardPortError,
    StandardPortProtocolError,
    StandardObservedTaskSummary,
    StandardObservedTaskDelivery,
)
from .transcript import (
    TRANSCRIPT_READ_ERRORS,
    build_task_transcript,
    safe_transcript_read_failure,
    unavailable_task_transcript,
)
from .standard_task_port import StandardTaskPortService, _StandardTaskResolutionHints
from .standard_task_refs import final_public_task_ref, public_task_ref
from .store.final_records import FinalLedgerStore
from .store.projections import TaskProjection
from .store.store import LedgerConflictError, StoreError, TaskExecutionStore


CONTROL_COMMAND_CATALOG_REVISION = 3
HOST_MANAGED_CONTROL_COMMAND_REFS = frozenset(
    {
        "llm.control.managed-catalog.get",
        "llm.control.managed-catalog.reconfigure",
    }
)

CONTROL_COMMAND_DESCRIPTORS = (
    ControlCommandDescriptor(
        command_ref="llm.control.catalog",
        command_version="2.0",
        mode=ControlCommandMode.READ,
        risk=ControlRiskClass.LOW,
        required_authority_ref=CONTROL_CATALOG_READ_AUTHORITY,
        request_schema_ref="workbench.control.catalog.request.v2",
        response_schema_ref="workbench.control.catalog.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=(),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.NONE,),
        available=True,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.snapshot",
        command_version="2.0",
        mode=ControlCommandMode.READ,
        risk=ControlRiskClass.LOW,
        required_authority_ref=CONTROL_SETTINGS_READ_AUTHORITY,
        request_schema_ref="workbench.control.snapshot.request.v2",
        response_schema_ref="workbench.control.snapshot.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=(),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.NONE,),
        available=True,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.apply",
        command_version="2.0",
        mode=ControlCommandMode.MUTATE,
        risk=ControlRiskClass.HIGH,
        required_authority_ref=CONTROL_SETTINGS_WRITE_AUTHORITY,
        request_schema_ref="workbench.control.apply.request.v2",
        response_schema_ref="workbench.control.apply.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=(
            "logical-model-defaults",
            "main-child-slot-defaults",
            "context-compression-target",
            "agent-name-display-locale",
        ),
        expected_settings_revision_required=True,
        effect_boundaries=(
            ControlEffectBoundary.NEXT_TASK,
            ControlEffectBoundary.NEXT_ACQUISITION,
            ControlEffectBoundary.PROJECTION_ONLY,
        ),
        available=True,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.task.cancel",
        command_version="2.0",
        mode=ControlCommandMode.MUTATE,
        risk=ControlRiskClass.HIGH,
        required_authority_ref=CONTROL_TASK_CANCEL_AUTHORITY,
        request_schema_ref="workbench.control.task-cancel.request.v2",
        response_schema_ref="workbench.control.task-cancel.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=("owned-task-cancellation",),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.NEXT_CALL,),
        available=True,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.task.fuse",
        command_version="2.0",
        mode=ControlCommandMode.MUTATE,
        risk=ControlRiskClass.EMERGENCY,
        required_authority_ref=CONTROL_TASK_FUSE_AUTHORITY,
        request_schema_ref="workbench.control.task-fuse.request.v2",
        response_schema_ref="workbench.control.task-fuse.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=("owned-task-emergency-fuse",),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.IMMEDIATE_REVOKE,),
        available=True,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.diagnostics",
        command_version="2.0",
        mode=ControlCommandMode.READ,
        risk=ControlRiskClass.MODERATE,
        required_authority_ref=CONTROL_DIAGNOSTICS_AUTHORITY,
        request_schema_ref="workbench.control.diagnostics.request.v2",
        response_schema_ref="workbench.control.diagnostics.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=(),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.NONE,),
        available=True,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.diagnostics.capture",
        command_version="2.0",
        mode=ControlCommandMode.MUTATE,
        risk=ControlRiskClass.MODERATE,
        required_authority_ref=CONTROL_DIAGNOSTICS_AUTHORITY,
        request_schema_ref="workbench.control.diagnostics-capture.request.v2",
        response_schema_ref="workbench.control.diagnostics-capture.response.v2",
        beichen_disclosure_eligible=False,
        writable_scope=("bounded-memory-task-timing",),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.NEXT_TASK,),
        available=True,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.managed-catalog.get",
        command_version="2.0",
        mode=ControlCommandMode.READ,
        risk=ControlRiskClass.MODERATE,
        required_authority_ref=CONTROL_MANAGED_CATALOG_READ_AUTHORITY,
        request_schema_ref="workbench.control.managed-catalog-get.request.v2",
        response_schema_ref="workbench.control.managed-catalog-get.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=(),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.NONE,),
        available=False,
    ),
    ControlCommandDescriptor(
        command_ref="llm.control.managed-catalog.reconfigure",
        command_version="2.0",
        mode=ControlCommandMode.MUTATE,
        risk=ControlRiskClass.HIGH,
        required_authority_ref=CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY,
        request_schema_ref="workbench.control.managed-catalog-reconfigure.request.v2",
        response_schema_ref="workbench.control.managed-catalog-reconfigure.response.v2",
        beichen_disclosure_eligible=True,
        writable_scope=("managed-tool-skill-mcp-desired-catalog",),
        expected_settings_revision_required=False,
        effect_boundaries=(ControlEffectBoundary.ZERO_ACTIVE_REBUILD,),
        available=False,
    ),
)
_CONTROL_DESCRIPTORS_BY_OPERATION = {
    item.command_ref: item for item in CONTROL_COMMAND_DESCRIPTORS
}

_CONTROL_REQUEST_TYPES = {
    "llm.control.catalog": StandardControlCatalogRequest,
    "llm.control.snapshot": StandardControlSnapshotRequest,
    "llm.control.apply": StandardControlApplyRequest,
    "llm.control.task.cancel": StandardControlTaskCancelRequest,
    "llm.control.task.fuse": StandardControlTaskFuseRequest,
    "llm.control.diagnostics": StandardControlDiagnosticsRequest,
    "llm.control.diagnostics.capture": StandardControlDiagnosticsCaptureRequest,
    "llm.control.observation.task.list": StandardControlTaskObservationListRequest,
    "llm.control.observation.task.get": StandardControlTaskObservationGetRequest,
    "llm.control.observation.task.transcript": StandardControlTaskTranscriptRequest,
    "llm.control.managed-catalog.get": StandardControlManagedCatalogGetRequest,
    "llm.control.managed-catalog.reconfigure": (
        StandardControlManagedCatalogReconfigureRequest
    ),
}
_OBSERVATION_CONTROL_OPERATIONS = frozenset(
    {
        "llm.control.observation.task.list",
        "llm.control.observation.task.get",
        "llm.control.observation.task.transcript",
    }
)


def _public_error(
    code: str,
    message: str,
    *,
    retryable: bool = False,
) -> StandardPortError:
    return StandardPortError(code=code, message=message, retryable=retryable)


def control_caller_scope_sha256(caller: StandardControlCallerGrant) -> str:
    if type(caller) is not StandardControlCallerGrant:
        raise StandardPortAuthorizationError(
            _public_error(
                "control_port_unauthorized",
                "Control caller context was not issued by a trusted adapter.",
            )
        )
    return canonical_sha256(
        {
            "kind": "workbench-standard-control-scope.v1",
            "owner": caller.owner.model_dump(mode="json"),
            "caller_ref": caller.caller_ref,
            "task_scope": caller.task_scope.value,
        }
    )


def control_command_id(
    *,
    caller: StandardControlCallerGrant,
    operation: str,
    caller_idempotency_key: str,
    target_ref: str | None = None,
) -> str:
    return "control-command:" + canonical_sha256(
        {
            "kind": "workbench-standard-control-command.v1",
            "caller_scope_sha256": control_caller_scope_sha256(caller),
            "operation": operation,
            "caller_idempotency_key": caller_idempotency_key,
            "target_ref": target_ref,
        }
    )


def parse_standard_control_request(payload: Mapping[str, Any]) -> StandardControlRequest:
    if not isinstance(payload, Mapping):
        raise StandardPortProtocolError(
            _public_error(
                "control_port_request_invalid",
                "Control-port request must be a JSON object.",
            )
        )
    operation = payload.get("operation")
    model = _CONTROL_REQUEST_TYPES.get(operation) if isinstance(operation, str) else None
    if model is None:
        raise StandardPortProtocolError(
            _public_error(
                "control_port_request_invalid",
                "Control-port operation is not recognized.",
            )
        )
    try:
        return model.model_validate_json(canonical_json_bytes(dict(payload)))
    except (TypeError, ValueError, ValidationError) as error:
        raise StandardPortProtocolError(
            _public_error(
                "control_port_request_invalid",
                "Control-port request failed strict contract validation.",
            )
        ) from error


@dataclass(frozen=True, slots=True)
class _ResolvedControlTask:
    kind: str
    execution_id: str
    projection: TaskProjection | None = None
    final_record: FinalLedgerRecord | None = None


class OpaqueControlTaskResolver:
    """Resolves public Task refs without persisting a second identity index."""

    __slots__ = ("_final_store", "_resolution_hints", "_task_store")

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        final_store: FinalLedgerStore,
        resolution_hints: _StandardTaskResolutionHints | None = None,
    ) -> None:
        self._task_store = task_store
        self._final_store = final_store
        self._resolution_hints = (
            resolution_hints
            if resolution_hints is not None
            else _StandardTaskResolutionHints()
        )

    @staticmethod
    def _owner_visible(owner, caller: StandardControlCallerGrant) -> bool:
        return bool(
            caller.task_scope is ControlTaskScope.WORKBENCH_MANAGEMENT
            or owner == caller.owner
        )

    def visible_records(
        self,
        caller: StandardControlCallerGrant,
    ) -> tuple[tuple[TaskProjection, ...], tuple[FinalLedgerRecord, ...]]:
        final = tuple(
            record
            for record in self._final_store.list_records()
            if self._owner_visible(record.owner, caller)
        )
        for record in final:
            self._resolution_hints.remember(
                final_public_task_ref(record),
                record.task_execution_id,
            )
        final_ids = {record.task_execution_id for record in final}
        active: list[TaskProjection] = []
        for execution_id in self._task_store.list_live_execution_ids():
            if execution_id in final_ids:
                continue
            projection, _inbox = self._task_store.read_projections(execution_id)
            task = projection.task_execution
            if task is not None and self._owner_visible(task.owner, caller):
                active.append(projection)
                self._resolution_hints.remember(
                    public_task_ref(
                        origin=task.origin,
                        task_port_ref=task.task_port_ref,
                        execution_id=task.execution_id,
                    ),
                    task.execution_id,
                )
        return tuple(active), final

    def resolve(
        self,
        execution_ref: str,
        *,
        caller: StandardControlCallerGrant,
    ) -> _ResolvedControlTask | None:
        with self.resolve_read_scope(execution_ref, caller=caller) as resolved:
            return resolved

    @contextmanager
    def resolve_read_scope(
        self,
        execution_ref: str,
        *,
        caller: StandardControlCallerGrant,
    ) -> Iterator[_ResolvedControlTask | None]:
        """Keep one matching active Task's verified read scope through projection."""

        hinted_execution_id = self._resolution_hints.execution_id_for(execution_ref)
        if hinted_execution_id is not None:
            final_record = self._final_store.load_record(hinted_execution_id)
            if final_record is not None:
                if final_public_task_ref(final_record) != execution_ref:
                    self._resolution_hints.forget(
                        execution_ref,
                        hinted_execution_id,
                    )
                elif not self._owner_visible(final_record.owner, caller):
                    yield None
                    return
                else:
                    yield _ResolvedControlTask(
                        kind="final",
                        execution_id=hinted_execution_id,
                        final_record=final_record,
                    )
                    return
            elif self._task_store.has_live_task(hinted_execution_id):
                try:
                    with self._task_store.read_scope(hinted_execution_id):
                        projection, _inbox = self._task_store.read_projections(
                            hinted_execution_id
                        )
                        final_record = self._final_store.load_record(
                            hinted_execution_id
                        )
                        if final_record is not None:
                            if final_public_task_ref(final_record) != execution_ref:
                                self._resolution_hints.forget(
                                    execution_ref,
                                    hinted_execution_id,
                                )
                            elif not self._owner_visible(final_record.owner, caller):
                                yield None
                                return
                            else:
                                yield _ResolvedControlTask(
                                    kind="final",
                                    execution_id=hinted_execution_id,
                                    final_record=final_record,
                                )
                                return
                        task = projection.task_execution
                        if (
                            task is not None
                            and public_task_ref(
                                origin=task.origin,
                                task_port_ref=task.task_port_ref,
                                execution_id=task.execution_id,
                            )
                            == execution_ref
                        ):
                            if not self._owner_visible(task.owner, caller):
                                yield None
                                return
                            yield _ResolvedControlTask(
                                kind="active",
                                execution_id=hinted_execution_id,
                                projection=projection,
                            )
                            return
                        self._resolution_hints.forget(
                            execution_ref,
                            hinted_execution_id,
                        )
                except LedgerConflictError:
                    final_record = self._final_store.load_record(hinted_execution_id)
                    if final_record is not None:
                        if (
                            final_public_task_ref(final_record) == execution_ref
                            and self._owner_visible(final_record.owner, caller)
                        ):
                            yield _ResolvedControlTask(
                                kind="final",
                                execution_id=hinted_execution_id,
                                final_record=final_record,
                            )
                            return
                        if final_public_task_ref(final_record) == execution_ref:
                            yield None
                            return
                    if self._task_store.has_live_task(hinted_execution_id):
                        raise
                    self._resolution_hints.forget(
                        execution_ref,
                        hinted_execution_id,
                    )
            else:
                self._resolution_hints.forget(execution_ref, hinted_execution_id)

        final = tuple(
            record
            for record in self._final_store.list_records()
            if self._owner_visible(record.owner, caller)
        )
        for record in final:
            self._resolution_hints.remember(
                final_public_task_ref(record),
                record.task_execution_id,
            )
            if final_public_task_ref(record) == execution_ref:
                yield _ResolvedControlTask(
                    kind="final",
                    execution_id=record.task_execution_id,
                    final_record=record,
                )
                return
        final_ids = {record.task_execution_id for record in final}
        for execution_id in self._task_store.list_live_execution_ids():
            if execution_id in final_ids:
                continue
            with self._task_store.read_scope(execution_id):
                projection, _inbox = self._task_store.read_projections(execution_id)
                task = projection.task_execution
                if task is None or not self._owner_visible(task.owner, caller):
                    continue
                if public_task_ref(
                    origin=task.origin,
                    task_port_ref=task.task_port_ref,
                    execution_id=task.execution_id,
                ) != execution_ref:
                    continue
                self._resolution_hints.remember(execution_ref, task.execution_id)
                yield _ResolvedControlTask(
                    kind="active",
                    execution_id=task.execution_id,
                    projection=projection,
                )
                return
        yield None

    def resolve_final(
        self,
        execution_ref: str,
        *,
        caller: StandardControlCallerGrant,
    ) -> FinalLedgerRecord | None:
        """Re-resolve one terminal ref without trusting a raw execution id."""

        hinted_execution_id = self._resolution_hints.execution_id_for(execution_ref)
        if hinted_execution_id is not None:
            record = self._final_store.load_record(hinted_execution_id)
            if record is not None and final_public_task_ref(record) == execution_ref:
                return record if self._owner_visible(record.owner, caller) else None
            if record is None:
                return None
            self._resolution_hints.forget(execution_ref, hinted_execution_id)
        for record in self._final_store.list_records():
            self._resolution_hints.remember(
                final_public_task_ref(record),
                record.task_execution_id,
            )
            if (
                self._owner_visible(record.owner, caller)
                and final_public_task_ref(record) == execution_ref
            ):
                return record
        return None


class ControlCommandService:
    """One stateless command path over canonical Workbench authorities."""

    __slots__ = (
        "_budget",
        "_clock",
        "_control_settings",
        "_final_store",
        "_lifecycle",
        "_provider_health",
        "_resolver",
        "_scheduler",
        "_task_store",
        "_timing_capture_arm",
        "_timing_capture_reader",
        "_timing_observation_scope",
        "_task_progress_reader",
        "_worker_failure_reader",
    )

    def __init__(
        self,
        *,
        control_settings: ControlSettingsService,
        task_store: TaskExecutionStore,
        final_store: FinalLedgerStore,
        lifecycle: LifecycleController,
        budget: BudgetGovernor,
        scheduler: DurableMainScheduler,
        provider_health: Callable[[], Mapping[str, Any]],
        clock: Callable[[], int],
        resolution_hints: _StandardTaskResolutionHints | None = None,
        timing_capture_arm: Callable[..., Mapping[str, object]] | None = None,
        timing_capture_reader: (
            Callable[[str], Mapping[str, object] | None] | None
        ) = None,
        timing_observation_scope: Callable[[str], object] | None = None,
        task_progress_reader: (
            Callable[[str], Mapping[str, object] | None] | None
        ) = None,
        worker_failure_reader: (
            Callable[[str], tuple[Mapping[str, object], ...] | None] | None
        ) = None,
    ) -> None:
        self._control_settings = control_settings
        self._task_store = task_store
        self._final_store = final_store
        self._lifecycle = lifecycle
        self._budget = budget
        self._scheduler = scheduler
        self._provider_health = provider_health
        self._clock = clock
        self._timing_capture_arm = timing_capture_arm
        self._timing_capture_reader = timing_capture_reader
        self._timing_observation_scope = timing_observation_scope
        self._task_progress_reader = task_progress_reader
        self._worker_failure_reader = worker_failure_reader
        self._resolver = OpaqueControlTaskResolver(
            task_store=task_store,
            final_store=final_store,
            resolution_hints=resolution_hints,
        )

    def _observation_scope(self, execution_id: str):
        factory = self._timing_observation_scope
        if factory is None:
            return nullcontext(False)
        try:
            return factory(execution_id)
        except Exception:
            return nullcontext(False)

    @staticmethod
    def _require_authenticated_caller(
        caller: StandardControlCallerGrant,
    ) -> None:
        if type(caller) is not StandardControlCallerGrant or not caller.authenticated:
            raise StandardPortAuthorizationError(
                _public_error(
                    "control_port_unauthorized",
                    "Control caller context was not issued by a trusted adapter.",
                )
            )

    @classmethod
    def _require_caller(
        cls,
        caller: StandardControlCallerGrant,
        authority_ref: str,
    ) -> None:
        cls._require_authenticated_caller(caller)
        if authority_ref not in caller.authority_refs:
            raise StandardPortAuthorizationError(
                _public_error(
                    "control_port_unauthorized",
                    "Control caller lacks the required command authority.",
                )
            )

    @classmethod
    def _require_observation_caller(
        cls,
        caller: StandardControlCallerGrant,
    ) -> None:
        cls._require_caller(caller, CONTROL_TASK_OBSERVATION_READ_AUTHORITY)
        if caller.task_scope is not ControlTaskScope.WORKBENCH_MANAGEMENT:
            raise StandardPortAuthorizationError(
                _public_error(
                    "control_port_unauthorized",
                    "Control caller lacks the required observation scope.",
                )
            )

    def dispatch(
        self,
        payload: Mapping[str, Any],
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlResponse:
        self._require_authenticated_caller(caller)
        operation = payload.get("operation") if isinstance(payload, Mapping) else None
        descriptor = (
            _CONTROL_DESCRIPTORS_BY_OPERATION.get(operation)
            if isinstance(operation, str)
            else None
        )
        if descriptor is not None:
            self._require_caller(caller, descriptor.required_authority_ref)
        if (
            isinstance(operation, str)
            and operation in _OBSERVATION_CONTROL_OPERATIONS
        ):
            self._require_observation_caller(caller)
        request = parse_standard_control_request(payload)
        if isinstance(request, StandardControlCatalogRequest):
            return self._catalog(caller)
        if isinstance(request, StandardControlSnapshotRequest):
            return self._snapshot(caller)
        if isinstance(request, StandardControlApplyRequest):
            return self._apply(request, caller=caller)
        if isinstance(request, StandardControlTaskCancelRequest):
            return self._cancel(request, caller=caller)
        if isinstance(request, StandardControlTaskFuseRequest):
            return self._fuse(request, caller=caller)
        if isinstance(request, StandardControlDiagnosticsRequest):
            return self._diagnostics(request, caller=caller)
        if isinstance(request, StandardControlDiagnosticsCaptureRequest):
            return self._capture_diagnostics(request, caller=caller)
        if isinstance(request, StandardControlTaskObservationListRequest):
            return self._observe_task_list(request, caller=caller)
        if isinstance(request, StandardControlTaskObservationGetRequest):
            return self._observe_task_get(request, caller=caller)
        if isinstance(request, StandardControlTaskTranscriptRequest):
            return self._observe_task_transcript(request, caller=caller)
        if isinstance(
            request,
            (
                StandardControlManagedCatalogGetRequest,
                StandardControlManagedCatalogReconfigureRequest,
            ),
        ):
            raise StandardPortAuthorizationError(
                _public_error(
                    "control_host_management_required",
                    "Managed catalog commands require the stable host control surface.",
                )
            )
        raise StandardPortProtocolError(
            _public_error(
                "control_port_request_invalid",
                "Control-port request type is not supported.",
            )
        )

    def _catalog(
        self,
        caller: StandardControlCallerGrant,
    ) -> StandardControlCatalogResponse:
        self._require_caller(caller, CONTROL_CATALOG_READ_AUTHORITY)
        snapshot = self._control_settings.snapshot()
        commands = CONTROL_COMMAND_DESCRIPTORS
        if caller.disclosure_class is ControlDisclosureClass.BEICHEN_FULL_CONTROL:
            commands = tuple(
                item for item in commands if item.beichen_disclosure_eligible
            )
        return StandardControlCatalogResponse(
            catalog_revision=CONTROL_COMMAND_CATALOG_REVISION,
            settings_revision=snapshot.settings.revision,
            commands=commands,
        )

    def _snapshot(
        self,
        caller: StandardControlCallerGrant,
    ) -> StandardControlSnapshotResponse:
        self._require_caller(caller, CONTROL_SETTINGS_READ_AUTHORITY)
        snapshot = self._control_settings.snapshot()
        settings = snapshot.settings
        name_catalog = snapshot.name_catalog
        return StandardControlSnapshotResponse(
            settings=StandardControlSettingsProjection(
                settings_revision=settings.revision,
                active_main_slots=settings.active_main_slots,
                child_slots_per_main=settings.child_slots_per_main,
                compression_target_tokens=settings.compression_target_tokens,
                agent_name_display_locale=settings.agent_name_display_locale,
            ),
            model_settings=(
                StandardControlModelSettingsProjection(
                    default_main_model_ref=settings.default_main_model_ref,
                    default_approval_model_ref=settings.default_approval_model_ref,
                    role_default_model_refs=settings.role_default_model_refs,
                    allowed_child_model_refs=settings.allowed_child_model_refs,
                    child_model_selection_policy=settings.child_model_selection_policy,
                    default_reasoning_option_ref=settings.default_reasoning_option_ref,
                )
                if CONTROL_MODEL_OPTIONS_READ_AUTHORITY in caller.authority_refs
                else None
            ),
            model_options=(
                snapshot.model_options
                if CONTROL_MODEL_OPTIONS_READ_AUTHORITY in caller.authority_refs
                else None
            ),
            name_catalog=StandardNameCatalogHealthProjection(
                catalog_revision=name_catalog.catalog_revision,
                default_locale=name_catalog.default_locale,
                available_main_names=name_catalog.available_main_names,
                available_child_names=name_catalog.available_child_names,
                status=name_catalog.status,
            ),
        )

    @staticmethod
    def _caller_scope_sha256(caller: StandardControlCallerGrant) -> str:
        return control_caller_scope_sha256(caller)

    @classmethod
    def _command_id(
        cls,
        *,
        caller: StandardControlCallerGrant,
        operation: str,
        caller_idempotency_key: str,
        target_ref: str | None = None,
    ) -> str:
        return control_command_id(
            caller=caller,
            operation=operation,
            caller_idempotency_key=caller_idempotency_key,
            target_ref=target_ref,
        )

    @staticmethod
    def _receipt_projection(
        *,
        command_id: str,
        request_sha256: str,
        recorded_at_unix_ms: int | None,
        replayed: bool,
        domain_material: Mapping[str, Any],
        committed_sequence: int | None = None,
        resulting_generation: int | None = None,
    ) -> StandardControlCommandReceiptProjection:
        return StandardControlCommandReceiptProjection(
            command_id=command_id,
            request_sha256=request_sha256,
            domain_receipt_ref="control-receipt:"
            + canonical_sha256(
                {
                    "kind": "workbench-standard-control-receipt.v1",
                    "command_id": command_id,
                    "request_sha256": request_sha256,
                    "domain": dict(domain_material),
                }
            ),
            replayed=replayed,
            recorded_at_unix_ms=recorded_at_unix_ms,
            committed_sequence=committed_sequence,
            resulting_generation=resulting_generation,
        )

    def _settings_receipt_projection(
        self,
        receipt: DurableSettingsApplyReceipt,
        *,
        replayed: bool,
    ) -> StandardControlCommandReceiptProjection:
        return self._receipt_projection(
            command_id=receipt.command_ref,
            request_sha256=receipt.request_sha256,
            recorded_at_unix_ms=receipt.applied_at_unix_ms,
            replayed=replayed,
            domain_material={
                "domain": "settings",
                "receipt": receipt.model_dump(mode="json"),
            },
        )

    def _apply(
        self,
        request: StandardControlApplyRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlApplyResponse:
        command_id = self._command_id(
            caller=caller,
            operation=request.operation,
            caller_idempotency_key=request.caller_idempotency_key,
        )
        request_sha256 = canonical_sha256(request)
        try:
            receipt, replayed = self._control_settings.apply_control(
                request.patch.model_dump(mode="json", exclude_unset=True),
                expected_revision=request.expected_settings_revision,
                command_ref=command_id,
                request_sha256=request_sha256,
                applied_at_unix_ms=self._clock(),
            )
        except SettingsRevisionConflict as error:
            return StandardControlApplyResponse(
                disposition=ControlSettingsApplyDisposition.REJECTED,
                expected_settings_revision=request.expected_settings_revision,
                settings_revision=error.current_revision,
                error=_public_error(
                    "settings_revision_conflict",
                    "Settings changed before this command could be applied.",
                    retryable=True,
                ),
            )
        except SettingsIdempotencyConflict:
            return self._settings_rejected(
                request,
                code="control_idempotency_conflict",
                message="This control command identity is bound to another request.",
            )
        except SettingsReceiptCapacityExhausted:
            return self._settings_rejected(
                request,
                code="settings_receipt_capacity_exhausted",
                message="The durable settings command capacity is exhausted.",
            )
        except SettingsPatchInvalid:
            return self._settings_rejected(
                request,
                code="settings_patch_invalid",
                message="The settings fields or values are invalid.",
            )
        except SettingsModelUnavailable:
            return self._settings_rejected(
                request,
                code="settings_model_unavailable",
                message="A selected model is unavailable for the requested role.",
            )
        except SettingsAuthorityExceeded:
            return self._settings_rejected(
                request,
                code="settings_authority_exceeded",
                message="The settings exceed the sealed Workbench authority.",
            )
        except ControlSettingsError:
            return self._settings_rejected(
                request,
                code="settings_apply_rejected",
                message="The requested settings change was rejected.",
            )

        result = receipt.result
        disposition = (
            ControlSettingsApplyDisposition.REPLAYED
            if replayed
            else (
                ControlSettingsApplyDisposition.APPLIED
                if result.changed
                else ControlSettingsApplyDisposition.NO_CHANGE
            )
        )
        return StandardControlApplyResponse(
            disposition=disposition,
            expected_settings_revision=request.expected_settings_revision,
            previous_settings_revision=result.previous_revision,
            settings_revision=result.settings_revision,
            changes=tuple(
                StandardControlSettingChangeProjection(
                    field_name=item.field_name,
                    effect_boundary=ControlEffectBoundary(item.effect_category.value),
                )
                for item in result.changes
            ),
            receipt=self._settings_receipt_projection(
                receipt,
                replayed=replayed,
            ),
            error=None,
        )

    def _settings_rejected(
        self,
        request: StandardControlApplyRequest,
        *,
        code: str,
        message: str,
    ) -> StandardControlApplyResponse:
        current_revision = self._control_settings.snapshot().settings.revision
        return StandardControlApplyResponse(
            disposition=ControlSettingsApplyDisposition.REJECTED,
            expected_settings_revision=request.expected_settings_revision,
            settings_revision=current_revision,
            error=_public_error(code, message),
        )

    def _terminal_after_mutation_failure(
        self,
        execution_ref: str,
        *,
        caller: StandardControlCallerGrant,
    ) -> bool:
        return self._resolver.resolve_final(execution_ref, caller=caller) is not None

    def _cancel(
        self,
        request: StandardControlTaskCancelRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlTaskCancelResponse:
        resolved = self._resolver.resolve(request.execution_ref, caller=caller)
        if resolved is None:
            return StandardControlTaskCancelResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskCancelDisposition.NOT_FOUND,
                error=_public_error(
                    "control_task_not_found",
                    "No Task is visible in this control scope.",
                ),
            )
        if resolved.final_record is not None:
            return StandardControlTaskCancelResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskCancelDisposition.ALREADY_TERMINAL,
                lifecycle_state=TaskLifecycleState.TERMINAL,
                receipt=None,
                error=None,
            )

        command_id = self._command_id(
            caller=caller,
            operation=request.operation,
            caller_idempotency_key=request.caller_idempotency_key,
            target_ref=request.execution_ref,
        )
        request_payload = {
            "reason": request.reason,
            "requested_by": caller.caller_ref,
        }
        request_sha256 = canonical_sha256(request_payload)
        try:
            outcome = self._lifecycle.request_cancel_outcome(
                resolved.execution_id,
                command_id=command_id,
                reason=request.reason,
                requested_by=caller.caller_ref,
                occurred_at_unix_ms=self._clock(),
            )
        except LifecycleCommandConflictError:
            return StandardControlTaskCancelResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskCancelDisposition.REJECTED,
                error=_public_error(
                    "control_idempotency_conflict",
                    "This control command identity is bound to another request.",
                ),
            )
        except LifecycleError:
            return self._cancel_rejected(
                request,
                caller=caller,
            )
        result = outcome.view
        return StandardControlTaskCancelResponse(
            execution_ref=request.execution_ref,
            disposition=(
                ControlTaskCancelDisposition.CANCELLING
                if (
                    not outcome.replayed
                    and CANCEL_INTENT_EVENT in outcome.committed_event_types
                )
                else ControlTaskCancelDisposition.ALREADY_CANCELLING
            ),
            lifecycle_state=result.task_execution.lifecycle_state,
            receipt=self._receipt_projection(
                command_id=command_id,
                request_sha256=request_sha256,
                recorded_at_unix_ms=result.task_execution.updated_at_unix_ms,
                replayed=outcome.replayed,
                committed_sequence=result.head_sequence,
                resulting_generation=result.generation,
                domain_material={
                    "domain": "lifecycle.cancel",
                    "head_transaction_sha256": result.head_transaction_sha256,
                },
            ),
            error=None,
        )

    def _cancel_rejected(
        self,
        request: StandardControlTaskCancelRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlTaskCancelResponse:
        if self._terminal_after_mutation_failure(
            request.execution_ref,
            caller=caller,
        ):
            return StandardControlTaskCancelResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskCancelDisposition.ALREADY_TERMINAL,
                lifecycle_state=TaskLifecycleState.TERMINAL,
                receipt=None,
                error=None,
            )
        return StandardControlTaskCancelResponse(
            execution_ref=request.execution_ref,
            disposition=ControlTaskCancelDisposition.REJECTED,
            error=_public_error(
                "control_task_cancel_rejected",
                "The Task cancellation command could not be committed.",
                retryable=True,
            ),
        )

    def _fuse(
        self,
        request: StandardControlTaskFuseRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlTaskFuseResponse:
        resolved = self._resolver.resolve(request.execution_ref, caller=caller)
        if resolved is None:
            return StandardControlTaskFuseResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskFuseDisposition.NOT_FOUND,
                error=_public_error(
                    "control_task_not_found",
                    "No Task is visible in this control scope.",
                ),
            )
        if resolved.final_record is not None:
            return StandardControlTaskFuseResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskFuseDisposition.ALREADY_TERMINAL,
                lifecycle_state=TaskLifecycleState.TERMINAL,
                fuse_sha256=None,
                receipt=None,
                error=None,
            )
        command_id = self._command_id(
            caller=caller,
            operation=request.operation,
            caller_idempotency_key=request.caller_idempotency_key,
            target_ref=request.execution_ref,
        )
        try:
            result = self._budget.activate_administrative_fuse(
                AdministrativeFuseRequest(
                    execution_id=resolved.execution_id,
                    command_id=command_id,
                    reason=request.reason,
                    requested_by=caller.caller_ref,
                    occurred_at_unix_ms=self._clock(),
                )
            )
        except LifecycleCommandConflictError:
            return StandardControlTaskFuseResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskFuseDisposition.REJECTED,
                error=_public_error(
                    "control_idempotency_conflict",
                    "This control command identity is bound to another request.",
                ),
            )
        except (B06Error, ControlSettingsError, LifecycleError, SchedulerError, StoreError):
            if self._terminal_after_mutation_failure(
                request.execution_ref,
                caller=caller,
            ):
                return StandardControlTaskFuseResponse(
                    execution_ref=request.execution_ref,
                    disposition=ControlTaskFuseDisposition.ALREADY_TERMINAL,
                    lifecycle_state=TaskLifecycleState.TERMINAL,
                    fuse_sha256=None,
                    receipt=None,
                    error=None,
                )
            return StandardControlTaskFuseResponse(
                execution_ref=request.execution_ref,
                disposition=ControlTaskFuseDisposition.REJECTED,
                error=_public_error(
                    "control_task_fuse_rejected",
                    "The emergency stop command could not be committed.",
                    retryable=True,
                ),
            )
        disposition = {
            AdministrativeFuseDisposition.ACTIVATED: (
                ControlTaskFuseDisposition.ACTIVATED
            ),
            AdministrativeFuseDisposition.REPLAYED: (
                ControlTaskFuseDisposition.REPLAYED
            ),
            AdministrativeFuseDisposition.ALREADY_FUSED: (
                ControlTaskFuseDisposition.ALREADY_FUSED
            ),
        }[result.disposition]
        return StandardControlTaskFuseResponse(
            execution_ref=request.execution_ref,
            disposition=disposition,
            lifecycle_state=result.resulting_lifecycle_state,
            fuse_sha256=result.fuse.fuse_sha256,
            receipt=self._receipt_projection(
                command_id=result.command_id,
                request_sha256=result.request_sha256,
                recorded_at_unix_ms=None,
                replayed=(
                    result.disposition is AdministrativeFuseDisposition.REPLAYED
                ),
                committed_sequence=result.ledger_head_sequence,
                resulting_generation=result.resulting_generation,
                domain_material={
                    "domain": "budget.administrative-fuse",
                    "head_transaction_sha256": (
                        result.ledger_head_transaction_sha256
                    ),
                    "fuse_sha256": result.fuse.fuse_sha256,
                },
            ),
            error=None,
        )

    def _observe_active_summary(
        self,
        projection: TaskProjection,
        locale,
    ) -> StandardObservedTaskSummary:
        task = projection.task_execution
        if task is None:
            raise RuntimeError("canonical active task projection is incomplete")
        summary = StandardTaskPortService.project_active_summary(projection, locale)
        return StandardObservedTaskSummary(
            **summary.model_dump(mode="python"),
            origin_kind=task.origin.origin_kind,
        )

    def _observe_final_summary(
        self,
        record: FinalLedgerRecord,
        locale,
    ) -> StandardObservedTaskSummary:
        summary = StandardTaskPortService.project_final_summary(record, locale)
        return StandardObservedTaskSummary(
            **summary.model_dump(mode="python"),
            origin_kind=record.origin_kind,
        )

    @staticmethod
    def _observation_cursor_scope_sha256(
        caller: StandardControlCallerGrant,
    ) -> str:
        return canonical_sha256(
            {
                "kind": "workbench-control-observation-list-scope.v1",
                "control_scope_sha256": control_caller_scope_sha256(caller),
            }
        )

    @classmethod
    def _observation_cursor(
        cls,
        caller: StandardControlCallerGrant,
        execution_ref: str,
    ) -> str:
        return (
            "cursor:"
            + cls._observation_cursor_scope_sha256(caller)
            + ":"
            + execution_ref.removeprefix("task:")
        )

    @classmethod
    def _observation_cursor_start(
        cls,
        request: StandardControlTaskObservationListRequest,
        caller: StandardControlCallerGrant,
        tasks: tuple[StandardObservedTaskSummary, ...],
    ) -> int:
        if request.cursor is None:
            return 0
        _prefix, scope_sha256, task_sha256 = request.cursor.split(":", maxsplit=2)
        if scope_sha256 != cls._observation_cursor_scope_sha256(caller):
            raise StandardPortProtocolError(
                _public_error(
                    "control_port_request_invalid",
                    "Observation cursor does not belong to this caller scope.",
                )
            )
        expected_ref = f"task:{task_sha256}"
        for index, task in enumerate(tasks):
            if task.execution_ref == expected_ref:
                return index + 1
        raise StandardPortProtocolError(
            _public_error(
                "control_port_request_invalid",
                "Observation cursor no longer identifies a visible task.",
            )
        )

    def _observe_task_list(
        self,
        request: StandardControlTaskObservationListRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlTaskObservationListResponse:
        active, final = self._resolver.visible_records(caller)
        locale = self._control_settings.snapshot().settings.agent_name_display_locale
        projected = tuple(
            [self._observe_active_summary(item, locale) for item in active]
            + [self._observe_final_summary(item, locale) for item in final]
        )
        filtered = tuple(
            item
            for item in projected
            if (
                not request.lifecycle_states
                or item.lifecycle_state in request.lifecycle_states
            )
            and (
                not request.terminal_dispositions
                or item.terminal_disposition in request.terminal_dispositions
            )
        )
        ordered = tuple(
            sorted(
                filtered,
                key=lambda item: (item.created_at_unix_ms, item.execution_ref),
                reverse=True,
            )
        )
        start = self._observation_cursor_start(request, caller, ordered)
        page = ordered[start : start + request.limit]
        has_more = start + len(page) < len(ordered)
        return StandardControlTaskObservationListResponse(
            tasks=page,
            next_cursor=(
                self._observation_cursor(caller, page[-1].execution_ref)
                if has_more and page
                else None
            ),
        )

    def _observe_task_get(
        self,
        request: StandardControlTaskObservationGetRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlTaskObservationGetResponse:
        with self._resolver.resolve_read_scope(
            request.execution_ref,
            caller=caller,
        ) as resolved:
            if resolved is None:
                return self._observe_task_get_resolved(request, resolved=None)
            with self._observation_scope(resolved.execution_id):
                return self._observe_task_get_resolved(
                    request,
                    resolved=resolved,
                )

    def _observe_task_get_resolved(
        self,
        request: StandardControlTaskObservationGetRequest,
        *,
        resolved: _ResolvedControlTask | None,
    ) -> StandardControlTaskObservationGetResponse:
        if resolved is None:
            return StandardControlTaskObservationGetResponse(
                execution_ref=request.execution_ref,
                disposition=TaskLookupDisposition.NOT_FOUND,
                task=None,
                observation=None,
                observation_error=None,
                error=_public_error(
                    "control_task_not_found",
                    "No Task is visible in this control scope.",
                ),
            )
        locale = self._control_settings.snapshot().settings.agent_name_display_locale
        if resolved.final_record is not None:
            summary = self._observe_final_summary(resolved.final_record, locale)
            disposition = TaskLookupDisposition.FINAL
        else:
            assert resolved.projection is not None
            summary = self._observe_active_summary(resolved.projection, locale)
            disposition = TaskLookupDisposition.ACTIVE
        delivery = None
        delivery_error = None
        if resolved.final_record is not None:
            try:
                record = resolved.final_record
                receipt = self._final_store.terminal_reports.receipt_for(record)
                result_summary = sanitize_projection_text(record.terminal_reason)
                delivery = StandardObservedTaskDelivery(
                    state="pending" if receipt is None else receipt.disposition.value,
                    acknowledged_at_unix_ms=None if receipt is None else receipt.acknowledged_at_unix_ms,
                    reason=None if receipt is None or receipt.reason is None else sanitize_projection_text(receipt.reason)[:2_048],
                    result_summary=result_summary[:4_096],
                    result_summary_truncated=len(result_summary) > 4_096,
                )
            except StoreError:
                delivery_error = _public_error(
                    "control_delivery_observation_unavailable",
                    "Terminal delivery receipt is temporarily unavailable.",
                    retryable=True,
                )
        try:
            observation = self._task_state(request.execution_ref, resolved)
        except (B06Error, LifecycleError, StoreError):
            return StandardControlTaskObservationGetResponse(
                execution_ref=request.execution_ref,
                disposition=disposition,
                task=summary,
                observation=None,
                observation_error=_public_error(
                    "control_observation_unavailable",
                    "Canonical Task observation is temporarily unavailable.",
                    retryable=True,
                ),
                delivery=delivery,
                delivery_error=delivery_error,
                error=None,
            )
        return StandardControlTaskObservationGetResponse(
            execution_ref=request.execution_ref,
            disposition=disposition,
            task=summary,
            observation=observation,
            observation_error=None,
            delivery=delivery,
            delivery_error=delivery_error,
            error=None,
        )

    def _observe_task_transcript(
        self,
        request: StandardControlTaskTranscriptRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlTaskTranscriptResponse:
        with self._resolver.resolve_read_scope(
            request.execution_ref,
            caller=caller,
        ) as resolved:
            if resolved is None:
                return StandardControlTaskTranscriptResponse(
                    execution_ref=request.execution_ref,
                    disposition=TaskLookupDisposition.NOT_FOUND,
                    history_state=TranscriptHistoryState.UNAVAILABLE,
                    events=(),
                    next_cursor=None,
                    head_event_id=None,
                    reset_required=False,
                    error=_public_error(
                        "control_task_not_found",
                        "No Task is visible in this control scope.",
                    ),
                )
            locale = (
                self._control_settings.snapshot().settings.agent_name_display_locale
            )
            with self._observation_scope(resolved.execution_id):
                try:
                    return build_task_transcript(
                        request=request,
                        caller_scope_sha256=control_caller_scope_sha256(caller),
                        task_store=self._task_store,
                        lifecycle=self._lifecycle,
                        execution_id=resolved.execution_id,
                        final_record=resolved.final_record,
                        locale=locale,
                    )
                except TRANSCRIPT_READ_ERRORS as error:
                    try:
                        return unavailable_task_transcript(
                            request=request,
                            final=resolved.final_record is not None,
                            read_failure=safe_transcript_read_failure(error),
                        )
                    except Exception:
                        return unavailable_task_transcript(
                            request=request,
                            final=resolved.final_record is not None,
                        )

    def _diagnostics(
        self,
        request: StandardControlDiagnosticsRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlDiagnosticsResponse:
        try:
            if request.view is ControlDiagnosticView.HEALTH:
                return StandardControlDiagnosticsResponse(
                    view=request.view,
                    health=self._health(caller),
                )
            if request.view is ControlDiagnosticView.TASK_STATE:
                assert request.execution_ref is not None
                resolved = self._resolver.resolve(
                    request.execution_ref,
                    caller=caller,
                )
                if resolved is None:
                    return self._diagnostic_not_found(request.view)
                with self._observation_scope(resolved.execution_id):
                    return StandardControlDiagnosticsResponse(
                        view=request.view,
                        task_state=self._task_state(request.execution_ref, resolved),
                    )
            if request.execution_ref is not None and self._resolver.resolve(
                request.execution_ref,
                caller=caller,
            ) is None:
                return self._diagnostic_not_found(request.view)
            return StandardControlDiagnosticsResponse(
                view=request.view,
                errors=self._error_summaries(
                    caller,
                    execution_ref=request.execution_ref,
                    limit=request.limit,
                ),
            )
        except (B06Error, LifecycleError, StoreError):
            if request.view is ControlDiagnosticView.TASK_STATE:
                assert request.execution_ref is not None
                record = self._resolver.resolve_final(request.execution_ref, caller=caller)
                if record is not None:
                    return StandardControlDiagnosticsResponse(
                        view=request.view,
                        task_state=self._task_state(
                            request.execution_ref,
                            _ResolvedControlTask(
                                kind="final",
                                execution_id=record.task_execution_id,
                                final_record=record,
                            ),
                        ),
                    )
            return StandardControlDiagnosticsResponse(
                view=request.view,
                error=_public_error(
                    "control_diagnostics_unavailable",
                    "Canonical diagnostic facts are temporarily unavailable.",
                    retryable=True,
                ),
            )

    def _capture_diagnostics(
        self,
        request: StandardControlDiagnosticsCaptureRequest,
        *,
        caller: StandardControlCallerGrant,
    ) -> StandardControlDiagnosticsCaptureResponse:
        self._require_authenticated_caller(caller)
        if request.action == "arm-next-task":
            if caller.task_scope is not ControlTaskScope.WORKBENCH_MANAGEMENT:
                raise StandardPortAuthorizationError(
                    _public_error(
                        "control_port_unauthorized",
                        "Next-Task timing capture requires the Workbench management scope.",
                    )
                )
            snapshot = self._scheduler.snapshot()
            if (
                snapshot.queued_execution_ids
                or snapshot.active_execution_ids
                or snapshot.closing_execution_ids
                or self._timing_capture_arm is None
            ):
                state = "busy"
            else:
                try:
                    result = self._timing_capture_arm(
                        request.window_ms, profile_mode=request.profile_mode
                    )
                    state = "armed" if result.get("state") == "armed" else "busy"
                except Exception:
                    state = "busy"
        else:
            assert request.execution_ref is not None
            resolved = self._resolver.resolve(request.execution_ref, caller=caller)
            active = (
                resolved is not None
                and resolved.kind == "active"
                and resolved.projection is not None
            )
            if not active or self._timing_capture_arm is None:
                state = "busy"
            else:
                try:
                    result = self._timing_capture_arm(
                        request.window_ms,
                        profile_mode=request.profile_mode,
                        execution_id=resolved.execution_id,
                    )
                    state = (
                        "active"
                        if result.get("state") == "active"
                        else "busy"
                    )
                except Exception:
                    state = "busy"
        return StandardControlDiagnosticsCaptureResponse(
            action=request.action,
            state=state,
            execution_ref=request.execution_ref,
            window_ms=request.window_ms,
            profile_mode=request.profile_mode,
        )

    @staticmethod
    def _diagnostic_not_found(
        view: ControlDiagnosticView,
    ) -> StandardControlDiagnosticsResponse:
        return StandardControlDiagnosticsResponse(
            view=view,
            error=_public_error(
                "control_task_not_found",
                "No Task is visible in this control scope.",
            ),
        )

    @staticmethod
    def _bounded_nonnegative(value: object) -> int:
        if type(value) is not int or value < 0:
            return 0
        return min(value, 2_147_483_647)

    def _health(
        self,
        caller: StandardControlCallerGrant,
    ) -> StandardControlHealthProjection:
        scheduler = self._scheduler.snapshot()
        active, final = self._resolver.visible_records(caller)
        visible_live_ids = {
            projection.task_execution_id for projection in active
        }
        try:
            provider = self._provider_health()
        except Exception:
            provider = {}
        running = provider.get("running") is True
        status = (
            "healthy"
            if running and provider.get("status") == "healthy"
            else ("stopped" if provider.get("running") is False else "unavailable")
        )
        return StandardControlHealthProjection(
            observed_at_unix_ms=self._clock(),
            settings_revision=self._control_settings.snapshot().settings.revision,
            scheduler_revision=scheduler.revision,
            queued_tasks=sum(
                item in visible_live_ids for item in scheduler.queued_execution_ids
            ),
            active_tasks=sum(
                item in visible_live_ids for item in scheduler.active_execution_ids
            ),
            closing_tasks=sum(
                item in visible_live_ids for item in scheduler.closing_execution_ids
            ),
            live_tasks=len(active),
            terminal_tasks=len(final),
            pending_terminal_reports=sum(
                1
                for record in final
                if not self._final_store.terminal_reports.is_settled(record)
            ),
            pending_cleanup_tasks=sum(
                1
                for record in final
                if self._task_store.has_live_task(record.task_execution_id)
            ),
            provider_status=status,
            provider_running=running,
            provider_active_jobs=self._bounded_nonnegative(
                provider.get("active_jobs")
            ),
            provider_max_active_jobs=self._bounded_nonnegative(
                provider.get("max_active_jobs")
            ),
        )

    def _task_state(
        self,
        execution_ref: str,
        resolved: _ResolvedControlTask,
    ) -> StandardControlTaskStateProjection:
        locale = self._control_settings.snapshot().settings.agent_name_display_locale
        progress = self._task_progress(resolved.execution_id)
        worker_failures = self._task_worker_failures(resolved.execution_id)
        record = resolved.final_record
        if record is not None:
            load_cleanup = getattr(self._final_store, "load_cleanup_continuation", None)
            cleanup_state = (
                load_cleanup(record).state if callable(load_cleanup) else None
            )
            summary = record.budget_summary
            if isinstance(summary, FrameworkBudgetProjection):
                if summary.total_granted is None or summary.total_refunded is None:
                    raise LifecycleError(
                        "final framework budget projection is incomplete"
                    )
                budget_projection = StandardControlBudgetProjection(
                    source="final-ledger",
                    total_known_consumed=BudgetLimitVector(
                        **summary.total_consumed.model_dump()
                    ),
                    root_remaining=RemainingBudgetVector(
                        **summary.remaining.model_dump()
                    ),
                    total_granted=BudgetVector(
                        **summary.total_granted.model_dump()
                    ),
                    total_refunded=BudgetVector(
                        **summary.total_refunded.model_dump()
                    ),
                    grant_count=summary.grant_count,
                    reservation_count=summary.reservation_count,
                    dispatch_count=summary.dispatch_count,
                    settlement_count=summary.settlement_count,
                    unknown_liability_count=len(summary.unknown_liability_refs),
                )
            elif isinstance(summary, BudgetSummary):
                # Legacy records remain readable; only fresh finalization writes
                # the provider-neutral FrameworkBudgetProjection above.
                budget_projection = StandardControlBudgetProjection(
                    source="final-ledger",
                    total_known_consumed=BudgetLimitVector(
                        **summary.total_consumed.model_dump()
                    ),
                    root_remaining=RemainingBudgetVector(
                        **{
                            field: (
                                BudgetMeasurement.unknown()
                                if field in summary.remaining_unknown_dimensions
                                else BudgetMeasurement.known(
                                    getattr(summary.remaining_at_finalization, field)
                                )
                            )
                            for field in FRAMEWORK_BUDGET_DIMENSIONS
                        }
                    ),
                    total_granted=summary.total_granted,
                    total_refunded=summary.total_refunded,
                    grant_count=summary.grant_count,
                    settlement_count=summary.settlement_count,
                    unknown_liability_count=len(summary.unknown_liability_refs),
                )
            else:
                raise LifecycleError("final ledger budget projection is invalid")
            children = tuple(
                StandardControlChildProjection(
                    agent_ref=self._monitor_agent_ref(execution_ref, item.child_identity),
                    display_locale=locale,
                    display_name=item.child_name_snapshot.display_name(locale),
                    work_disposition=item.terminal_disposition,
                    delivery_state=item.delivery_state,
                    resource_state=item.resource_state,
                    parent_review=item.parent_review,
                    report_missing=item.report_missing,
                )
                for item in record.child_contributions[:MAX_CONTROL_MONITOR_ITEMS]
            )
            return StandardControlTaskStateProjection(
                execution_ref=execution_ref,
                lifecycle_state=TaskLifecycleState.TERMINAL,
                phase=None,
                terminal_disposition=record.terminal_disposition,
                generation=None,
                cancel_requested=None,
                emergency_fused=summary.emergency_fused,
                consultation_open=False,
                child_assignments=len(record.child_contributions),
                child_results=len(record.child_contributions),
                updated_at_unix_ms=record.finalized_at_unix_ms,
                main_agent=StandardControlMainAgentProjection(
                    agent_ref=self._monitor_agent_ref(execution_ref, record.main_agent.identity),
                    display_locale=locale,
                    display_name=record.main_agent.name_snapshot.display_name(locale),
                ),
                children=children,
                children_truncated=len(record.child_contributions) > len(children),
                budget=budget_projection,
                ledger=StandardControlLedgerProjection(
                    source="final-ledger",
                    last_sequence=record.last_ledger_sequence,
                    finalization_barrier_sequence=record.finalization_barrier_sequence,
                ),
                cleanup_state=cleanup_state,
                timing_capture=self._task_timing_capture(resolved.execution_id),
                worker_failures=worker_failures,
            )
        with self._task_store.read_scope(resolved.execution_id):
            view = self._lifecycle.read_lifecycle_view(resolved.execution_id)
            budget = self._budget.read_state(resolved.execution_id)
            after = self._lifecycle.read_lifecycle_view(resolved.execution_id)
            if (
                view.head_transaction_sha256 != after.head_transaction_sha256
                or view.generation != budget.generation
            ):
                raise LifecycleError("diagnostic canonical heads changed while reading")
        lifecycle_state = view.task_execution.lifecycle_state
        if lifecycle_state is TaskLifecycleState.TERMINAL:
            # The lifecycle terminal commit and FinalLedger publication are one
            # ordered transition. Expose the same FINALIZING window as the task
            # port until the public terminal record exists.
            published = self._final_store.load_record(resolved.execution_id)
            if published is not None:
                return self._task_state(
                    execution_ref,
                    _ResolvedControlTask(
                        kind="final",
                        execution_id=resolved.execution_id,
                        final_record=published,
                    ),
                )
            lifecycle_state = TaskLifecycleState.FINALIZING
        children = tuple(
            StandardControlChildProjection(
                agent_ref=self._monitor_agent_ref(execution_ref, item.child_identity),
                display_locale=locale,
                display_name=item.child_name_lease.name_snapshot.display_name(locale),
                work_disposition=item.work_disposition,
                delivery_state=item.delivery_state,
                resource_state=item.resource_state,
                parent_review=item.parent_review,
                report_missing=item.report_missing,
                updated_at_unix_ms=item.updated_at_unix_ms,
            )
            for item in sorted(
                view.child_assignments,
                key=lambda item: (item.updated_at_unix_ms, item.assignment_id),
                reverse=True,
            )[:MAX_CONTROL_MONITOR_ITEMS]
        )
        authorizations = tuple(
            item for item in view.effect_start_authorizations
            if item.kind in {"provider", "tool"}
        )
        receipts = {
            item.authorization_payload_sha256: item for item in view.effect_start_receipts
        }
        attempts = []
        for item in sorted(
            authorizations,
            key=lambda item: (item.authorized_sequence, item.authorization_payload_sha256),
            reverse=True,
        )[:MAX_CONTROL_MONITOR_ITEMS]:
            receipt = receipts.get(item.authorization_payload_sha256)
            attempts.append(StandardControlEffectAttemptProjection(
                effect_ref="effect:" + canonical_sha256({
                    "execution_ref": execution_ref,
                    "authorization": item.authorization_payload_sha256,
                }),
                kind=item.kind,
                start_state="started" if receipt is not None else "authorized",
                authorized_sequence=item.authorized_sequence,
                authorized_at_unix_ms=item.trusted_now_unix_ms,
                started_sequence=receipt.committed_sequence if receipt is not None else None,
                started_at_unix_ms=(
                    receipt.sink_claim.started_at_unix_ms if receipt is not None else None
                ),
            ))
        envelope = budget.envelope
        return StandardControlTaskStateProjection(
            execution_ref=execution_ref,
            lifecycle_state=lifecycle_state,
            phase=view.task_execution.phase,
            terminal_disposition=None,
            generation=view.generation,
            cancel_requested=view.cancel_intent_recorded,
            emergency_fused=budget.fuse is not None,
            consultation_open=view.open_consultation is not None,
            child_assignments=len(view.child_assignments),
            child_results=len(view.child_results),
            updated_at_unix_ms=view.task_execution.updated_at_unix_ms,
            main_agent=StandardControlMainAgentProjection(
                agent_ref=self._monitor_agent_ref(execution_ref, view.main_agent.identity),
                display_locale=locale,
                display_name=view.main_agent.name_lease.name_snapshot.display_name(locale),
                logical_state=view.main_agent.state,
                session_state=view.current_session.state if view.current_session is not None else None,
            ),
            children=children,
            children_truncated=len(view.child_assignments) > len(children),
            budget=StandardControlBudgetProjection(
                source="b06",
                mode=budget.mode if envelope is not None else None,
                hard_limits=envelope.policy.hard_limits if envelope is not None else None,
                soft_remaining=budget.soft_remaining if envelope is not None else None,
                total_known_consumed=budget.total_known_consumed if envelope is not None else None,
                root_remaining=budget.root_remaining if envelope is not None else None,
                grant_count=(
                    int(envelope is not None) + sum(
                        not item.granted_tranche.is_zero() or not item.closure_tranche.is_zero()
                        for item in budget.continuation_decisions
                    )
                ),
                reservation_count=len(budget.reservations),
                dispatch_count=sum(item.dispatch is not None for item in budget.reservations),
                settlement_count=sum(item.settlement is not None for item in budget.reservations),
                unknown_liability_count=sum(
                    item.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY
                    for item in budget.reservations
                ),
            ),
            ledger=StandardControlLedgerProjection(
                source="task-ledger",
                last_sequence=view.head_sequence,
                budget_revision=budget.aggregate_revision,
            ),
            recent_effect_attempts=tuple(attempts),
            effect_attempt_count=len(authorizations),
            effect_attempts_truncated=len(authorizations) > len(attempts),
            timing_capture=self._task_timing_capture(resolved.execution_id),
            progress=progress,
            worker_failures=worker_failures,
        )

    def _task_timing_capture(
        self,
        execution_id: str,
    ) -> StandardControlTaskTimingProjection | None:
        reader = self._timing_capture_reader
        if reader is None:
            return None
        try:
            value = reader(execution_id)
            return (
                StandardControlTaskTimingProjection.model_validate(value)
                if value is not None
                else None
            )
        except Exception:
            return None

    def _task_progress(
        self,
        execution_id: str,
    ) -> StandardControlTaskProgressProjection | None:
        reader = self._task_progress_reader
        if reader is None:
            return None
        try:
            value = reader(execution_id)
            return (
                StandardControlTaskProgressProjection.model_validate(value)
                if value is not None
                else None
            )
        except Exception:
            return None

    def _task_worker_failures(
        self, execution_id: str
    ) -> tuple[StandardControlWorkerFailureProjection, ...] | None:
        reader = self._worker_failure_reader
        if reader is None:
            return None
        try:
            values = reader(execution_id)
            if values is None:
                return None
            if not isinstance(values, tuple) or len(values) > 2:
                return None
            projected = tuple(
                StandardControlWorkerFailureProjection.model_validate_json(
                    canonical_json_bytes(value)
                )
                for value in values
            )
            if len({value.stage for value in projected}) != len(projected):
                return None
            return tuple(sorted(projected, key=lambda value: value.occurred_at_unix_ms))
        except Exception:
            return None

    @staticmethod
    def _monitor_agent_ref(execution_ref: str, identity) -> str:
        return "agent:" + canonical_sha256({
            "execution_ref": execution_ref,
            "identity": identity.model_dump(mode="json"),
        })

    def _error_summaries(
        self,
        caller: StandardControlCallerGrant,
        *,
        execution_ref: str | None,
        limit: int,
    ) -> tuple[StandardControlErrorSummaryProjection, ...]:
        if execution_ref is not None:
            resolved = self._resolver.resolve(execution_ref, caller=caller)
            if resolved is None:
                return ()
            records = (
                (resolved.final_record,) if resolved.final_record is not None else ()
            )
        else:
            _active, visible_final = self._resolver.visible_records(caller)
            records = tuple(
                sorted(
                    visible_final,
                    key=lambda item: (
                        item.finalized_at_unix_ms,
                        item.final_record_id,
                    ),
                    reverse=True,
                )
            )
        values: list[StandardControlErrorSummaryProjection] = []
        for record in records:
            record_ref = final_public_task_ref(record)
            for error in record.errors:
                values.append(
                    StandardControlErrorSummaryProjection(
                        execution_ref=record_ref,
                        code=error.code,
                        sanitized_summary=error.sanitized_summary,
                        retryable=error.retryable,
                    )
                )
                if len(values) >= limit:
                    return tuple(values)
        return tuple(values)


def dispatch_standard_control_request(
    payload: Mapping[str, Any],
    *,
    caller: StandardControlCallerGrant,
    control_settings: ControlSettingsService,
    task_store: TaskExecutionStore,
    final_store: FinalLedgerStore,
    lifecycle: LifecycleController,
    budget: BudgetGovernor,
    scheduler: DurableMainScheduler,
    provider_health: Callable[[], Mapping[str, Any]],
    clock: Callable[[], int],
    resolution_hints: _StandardTaskResolutionHints | None = None,
    timing_capture_arm: Callable[..., Mapping[str, object]] | None = None,
    timing_capture_reader: (
        Callable[[str], Mapping[str, object] | None] | None
    ) = None,
    timing_observation_scope: Callable[[str], object] | None = None,
    task_progress_reader: (
        Callable[[str], Mapping[str, object] | None] | None
    ) = None,
    worker_failure_reader: (
        Callable[[str], tuple[Mapping[str, object], ...] | None] | None
    ) = None,
) -> StandardControlResponse:
    return ControlCommandService(
        control_settings=control_settings,
        task_store=task_store,
        final_store=final_store,
        lifecycle=lifecycle,
        budget=budget,
        scheduler=scheduler,
        provider_health=provider_health,
        clock=clock,
        resolution_hints=resolution_hints,
        timing_capture_arm=timing_capture_arm,
        timing_capture_reader=timing_capture_reader,
        timing_observation_scope=timing_observation_scope,
        task_progress_reader=task_progress_reader,
        worker_failure_reader=worker_failure_reader,
    ).dispatch(
        payload,
        caller=caller,
    )


__all__ = [
    "CONTROL_COMMAND_CATALOG_REVISION",
    "CONTROL_COMMAND_DESCRIPTORS",
    "HOST_MANAGED_CONTROL_COMMAND_REFS",
    "ControlCommandService",
    "control_caller_scope_sha256",
    "control_command_id",
    "OpaqueControlTaskResolver",
    "dispatch_standard_control_request",
    "parse_standard_control_request",
]
