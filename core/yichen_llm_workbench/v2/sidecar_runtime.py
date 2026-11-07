from __future__ import annotations

import hashlib
import json
import secrets
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field, replace
from typing import Any

from pydantic import ValidationError

from .config import ConfigError, validate_json_value
from .contracts import OwnerRef, TaskLifecycleState, TaskOriginEnvelope, TaskOriginKind
from .kernel import KernelDormantError, WorkbenchV2ControlPort, WorkbenchV2TaskPort
from .production_host import (
    ProductionHostError,
    ProductionHostPhase,
    WorkbenchV2ProductionHost,
    prepare_workbench_v2_production_host,
    _WorkbenchV2ProductionRootAuthority,
)
from .production_config import (
    WorkbenchV2ConfigurationState,
    _configuration_model_options,
    prepare_workbench_v2_configuration,
)
from .control_settings import ControlSettingsService
from .task_runtime_kernel import _CurrentSettingsPort
from .tools.ocr_adapter import ManagedOcrProductionOwner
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
    ControlDisclosureClass,
    ControlTaskScope,
    StandardControlCallerGrant,
    StandardControlApplyResponse,
    StandardPortAuthorizationError,
    StandardPortFailure,
    StandardPortProtocolError,
    StandardControlTaskCancelResponse,
    StandardControlTaskFuseResponse,
    StandardTaskCallerGrant,
    StandardTaskCancelResponse,
    StandardTaskGetResponse,
    StandardTaskListResponse,
    StandardTaskSubmitResponse,
    StandardTaskTerminalReportAckResponse,
    StandardTaskTerminalReportPullResponse,
)
from .standard_task_refs import public_task_ref
from .remote_component_task_scope import (
    REMOTE_COMPONENT_TASK_PORT_NAME,
    REMOTE_COMPONENT_TASK_PORT_REF,
    remote_component_task_grant,
)
from .standard_control_port import control_command_id
from ..bootstrap_roots import WorkbenchRoots
from ..ocr import (
    OCR_CATALOG_OPERATION,
    OCR_POLICY_UPDATE_OPERATION,
    OCR_SETTINGS_GET_OPERATION,
    OCR_SETTINGS_UPDATE_OPERATION,
    OCR_TASK_CANCEL_OPERATION,
    OCR_TASK_LIST_OPERATION,
    OCR_TASK_RESULT_OPERATION,
    OCR_TASK_START_OPERATION,
    OCR_TASK_STATUS_OPERATION,
    WorkbenchOcrError,
    PP_OCR_MODEL_ID,
    default_ocr_execution_policy,
)
from ..ocr_tasks import WorkbenchOcrTaskManager
from ..sidecar_protocol import SidecarHostGateway, SidecarRequest, SidecarResponder
from .browser_service_transport import SidecarBrowserServiceTransport
from .managed_input_transport import (
    BEICHEN_INPUT_HOST_OPERATION,
    BEICHEN_INPUT_HOST_ROUTE,
    COMPONENT_INPUT_HOST_OPERATION,
    COMPONENT_INPUT_HOST_ROUTE,
    ManagedInputHostBinding,
    SidecarManagedInputResolver,
)
from .managed_package_declarations import (
    BEICHEN_TARGET_PACKAGE_ID,
    BROWSER_SERVICE_PACKAGE_ID,
    RESOURCE_STRUCTURE_PACKAGE_ID,
    beichen_target_managed_package_declaration,
    browser_service_managed_package_declaration,
    build_beichen_target_runtime_registration,
    build_browser_service_runtime_registration,
    build_resource_structure_runtime_registration,
    resource_structure_managed_package_declaration,
)
from .managed_runtime import ManagedRuntimeMaterializer
from .management_catalog import (
    ManagedCatalogAuthority,
    catalog_mutation_request_sha256,
)
from .desktop_settings_management import (
    DESKTOP_MANAGED_CATALOG_SNAPSHOT_OPERATION,
    DESKTOP_WEB_APPLY_OPERATION,
    DESKTOP_WEB_SNAPSHOT_OPERATION,
    DesktopManagedCatalogSnapshotRequest,
    DesktopWebCredentialClearMutation,
    DesktopWebCredentialSetMutation,
    DesktopWebManagementApplyRequest,
    DesktopWebManagementSnapshotRequest,
    apply_web_management_mutation,
)
from .provider_management import (
    ProviderCatalogApplyRequest,
    ProviderCatalogApplyResponse,
    ProviderCatalogApplyResult,
    ProviderCatalogAuthority,
    ProviderCatalogAuthKindImmutable,
    ProviderCatalogChannelNotFound,
    ProviderCatalogCredentialConflict,
    ProviderCatalogCredentialInvalid,
    ProviderCatalogCredentialNotSupported,
    ProviderCatalogCredentialRequired,
    ProviderCatalogIdempotencyConflict,
    ProviderCatalogMutation,
    ProviderCatalogMutationDisposition,
    ProviderCatalogModelsRequired,
    ProviderCatalogPartialCommitError,
    ProviderCatalogRevisionConflict,
    ProviderCatalogReceiptCapacityExhausted,
    ProviderCatalogSettingsConflict,
    ProviderCatalogSnapshotRequest,
    ProviderCatalogSystemManaged,
    ProviderCatalogUnsupportedChannel,
    ProviderCatalogUnavailable,
    ProviderCatalogRuntimeProjection,
    ProviderManagementError,
    provider_catalog_request_sha256,
    provider_request_error_code,
)
from .tools.generic_package_host import (
    ControllerCanonicalToolArtifactIngestor,
    GenericPackageHostError,
)
from .resource_structure_transport import SidecarResourceStructureTransport
from .task_tool_transport import (
    NativeTaskToolLoan,
    PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION,
    PrivateToolLoanNotAdopted,
    PrivateTaskToolLoanRegistry,
    PrivateTaskToolRetirementResponse,
    build_sidecar_task_tool_attachment,
)
from .task_runtime_attachments import TrustedTaskToolAttachment
from .request_failure_diagnostics import (
    REQUEST_FAILURES_OPERATION,
    REQUEST_FAILURES_RESULT_OPERATION,
    RecentRequestFailureDiagnostics,
)
from .web_management import (
    WebCredentialGenerationConflict,
    WebManagementAuthority,
    WebManagementError,
    WebManagementRevisionConflict,
)


SIDECAR_RUNTIME_PROTOCOL = "yichen.llm-workbench-sidecar.v2"
SIDECAR_TASK_PORT_NAME = "sidecar-task"
SIDECAR_CONTROL_PORT_NAME = "sidecar-control"
SIDECAR_OBSERVATION_CONTROL_PORT_NAME = "desktop-observer-control"
SIDECAR_TASK_PORT_REF = "port:llm-workbench-sidecar-v2"
SIDECAR_COMPONENT_TASK_PORT_NAME = "component-task-registration"
SIDECAR_COMPONENT_TASK_PORT_REF = "port:llm-workbench-component-v2"
SIDECAR_MODULE_TASK_PORT_REF = "port:llm-workbench-module-v2"
SIDECAR_BEICHEN_TASK_PORT_NAME = "beichen-task-registration"
SIDECAR_BEICHEN_TASK_PORT_REF = "port:llm-workbench-beichen-v2"
SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_NAME = "resource-structure-task-registration"
SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF = (
    "port:llm-workbench-resource-structure-v2"
)


class _ManagementDiagnosticResponder:
    """Observe existing management replies without changing their wire contract."""

    def __init__(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        diagnostics: RecentRequestFailureDiagnostics,
    ) -> None:
        self._request = request
        self._responder = responder
        self._diagnostics = diagnostics

    def complete(self, payload: dict[str, object]) -> bool:
        return self._responder.complete(payload)

    def fail(
        self,
        code: str,
        *,
        retryable: bool = False,
        retry_after_ms: int | None = None,
        error: BaseException | None = None,
    ) -> bool:
        try:
            self._diagnostics.record_management_failure(
                trace=self._request.trace,
                operation=self._request.operation,
                error_code=code,
                error=error,
            )
        except Exception:
            pass
        return self._responder.fail(code, retryable=retryable, retry_after_ms=retry_after_ms)

_COMPONENT_TASK_OPERATIONS = {
    "component.llm_workbench.task.submit": "llm.task.submit",
    "component.llm_workbench.task.admission-status": "llm.task.admission-status",
    "component.llm_workbench.task.get": "llm.task.get",
    "component.llm_workbench.task.list": "llm.task.list",
    "component.llm_workbench.task.cancel": "llm.task.cancel",
    "component.llm_workbench.task.terminal-report.pull": (
        "llm.task.terminal-report.pull"
    ),
    "component.llm_workbench.task.terminal-report.ack": (
        "llm.task.terminal-report.ack"
    ),
}

_REMOTE_COMPONENT_TASK_OPERATIONS = {
    operation.replace("component.", "remote-component.", 1): standard
    for operation, standard in _COMPONENT_TASK_OPERATIONS.items()
}

_MODULE_TASK_OPERATIONS = {
    operation.replace("component.", "module.", 1): standard
    for operation, standard in _COMPONENT_TASK_OPERATIONS.items()
    if standard != "llm.task.admission-status"
}

_BEICHEN_TASK_OPERATIONS = {
    "beichen.llm_workbench.task.submit": "llm.task.submit",
    "beichen.llm_workbench.task.get": "llm.task.get",
    "beichen.llm_workbench.task.list": "llm.task.list",
    "beichen.llm_workbench.task.cancel": "llm.task.cancel",
    "beichen.llm_workbench.task.terminal-report.pull": (
        "llm.task.terminal-report.pull"
    ),
    "beichen.llm_workbench.task.terminal-report.ack": (
        "llm.task.terminal-report.ack"
    ),
}

_RESOURCE_STRUCTURE_TASK_OPERATIONS = {
    "resource.llm_workbench.task.submit": "llm.task.submit",
    "resource.llm_workbench.task.get": "llm.task.get",
    "resource.llm_workbench.task.list": "llm.task.list",
    "resource.llm_workbench.task.cancel": "llm.task.cancel",
    "resource.llm_workbench.task.terminal-report.pull": (
        "llm.task.terminal-report.pull"
    ),
    "resource.llm_workbench.task.terminal-report.ack": (
        "llm.task.terminal-report.ack"
    ),
}

_OBSERVATION_TASK_OPERATIONS = {
    "llm.observation.task.list": "llm.control.observation.task.list",
    "llm.observation.task.get": "llm.control.observation.task.get",
    "llm.observation.task.transcript": (
        "llm.control.observation.task.transcript"
    ),
    "llm.observation.task.timing.capture": "llm.control.diagnostics.capture",
    "llm.observation.task.timing.get": "llm.control.diagnostics",
    "llm.observation.task.failures.get": "llm.control.diagnostics",
}

_PROVIDER_MANAGEMENT_OPERATIONS = frozenset(
    {
        "llm.management.providers.snapshot",
        "llm.management.providers.apply",
        "llm.management.providers.test",
    }
)

_DESKTOP_SETTINGS_MANAGEMENT_OPERATIONS = frozenset(
    {
        DESKTOP_MANAGED_CATALOG_SNAPSHOT_OPERATION,
        DESKTOP_WEB_SNAPSHOT_OPERATION,
        DESKTOP_WEB_APPLY_OPERATION,
    }
)

# These two stable Control operations can change the settings references or
# managed execution catalog that a provider replacement reads at startup.  They
# share the provider lifecycle fence; ordinary reads and task cancellation do
# not, so a long reconfiguration cannot turn into a blanket control lock.
_RECONFIGURATION_FENCED_CONTROL_OPERATIONS = frozenset(
    {
        "llm.control.apply",
        "llm.control.managed-catalog.reconfigure",
    }
)

# Rust validates the private sidecar envelope with its stable underscore-only
# namespace rule. V2 payloads retain the hyphenated operation names, so only
# this exact compatibility set is translated at the runtime boundary.
_SIDECAR_OPERATION_ALIASES = {
    "llm.task.terminal_report.pull": "llm.task.terminal-report.pull",
    "llm.task.terminal_report.ack": "llm.task.terminal-report.ack",
    "component.llm_workbench.task.terminal_report.pull": (
        "component.llm_workbench.task.terminal-report.pull"
    ),
    "component.llm_workbench.task.terminal_report.ack": (
        "component.llm_workbench.task.terminal-report.ack"
    ),
    "module.llm_workbench.task.terminal_report.pull": (
        "module.llm_workbench.task.terminal-report.pull"
    ),
    "module.llm_workbench.task.terminal_report.ack": (
        "module.llm_workbench.task.terminal-report.ack"
    ),
    "beichen.llm_workbench.task.terminal_report.pull": (
        "beichen.llm_workbench.task.terminal-report.pull"
    ),
    "beichen.llm_workbench.task.terminal_report.ack": (
        "beichen.llm_workbench.task.terminal-report.ack"
    ),
    "resource.llm_workbench.task.terminal_report.pull": (
        "resource.llm_workbench.task.terminal-report.pull"
    ),
    "resource.llm_workbench.task.terminal_report.ack": (
        "resource.llm_workbench.task.terminal-report.ack"
    ),
}
_RESOURCE_STRUCTURE_SUBMIT_FIELDS = frozenset(
    {
        "schema_version",
        "operation",
        "caller_idempotency_key",
        "external_task_ref",
        "task_port_ref",
        "goal",
        "acceptance_contract",
        "context",
        "business_input",
    }
)

_OCR_OPERATIONS = frozenset(
    {
        OCR_CATALOG_OPERATION,
        OCR_TASK_START_OPERATION,
        OCR_TASK_STATUS_OPERATION,
        OCR_TASK_LIST_OPERATION,
        OCR_TASK_CANCEL_OPERATION,
        OCR_TASK_RESULT_OPERATION,
        OCR_POLICY_UPDATE_OPERATION,
        OCR_SETTINGS_GET_OPERATION,
        OCR_SETTINGS_UPDATE_OPERATION,
    }
)

_CONTROL_AUTHORITIES = (
    CONTROL_CATALOG_READ_AUTHORITY,
    CONTROL_DIAGNOSTICS_AUTHORITY,
    CONTROL_MANAGED_CATALOG_READ_AUTHORITY,
    CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY,
    CONTROL_MODEL_OPTIONS_READ_AUTHORITY,
    CONTROL_SETTINGS_READ_AUTHORITY,
    CONTROL_SETTINGS_WRITE_AUTHORITY,
    CONTROL_TASK_CANCEL_AUTHORITY,
    CONTROL_TASK_FUSE_AUTHORITY,
)


def _session_authentication_ref(session_token: str) -> str:
    if not isinstance(session_token, str) or not session_token:
        raise ValueError("sidecar session authentication is unavailable")
    digest = hashlib.sha256(session_token.encode("utf-8")).hexdigest()
    return f"auth:llm-workbench-sidecar-session:{digest}"


def _sidecar_grants(
    session_token: str,
) -> tuple[
    StandardTaskCallerGrant,
    StandardControlCallerGrant,
    StandardControlCallerGrant,
]:
    owner = OwnerRef(
        owner_namespace="workbench/sidecar",
        owner_id="llm-workbench-sidecar",
    )
    authentication_context_ref = _session_authentication_ref(session_token)
    task = StandardTaskCallerGrant(
        origin=TaskOriginEnvelope(
            envelope_kind="trusted_task_origin",
            origin_kind=TaskOriginKind.WORKBENCH_USER,
            owner=owner,
            caller_ref="caller:llm-workbench-sidecar",
            authenticated=True,
            authentication_context_ref=authentication_context_ref,
            beichen_consultation_allowed=False,
        ),
        allowed_task_port_refs=(SIDECAR_TASK_PORT_REF,),
    )
    control = StandardControlCallerGrant(
        owner=owner,
        caller_ref="caller:llm-workbench-sidecar-control",
        authentication_context_ref=authentication_context_ref,
        authenticated=True,
        disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
        task_scope=ControlTaskScope.OWNER,
        authority_refs=_CONTROL_AUTHORITIES,
    )
    observer = StandardControlCallerGrant(
        owner=owner,
        caller_ref="caller:llm-workbench-desktop-observer",
        authentication_context_ref=authentication_context_ref,
        authenticated=True,
        disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
        task_scope=ControlTaskScope.WORKBENCH_MANAGEMENT,
        authority_refs=(
            CONTROL_TASK_OBSERVATION_READ_AUTHORITY,
            CONTROL_DIAGNOSTICS_AUTHORITY,
        ),
    )
    return task, control, observer


def _component_scope_digest(*values: str) -> str:
    digest = hashlib.sha256()
    for value in values:
        encoded = value.encode("utf-8")
        digest.update(len(encoded).to_bytes(8, "big"))
        digest.update(encoded)
    return digest.hexdigest()


def _component_scope_value(value: object, *, max_bytes: int) -> str:
    if (
        not isinstance(value, str)
        or not value
        or len(value.encode("utf-8")) > max_bytes
        or any(ord(character) < 32 or ord(character) == 127 for character in value)
    ):
        raise ValueError("sidecar component caller scope is invalid")
    return value


class _SidecarComponentOriginAuthority:
    """Build authenticated private-caller origins from Desktop envelopes."""

    __slots__ = ("_authentication_context_ref",)

    def __init__(self, session_token: str) -> None:
        self._authentication_context_ref = _session_authentication_ref(session_token)

    def grant(self, scope: object) -> StandardTaskCallerGrant:
        required = {"person_id", "component_id", "instance_id"}
        if not isinstance(scope, dict) or set(scope) not in (
            required, required | {"native_principal_id", "workspace_id", "producer_binding"},
        ):
            raise ValueError("sidecar component caller scope is invalid")
        person_id = _component_scope_value(scope["person_id"], max_bytes=256)
        component_id = _component_scope_value(scope["component_id"], max_bytes=128)
        instance_id = _component_scope_value(scope["instance_id"], max_bytes=256)
        producer = None
        if "producer_binding" in scope:
            from .standard_task_binding import StandardTaskProducerBinding
            producer = StandardTaskProducerBinding.model_validate(scope["producer_binding"], strict=False)
            workspace_id = _component_scope_value(scope["workspace_id"], max_bytes=128)
            principal_id = _component_scope_value(scope["native_principal_id"], max_bytes=128)
            if (producer.principal_id != principal_id or producer.component_id != component_id
                    or producer.instance_id != instance_id or producer.workspace_id != workspace_id
                    or producer.source_id != workspace_id or producer.owner_adapter != "workbench.component.v2"):
                raise ValueError("task producer binding differs from the authenticated native scope")
        return StandardTaskCallerGrant(
            origin=TaskOriginEnvelope(
                envelope_kind="trusted_task_origin",
                origin_kind=TaskOriginKind.COMPONENT,
                owner=OwnerRef(
                    owner_namespace="desktop.component",
                    owner_id="person:" + _component_scope_digest(person_id),
                ),
                caller_ref=(
                    "caller:component:"
                    + _component_scope_digest(component_id, instance_id)
                ),
                authenticated=True,
                authentication_context_ref=self._authentication_context_ref,
                beichen_consultation_allowed=False,
            ),
            allowed_task_port_refs=(SIDECAR_COMPONENT_TASK_PORT_REF,),
            producer_binding=producer,
        )

    def beichen_grant(self, scope: object) -> StandardTaskCallerGrant:
        if not isinstance(scope, dict) or set(scope) != {
            "person_id",
            "workspace_id",
            "instance_id",
        }:
            raise ValueError("sidecar Beichen caller scope is invalid")
        person_id = _component_scope_value(scope["person_id"], max_bytes=256)
        workspace_id = _component_scope_value(scope["workspace_id"], max_bytes=256)
        instance_id = _component_scope_value(scope["instance_id"], max_bytes=256)
        return StandardTaskCallerGrant(
            origin=TaskOriginEnvelope(
                envelope_kind="trusted_task_origin",
                origin_kind=TaskOriginKind.BEICHEN,
                owner=OwnerRef(
                    owner_namespace="desktop.beichen",
                    owner_id=(
                        "scope:" + _component_scope_digest(person_id, workspace_id)
                    ),
                ),
                caller_ref=(
                    "caller:beichen:" + _component_scope_digest(instance_id)
                ),
                authenticated=True,
                authentication_context_ref=self._authentication_context_ref,
                beichen_consultation_allowed=False,
            ),
            allowed_task_port_refs=(SIDECAR_BEICHEN_TASK_PORT_REF,),
        )

    def remote_component_grant(self, scope: object) -> StandardTaskCallerGrant:
        return remote_component_task_grant(scope,
            authentication_context_ref=self._authentication_context_ref)

    def resource_structure_grant(self, scope: object) -> StandardTaskCallerGrant:
        if not isinstance(scope, dict) or set(scope) != {
            "person_id",
            "workspace_id",
            "instance_id",
        }:
            raise ValueError("sidecar resource caller scope is invalid")
        person_id = _component_scope_value(scope["person_id"], max_bytes=256)
        workspace_id = _component_scope_value(scope["workspace_id"], max_bytes=256)
        instance_id = _component_scope_value(scope["instance_id"], max_bytes=256)
        return StandardTaskCallerGrant(
            origin=TaskOriginEnvelope(
                envelope_kind="trusted_task_origin",
                origin_kind=TaskOriginKind.MODULE,
                owner=OwnerRef(
                    owner_namespace="desktop.resource",
                    owner_id=(
                        "scope:" + _component_scope_digest(person_id, workspace_id)
                    ),
                ),
                caller_ref=(
                    "caller:resource-index:"
                    + _component_scope_digest(instance_id)
                ),
                authenticated=True,
                authentication_context_ref=self._authentication_context_ref,
                beichen_consultation_allowed=False,
            ),
            allowed_task_port_refs=(SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF,),
        )

    def authenticate(self, origin: TaskOriginEnvelope) -> TaskOriginEnvelope:
        if type(origin) is not TaskOriginEnvelope:
            raise ValueError("sidecar Task origin is not trusted")
        component = (
            origin.origin_kind is TaskOriginKind.COMPONENT
            and origin.owner.owner_namespace == "desktop.component"
            and origin.owner.owner_id.startswith("person:")
            and len(origin.owner.owner_id) == len("person:") + 64
            and origin.caller_ref.startswith("caller:component:")
            and len(origin.caller_ref) == len("caller:component:") + 64
        )
        beichen = (
            origin.origin_kind is TaskOriginKind.BEICHEN
            and origin.owner.owner_namespace == "desktop.beichen"
            and origin.owner.owner_id.startswith("scope:")
            and len(origin.owner.owner_id) == len("scope:") + 64
            and origin.caller_ref.startswith("caller:beichen:")
            and len(origin.caller_ref) == len("caller:beichen:") + 64
        )
        resource_structure = (
            origin.origin_kind is TaskOriginKind.MODULE
            and origin.owner.owner_namespace == "desktop.resource"
            and origin.owner.owner_id.startswith("scope:")
            and len(origin.owner.owner_id) == len("scope:") + 64
            and origin.caller_ref.startswith("caller:resource-index:")
            and len(origin.caller_ref) == len("caller:resource-index:") + 64
        )
        if (
            not (component or beichen or resource_structure)
            or origin.authentication_context_ref != self._authentication_context_ref
            or origin.beichen_consultation_allowed
        ):
            raise ValueError("sidecar component Task origin is not trusted")
        return origin


@dataclass
class _ModuleAuthorizationReferences:
    requests: dict[str, str] = field(default_factory=dict)
    attachments: dict[str, TrustedTaskToolAttachment] = field(default_factory=dict)


class _SidecarModuleOriginAuthority:
    """U49 capabilities from original native owners, held only in this session.

    Rust's private typed register_module_grant_locked checks the authenticated
    original owner, feature/type and actual manager generation. Browser,
    Component and remote ports cannot register or obtain this session secret.
    There is no startup Module grant or persisted authorization catalogue.
    """

    def __init__(self, session_token: str) -> None:
        self._authentication_context_ref = _session_authentication_ref(session_token)
        self._scopes = {}
        self._epochs = {}
        self._retired_epochs = set()
        self._lock = threading.RLock()

    def register(self, scope: object) -> dict[str, object]:
        strings = {"scope_ref", "auth_epoch", "person_id", "native_principal_id", "workspace_id",
            "module_id", "module_version", "declaration_ref", "owner_instance_ref", "native_runtime_instance_ref"}
        if not isinstance(scope, dict) or set(scope) != strings | {"feature_slices", "task_type_ids", "private_tools"}:
            raise ValueError("native Module registration is invalid")
        values = {key: _component_scope_value(scope[key], max_bytes=256) for key in strings}
        features, types = scope["feature_slices"], scope["task_type_ids"]
        allowed = {"llm.task.submit", "llm.task.get", "llm.task.list", "llm.task.cancel",
            "llm.task.terminal_report.pull", "llm.task.terminal_report.ack"}
        if (not isinstance(features, list) or not features or len(features) > 6
                or any(not isinstance(item, str) or item not in allowed for item in features)
                or len(set(features)) != len(features) or not isinstance(types, list) or len(types) > 128
                or any(not isinstance(item, str) or not item or len(item.encode("utf-8")) > 192 for item in types)
                or len(set(types)) != len(types)
                or (scope["private_tools"] is not None and not isinstance(scope["private_tools"], dict))):
            raise ValueError("native Module declaration is invalid")
        registration = json.loads(json.dumps({**values, "feature_slices": features,
            "task_type_ids": types, "private_tools": scope["private_tools"]}, allow_nan=False))
        source = tuple(values[key] for key in ("person_id", "native_principal_id", "workspace_id"))
        with self._lock:
            if (source, values["auth_epoch"]) in self._retired_epochs:
                raise ValueError("native Module epoch was retired")
            previous = self._epochs.get(source)
            if previous is not None and previous != values["auth_epoch"]:
                if len(self._retired_epochs) >= 512:
                    raise ValueError("native Module epoch capacity exhausted")
                self._retired_epochs.add((source, previous))
                self._scopes = {key: entry for key, entry in self._scopes.items()
                    if tuple(entry[0][field] for field in ("person_id", "native_principal_id", "workspace_id")) != source}
            existing = self._scopes.get(values["scope_ref"])
            if existing is not None:
                if existing[0] != registration:
                    raise ValueError("native Module registration conflicts")
                return self._receipt(existing)
            if len(self._scopes) >= 512:
                raise ValueError("native Module scope capacity exhausted")
            caller = StandardTaskCallerGrant(origin=TaskOriginEnvelope(
                envelope_kind="trusted_task_origin", origin_kind=TaskOriginKind.MODULE,
                owner=OwnerRef(owner_namespace="desktop.module", owner_id="scope:" + _component_scope_digest(
                    values["person_id"], values["native_principal_id"], values["workspace_id"])),
                caller_ref="caller:module:" + _component_scope_digest(values["module_id"],
                    values["owner_instance_ref"], values["scope_ref"]),
                authenticated=True, authentication_context_ref=self._authentication_context_ref,
                beichen_consultation_allowed=False), allowed_task_port_refs=(SIDECAR_MODULE_TASK_PORT_REF,))
            entry = (registration, "module-grant:" + secrets.token_hex(32), caller, _ModuleAuthorizationReferences())
            self._scopes[values["scope_ref"]] = entry
            self._epochs[source] = values["auth_epoch"]
            return self._receipt(entry)

    @staticmethod
    def _receipt(entry):
        return {"schema_version": "1.0", "scope_ref": entry[0]["scope_ref"], "grant_ref": entry[1]}

    def registration(self, scope: object) -> dict[str, object]:
        if (not isinstance(scope, dict) or set(scope) not in (
                {"scope_ref", "grant_ref"}, {"scope_ref", "grant_ref", "task_type_id"})
                or not isinstance(scope.get("scope_ref"), str) or not isinstance(scope.get("grant_ref"), str)):
            raise ValueError("native Module capability is invalid")
        with self._lock:
            entry = self._scopes.get(scope["scope_ref"])
            if entry is None or not secrets.compare_digest(entry[1], scope["grant_ref"]):
                raise ValueError("native Module capability is unavailable")
            return json.loads(json.dumps(entry[0]))

    def grant(self, scope: object, *, feature_slice: str) -> StandardTaskCallerGrant:
        registration = self.registration(scope)
        if feature_slice not in registration["feature_slices"]:
            raise ValueError("native Module feature is not granted")
        task_type = scope.get("task_type_id")
        if ((feature_slice == "llm.task.submit" and (
                (registration["task_type_ids"] and task_type not in registration["task_type_ids"])
                or (not registration["task_type_ids"] and task_type is not None)))
                or (feature_slice != "llm.task.submit" and "task_type_id" in scope)):
            raise ValueError("native Module Task type is not granted")
        with self._lock:
            entry = self._scopes.get(registration["scope_ref"])
            if entry is None or not secrets.compare_digest(entry[1], scope["grant_ref"]):
                raise ValueError("native Module capability was retired")
            return entry[2]

    def authenticate(self, origin: TaskOriginEnvelope) -> TaskOriginEnvelope:
        with self._lock:
            if type(origin) is TaskOriginEnvelope and any(origin == entry[2].origin for entry in self._scopes.values()):
                return origin
        raise ValueError("native Module origin is not registered")

    def cleanup_entry(self, scope):
        if not isinstance(scope, dict) or set(scope) != {"scope_ref", "grant_ref"}:
            raise ValueError("native Module cleanup capability is invalid")
        self.registration(scope)
        with self._lock:
            return self._scopes[scope["scope_ref"]]

    def begin_request(self, scope, request_id, caller_key):
        self.registration(scope)
        with self._lock:
            self._scopes[scope["scope_ref"]][3].requests[request_id] = caller_key

    def observe_submit_reply(self, scope, request_id, payload):
        try:
            reply = validate_json_value(StandardTaskSubmitResponse, payload)
        except (ConfigError, TypeError, ValueError):
            return
        with self._lock:
            entry = self._scopes.get(scope["scope_ref"])
            if entry is None or not secrets.compare_digest(entry[1], scope["grant_ref"]):
                return
            references = entry[3].requests
            key = references.get(request_id)
            if key != reply.caller_idempotency_key or reply.task_port_ref != SIDECAR_MODULE_TASK_PORT_REF:
                return
            if reply.admitted:
                for original_id, original_key in tuple(references.items()):
                    if original_key == key:
                        references.pop(original_id)
            else:
                references.pop(request_id)

    def bind_original_attachment(self, caller, loan_id, attachment):
        if type(attachment) is not TrustedTaskToolAttachment or attachment.caller != caller:
            raise ValueError("native Module cleanup requires the original tool attachment")
        with self._lock:
            entry = next((entry for entry in self._scopes.values() if entry[2] == caller), None)
            if entry is None or loan_id in entry[3].attachments:
                raise ValueError("native Module tool reference is unavailable or already bound")
            entry[3].attachments[loan_id] = attachment

    def cleanup_references(self, entry):
        with self._lock:
            return dict(entry[3].requests), dict(entry[3].attachments)

    def retire_if_unchanged(self, scope, entry, requests, attachments):
        with self._lock:
            if self._scopes.get(scope["scope_ref"]) is not entry:
                raise ValueError("native Module cleanup capability changed")
            if any(requests.get(key) != value for key, value in entry[3].requests.items()):
                return False
            if any(attachments.get(key) is not value for key, value in entry[3].attachments.items()):
                return False
            del self._scopes[scope["scope_ref"]]
            return True


class _ModuleSubmitResponder:
    def __init__(self, original, authority, scope, request_id):
        self._original, self._authority, self._scope, self._request_id = original, authority, scope, request_id

    def complete(self, payload):
        self._authority.observe_submit_reply(self._scope, self._request_id, payload)
        return self._original.complete(payload)

    def fail(self, code, **kwargs):
        # An unconfirmed original request keeps its reference; cleanup may only
        # read that exact original admission key, never recreate or retry it.
        return self._original.fail(code, **kwargs)


class _SidecarHostOriginAuthority:
    def __init__(self, original, modules):
        self._original = original
        self._modules = modules

    def authenticate(self, origin):
        if type(origin) is TaskOriginEnvelope and origin.origin_kind is TaskOriginKind.MODULE and origin.owner.owner_namespace == "desktop.module":
            return self._modules.authenticate(origin)
        return self._original.authenticate(origin)


class _ConfigurationControlPort:
    def __init__(self, service: _CurrentSettingsPort, caller: StandardControlCallerGrant):
        self._service, self._caller = service, caller

    def call(self, payload):
        return self._service.dispatch(payload, caller=self._caller)


class WorkbenchV2SidecarRuntime:
    """Authenticated stdio adapter for Task, Control, and the existing OCR port."""

    def __init__(
        self,
        roots: WorkbenchRoots,
        *,
        session_token: str,
        host_gateway: SidecarHostGateway,
        _host_factory: Callable[..., WorkbenchV2ProductionHost] = (
            prepare_workbench_v2_production_host
        ),
        _ocr_task_manager_factory: Callable[..., WorkbenchOcrTaskManager] = (
            WorkbenchOcrTaskManager
        ),
    ) -> None:
        if type(roots) is not WorkbenchRoots:
            raise TypeError("sidecar Workbench roots are invalid")
        runtime_instance_ref = f"runtime:{secrets.token_hex(16)}"
        roots = replace(roots, runtime_instance_ref=runtime_instance_ref)
        task_grant, control_grant, observer_control_grant = _sidecar_grants(
            session_token
        )
        component_origin_authority = _SidecarComponentOriginAuthority(session_token)
        component_registration_grant = component_origin_authority.grant(
            {
                "person_id": "component-host-registration",
                "component_id": "component-host-registration",
                "instance_id": "component-host-registration",
            }
        )
        beichen_registration_grant = component_origin_authority.beichen_grant(
            {
                "person_id": "beichen-host-registration",
                "workspace_id": "beichen-host-registration",
                "instance_id": "beichen-host-registration",
            }
        )
        resource_structure_registration_grant = (
            component_origin_authority.resource_structure_grant(
                {
                    "person_id": "resource-host-registration",
                    "workspace_id": "resource-host-registration",
                    "instance_id": "resource-host-registration",
                }
            )
        )
        if type(host_gateway) is not SidecarHostGateway:
            raise TypeError("sidecar browser transport gateway is invalid")
        self._roots = roots
        self._runtime_instance_ref = runtime_instance_ref
        self._task_grant = task_grant
        self._component_origin_authority = component_origin_authority
        self._module_origin_authority = _SidecarModuleOriginAuthority(session_token)
        self._component_registration_grant = component_registration_grant
        self._remote_component_registration_grant = component_registration_grant.model_copy(
            update={"allowed_task_port_refs": (REMOTE_COMPONENT_TASK_PORT_REF,)})
        self._beichen_registration_grant = beichen_registration_grant
        self._resource_structure_registration_grant = (
            resource_structure_registration_grant
        )
        self._control_grant = control_grant
        self._observer_control_grant = observer_control_grant
        self._host_factory = _host_factory
        self._ocr_task_manager_factory = _ocr_task_manager_factory
        self._host_gateway = host_gateway
        self._host: WorkbenchV2ProductionHost | None = None
        self._root_authority: _WorkbenchV2ProductionRootAuthority | None = None
        self._configuration_state: WorkbenchV2ConfigurationState | None = None
        self._configuration_only = False
        self._configuration_ocr_owner: ManagedOcrProductionOwner | None = None
        self._activation_failed = False
        self._task_port: WorkbenchV2TaskPort | None = None
        self._control_port: WorkbenchV2ControlPort | None = None
        self._observer_control_port: WorkbenchV2ControlPort | None = None
        self._ocr_tasks: WorkbenchOcrTaskManager | None = None
        self._browser_transport: SidecarBrowserServiceTransport | None = None
        self._resource_structure_transport: (
            SidecarResourceStructureTransport | None
        ) = None
        self._managed_input_resolver: SidecarManagedInputResolver | None = None
        self._private_tool_loans = PrivateTaskToolLoanRegistry()
        self._provider_catalog_authority = ProviderCatalogAuthority(
            roots.data_root / "v2_control"
        )
        from core.shared.model_connection_test import ModelConnectionTester
        self._provider_connection_tester = ModelConnectionTester()
        self._web_management_authority = WebManagementAuthority(
            roots.data_root / "v2_control"
        )
        self._managed_catalog_projection: dict[str, Any] | None = None
        self._web_management_snapshot: dict[str, Any] | None = None
        self._request_failure_diagnostics = RecentRequestFailureDiagnostics()
        self._lock = threading.RLock()
        # Task submissions acquire this lock until their durable admission
        # returns. Provider reconfiguration holds it across the live-task/OCR
        # zero check, retirement, catalog write, and replacement startup.
        self._task_admission_lock = threading.RLock()

    @property
    def terminal_zero_active(self) -> bool:
        with self._lock:
            host = self._host
            return bool(
                self._ocr_tasks is None
                and self._configuration_ocr_owner is None
                and self._root_authority is None
                and (host is None or host.terminal_zero_active)
            )

    def start(self) -> None:
        with self._task_admission_lock, self._lock:
            if self._host is not None or self._root_authority is not None:
                raise RuntimeError("V2 sidecar runtime startup is one-way")
            self._root_authority = _WorkbenchV2ProductionRootAuthority.acquire(self._roots.data_root)
            self._activation_failed = False
            try:
                self._configuration_state = prepare_workbench_v2_configuration(roots=self._roots)
                if self._configuration_state.chat_configured:
                    self._start_chat_host()
                else:
                    self._start_configuration_only()
            except BaseException as error:
                try:
                    self.stop()
                except BaseException as cleanup:
                    error.add_note("sidecar startup cleanup failed: " + type(cleanup).__name__)
                raise

    def _initialize_managed_packages(self):
        declarations = (
            browser_service_managed_package_declaration(self._roots.resource_root),
            beichen_target_managed_package_declaration(self._roots.resource_root),
            resource_structure_managed_package_declaration(self._roots.resource_root),
        )
        authority = ManagedCatalogAuthority(self._roots.data_root)
        catalog = authority.initialize()
        for declaration in declarations:
            existing = next((entry for entry in catalog.entries
                if entry.entry_ref == declaration.mutation.entry.entry_ref), None)
            if existing is None:
                digest = catalog_mutation_request_sha256(
                    expected_revision=catalog.catalog_revision, mutation=declaration.mutation,
                )
                catalog, _receipt, _replayed = authority.apply_mutation(
                    declaration.mutation, expected_revision=catalog.catalog_revision,
                    command_ref=f"bootstrap.managed-package.{digest}",
                    request_sha256=digest, applied_at_unix_ms=0,
                )
            elif existing != declaration.mutation.entry:
                raise RuntimeError("managed package catalog declaration conflicts with release")
        return authority

    def _refresh_configuration_control(self) -> None:
        state = self._configuration_state
        if state is None:
            raise RuntimeError("sidecar configuration authority is unavailable")
        state = replace(state, model_options=_configuration_model_options(
            self._provider_catalog_authority.snapshot()))
        settings = ControlSettingsService(state.settings_store, state.model_options, state.name_catalog)
        settings._validate_model_references(state.settings_store.load())
        service = _CurrentSettingsPort(settings, lambda: time.time_ns() // 1_000_000)
        self._control_port = _ConfigurationControlPort(service, self._control_grant)
        self._observer_control_port = _ConfigurationControlPort(service, self._observer_control_grant)
        self._configuration_state = state

    def _start_configuration_only(self) -> None:
        self._initialize_managed_packages()
        owner = ManagedOcrProductionOwner.prepare(
            roots=self._roots,
            credential_root=self._roots.data_root / "v2_control" / "ocr_model_credentials",
            pp_policy=default_ocr_execution_policy(PP_OCR_MODEL_ID),
            checked_at_unix_ms=max(1, time.time_ns() // 1_000_000),
        )
        self._configuration_ocr_owner = owner
        owner.open()
        snapshot = owner.components.pp_asset_snapshot
        self._ocr_tasks = self._ocr_task_manager_factory(
            self._roots.data_root / "ocr_state", owner.registry,
            chat_route_resolver=None, chat_forward_executor=None, chat_forward_completer=None,
            owns_registry=False, frozen_registry=True,
            preserved_snapshot_pins=(set() if snapshot is None else {
                (snapshot.model_id, snapshot.model_digest_sha256)}),
            runtime_instance_ref=self._runtime_instance_ref,
        )
        self._ocr_tasks.start()
        if self._ocr_tasks.health().get("status") != "healthy":
            raise RuntimeError("llm.workbench.ocr.store_unavailable")
        self._refresh_configuration_control()
        self._web_management_snapshot = self._web_management_authority.freeze_snapshot().model_dump(mode="json")
        self._configuration_only = True
        self._provider_catalog_authority._allow_unconfigured = True

    def _activate_configured_chat(self) -> bool:
        # Caller holds the same admission fence used for provider publication.
        with self._lock:
            if not self._configuration_only:
                return self._host is not None
            state = self._configuration_state
            if state is None or not state.chat_configured:
                return False
            manager = self._ocr_tasks
            health = {} if manager is None else manager.health()
            active = health.get("active_tasks")
            if health.get("status") != "healthy" or type(active) is not int or active < 0:
                raise RuntimeError("llm.workbench.ocr.store_unavailable")
            if active:
                return False
            try:
                manager.stop()
                self._ocr_tasks = None
                self._configuration_ocr_owner.stop()
                self._configuration_ocr_owner = None
                self._configuration_only = False
                self._control_port = self._observer_control_port = None
                self._start_chat_host()
            except BaseException as error:
                self._activation_failed = True
                try:
                    self.stop()
                except BaseException as cleanup:
                    error.add_note("chat activation cleanup failed: " + type(cleanup).__name__)
                raise
            return True

    def _reject_unconfigured_submit(self, request, responder) -> bool:
        if not self._configuration_only:
            return False
        private = "tool_loan" in request.payload
        try:
            activated = self._activate_configured_chat()
        except Exception as error:
            self._record_operation_failure(request, error)
            responder.fail(PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION if private
                else "llm.workbench.operation_failed", retryable=not private)
            return True
        if activated:
            return False
        waiting_for_ocr = bool(self._configuration_state and self._configuration_state.chat_configured)
        diagnostic = "llm.workbench.providers.active_tasks" if waiting_for_ocr else "llm.workbench.chat_unconfigured"
        code = PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION if private else diagnostic
        self._record_management_failure(request, diagnostic)
        responder.fail(code, retryable=waiting_for_ocr and not private)
        return True

    def _start_chat_host(self) -> None:
        with self._lock:
            if self._host is not None:
                raise RuntimeError("V2 sidecar runtime startup is one-way")
            catalog_authority = self._initialize_managed_packages()
            host_ref: dict[str, WorkbenchV2ProductionHost] = {}

            def execution_binding(execution_id: str) -> tuple[str, str | None]:
                origin, task_port_ref, external_task_ref = host_ref[
                    "host"
                ].trusted_task_binding(execution_id)
                return (
                    public_task_ref(
                        origin=origin,
                        task_port_ref=task_port_ref,
                        execution_id=execution_id,
                    ),
                    external_task_ref,
                )

            def managed_input_binding(execution_id: str) -> ManagedInputHostBinding:
                origin, task_port_ref, external_task_ref = host_ref[
                    "host"
                ].trusted_task_binding(execution_id)
                public_execution_ref = public_task_ref(
                    origin=origin,
                    task_port_ref=task_port_ref,
                    execution_id=execution_id,
                )
                if (
                    origin.origin_kind is TaskOriginKind.BEICHEN
                    and task_port_ref == SIDECAR_BEICHEN_TASK_PORT_REF
                    and isinstance(external_task_ref, str)
                    and external_task_ref
                ):
                    return ManagedInputHostBinding(
                        parent_request_id=BEICHEN_INPUT_HOST_ROUTE,
                        operation=BEICHEN_INPUT_HOST_OPERATION,
                        public_execution_ref=public_execution_ref,
                        trusted_payload={"external_task_ref": external_task_ref},
                    )
                if (
                    origin.origin_kind is TaskOriginKind.COMPONENT
                    and task_port_ref in (SIDECAR_COMPONENT_TASK_PORT_REF, REMOTE_COMPONENT_TASK_PORT_REF)
                ):
                    return ManagedInputHostBinding(
                        parent_request_id=COMPONENT_INPUT_HOST_ROUTE,
                        operation=COMPONENT_INPUT_HOST_OPERATION,
                        public_execution_ref=public_execution_ref,
                        trusted_payload={},
                    )
                raise ValueError(
                    "managed input lacks an authorized Task origin binding"
                )

            def resource_structure_execution_binding(
                execution_id: str,
            ) -> tuple[str, str | None]:
                origin, task_port_ref, external_task_ref = host_ref[
                    "host"
                ].trusted_task_binding(execution_id)
                if (
                    origin.origin_kind is not TaskOriginKind.MODULE
                    or task_port_ref != SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF
                    or not external_task_ref
                ):
                    raise ValueError(
                        "resource structure tool lacks its authorized Task binding"
                    )
                return (
                    public_task_ref(
                        origin=origin,
                        task_port_ref=task_port_ref,
                        execution_id=execution_id,
                    ),
                    external_task_ref,
                )

            def beichen_browser_execution(execution_id: str) -> bool:
                origin, task_port_ref, _ = host_ref["host"].trusted_task_binding(execution_id)
                return (origin.origin_kind is TaskOriginKind.BEICHEN
                    and task_port_ref == SIDECAR_BEICHEN_TASK_PORT_REF)

            browser_transport = SidecarBrowserServiceTransport(
                self._host_gateway,
                execution_binding=execution_binding,
                beichen_execution_binding=beichen_browser_execution,
            )
            managed_input_resolver = SidecarManagedInputResolver(
                self._host_gateway,
                execution_binding=managed_input_binding,
            )
            resource_structure_transport = SidecarResourceStructureTransport(
                self._host_gateway,
                execution_binding=resource_structure_execution_binding,
            )
            registrations = (
                build_browser_service_runtime_registration(
                    self._roots.resource_root,
                    transport=browser_transport,
                    artifact_ingestor=ControllerCanonicalToolArtifactIngestor(),
                ),
                build_beichen_target_runtime_registration(
                    self._roots.resource_root,
                    transport=browser_transport,
                    artifact_ingestor=ControllerCanonicalToolArtifactIngestor(),
                ),
                build_resource_structure_runtime_registration(
                    self._roots.resource_root,
                    transport=resource_structure_transport,
                    artifact_ingestor=ControllerCanonicalToolArtifactIngestor(),
                ),
            )
            materialized = ManagedRuntimeMaterializer(
                tool_package_registrations=registrations,
            ).materialize(catalog_authority=catalog_authority)
            browser_descriptor_refs = tuple(
                item.descriptor_ref
                for item in materialized.bundle.descriptors
                if item.origin.package_id == BROWSER_SERVICE_PACKAGE_ID
            )
            beichen_target_descriptor_refs = tuple(
                item.descriptor_ref
                for item in materialized.bundle.descriptors
                if item.origin.package_id == BEICHEN_TARGET_PACKAGE_ID
            )
            resource_structure_descriptor_refs = tuple(
                item.descriptor_ref
                for item in materialized.bundle.descriptors
                if item.origin.package_id == RESOURCE_STRUCTURE_PACKAGE_ID
            )
            host = self._host_factory(
                roots=self._roots,
                _root_authority=self._root_authority,
                task_callers={
                    SIDECAR_TASK_PORT_NAME: self._task_grant,
                    SIDECAR_COMPONENT_TASK_PORT_NAME: (
                        self._component_registration_grant
                    ),
                    REMOTE_COMPONENT_TASK_PORT_NAME: self._remote_component_registration_grant,
                    SIDECAR_BEICHEN_TASK_PORT_NAME: (
                        self._beichen_registration_grant
                    ),
                    SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_NAME: (
                        self._resource_structure_registration_grant
                    ),
                },
                control_callers={
                    SIDECAR_CONTROL_PORT_NAME: self._control_grant,
                    SIDECAR_OBSERVATION_CONTROL_PORT_NAME: (
                        self._observer_control_grant
                    ),
                },
                managed_non_web_tools=materialized.bundle,
                task_port_non_web_tool_refs={
                    SIDECAR_TASK_PORT_REF: browser_descriptor_refs,
                    SIDECAR_COMPONENT_TASK_PORT_REF: (),
                    REMOTE_COMPONENT_TASK_PORT_REF: (),
                    SIDECAR_BEICHEN_TASK_PORT_REF: tuple(
                        sorted(
                            {
                                *browser_descriptor_refs,
                                *beichen_target_descriptor_refs,
                            }
                        )
                    ),
                    SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF: (
                        resource_structure_descriptor_refs
                    ),
                },
                task_port_web_enabled={
                    REMOTE_COMPONENT_TASK_PORT_REF: False,
                    SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF: False,
                },
                expected_managed_catalog_snapshot=materialized.catalog,
                trusted_host_origin_authenticator=_SidecarHostOriginAuthority(
                    self._component_origin_authority, self._module_origin_authority),
            )
            host_ref["host"] = host
            self._host = host
            host.bind_managed_input_resolver(managed_input_resolver)
            ocr_tasks: WorkbenchOcrTaskManager | None = None
            try:
                published = host.start()
                task_port = published.task_port(SIDECAR_TASK_PORT_NAME)
                control_port = published.control_port(SIDECAR_CONTROL_PORT_NAME)
                observer_control_port = published.control_port(
                    SIDECAR_OBSERVATION_CONTROL_PORT_NAME
                )
                ocr_tasks = self._ocr_task_manager_factory(
                    self._roots.data_root / "ocr_state",
                    host.ocr_registry,
                    chat_route_resolver=host.resolve_ocr_chat_route,
                    chat_forward_executor=host.execute_ocr_chat_forward,
                    chat_forward_completer=host.complete_ocr_chat_forward,
                    owns_registry=False,
                    frozen_registry=True,
                    preserved_snapshot_pins=host.ocr_snapshot_pins,
                    runtime_instance_ref=self._runtime_instance_ref,
                )
                # Keep unpublished owners reachable if startup cleanup fails.
                self._ocr_tasks = ocr_tasks
                ocr_tasks.start()
                if ocr_tasks.health().get("status") != "healthy":
                    raise RuntimeError("llm.workbench.ocr.store_unavailable")
                runtime_catalog_revision, runtime_catalog_sha256, registry_sha256 = (
                    host.runtime_publication_identity()
                )
                tool_catalog = host.runtime_tool_catalog_snapshot()
                if (
                    runtime_catalog_revision != materialized.catalog.catalog_revision
                    or runtime_catalog_sha256 != materialized.catalog.catalog_sha256
                    or registry_sha256 != tool_catalog.registry_sha256
                ):
                    raise RuntimeError("managed runtime publication identity is stale")
                managed_catalog_projection = {
                    "schema_version": "2.0",
                    "operation": "llm.management.catalog.snapshot.result",
                    "catalog": materialized.catalog.model_dump(mode="json"),
                    "effective_runtime": materialized.snapshot.model_dump(mode="json"),
                    "runtime_registry_sha256": registry_sha256,
                    "descriptors": [
                        descriptor.model_dump(mode="json")
                        for descriptor in tool_catalog.descriptors
                    ],
                }
                web_management_snapshot = (
                    self._web_management_authority.freeze_snapshot().model_dump(
                        mode="json"
                    )
                )
            except BaseException as startup_error:
                try:
                    self.stop()
                except BaseException as cleanup_error:
                    startup_error.add_note(
                        "V2 sidecar startup cleanup failed: "
                        + type(cleanup_error).__name__
                    )
                raise
            self._host = host
            self._task_port = task_port
            self._control_port = control_port
            self._observer_control_port = observer_control_port
            self._ocr_tasks = ocr_tasks
            self._browser_transport = browser_transport
            self._resource_structure_transport = resource_structure_transport
            self._managed_input_resolver = managed_input_resolver
            self._managed_catalog_projection = managed_catalog_projection
            self._web_management_snapshot = web_management_snapshot
            self._provider_catalog_authority._allow_unconfigured = False

    def stop(self) -> None:
        with self._lock:
            host = self._host
            self._task_port = None
            self._control_port = None
            self._observer_control_port = None
            self._managed_catalog_projection = None
            self._web_management_snapshot = None
            ocr_tasks = self._ocr_tasks
            primary_error: BaseException | None = None
            if ocr_tasks is not None:
                try:
                    ocr_tasks.stop()
                except BaseException as error:
                    primary_error = error
                else:
                    self._ocr_tasks = None
            owner = self._configuration_ocr_owner
            if owner is not None and self._ocr_tasks is None:
                try:
                    owner.stop()
                except BaseException as error:
                    if primary_error is None:
                        primary_error = error
                    else:
                        primary_error.add_note("configuration OCR shutdown also failed: " + type(error).__name__)
                else:
                    self._configuration_ocr_owner = None
            if host is not None and not host.terminal_zero_active:
                try:
                    host.stop()
                except BaseException as error:
                    if primary_error is None:
                        primary_error = error
                    else:
                        primary_error.add_note(
                            "V2 sidecar host shutdown also failed: "
                            + type(error).__name__
                        )
            if host is not None and host.phase is ProductionHostPhase.STOPPED:
                try:
                    host.retire()
                except BaseException as error:
                    if primary_error is None:
                        primary_error = error
                    else:
                        primary_error.add_note(
                            "V2 sidecar host retirement also failed: "
                            + type(error).__name__
                        )
            if host is not None and host.terminal_zero_active:
                self._host = None
                self._browser_transport = None
                self._resource_structure_transport = None
                self._managed_input_resolver = None
            if (primary_error is None and self._host is None and self._ocr_tasks is None
                    and self._configuration_ocr_owner is None):
                authority = self._root_authority
                if authority is not None:
                    authority.close()
                    self._root_authority = None
                self._configuration_only = False
                self._configuration_state = None
            if primary_error is not None:
                raise primary_error
            if not self.terminal_zero_active:
                raise RuntimeError("V2 sidecar runtime did not reach zero-active retirement")

    def handle(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: Any,
    ) -> None:
        request = _normalize_sidecar_request_operation(request)
        if getattr(cancelled, "is_set", lambda: False)():
            responder.fail("sidecar.request_cancelled")
            return
        if request.operation == "system.health":
            self._handle_health(request, responder)
            return
        if request.operation in _PROVIDER_MANAGEMENT_OPERATIONS:
            self._handle_provider_management(
                request,
                _ManagementDiagnosticResponder(request, responder, self._request_failure_diagnostics),
            )
            return
        if request.operation in _DESKTOP_SETTINGS_MANAGEMENT_OPERATIONS:
            self._handle_desktop_settings_management(
                request,
                _ManagementDiagnosticResponder(request, responder, self._request_failure_diagnostics),
            )
            return
        if request.operation in _OCR_OPERATIONS:
            self._handle_ocr(
                request,
                _ManagementDiagnosticResponder(request, responder, self._request_failure_diagnostics),
            )
            return
        if request.operation == "module.llm_workbench.grant.register":
            self._handle_module_grant_register(request, responder)
            return
        if request.operation == "module.llm_workbench.grant.release":
            self._handle_module_grant_release(request, responder)
            return
        if request.operation == "module.llm_workbench.private_tools.prepare":
            self._handle_module_private_tools_prepare(request, responder)
            return
        if request.operation in _MODULE_TASK_OPERATIONS:
            self._handle_module_task(request, responder)
            return
        if request.operation == "component.llm_workbench.private_tools.prepare":
            self._handle_component_private_tools_prepare(request, responder)
            return
        if request.operation == "component.llm_workbench.private_tools.retirement.reconcile":
            self._handle_component_private_tool_retirement(request, responder)
            return
        if request.operation == "component.llm_workbench.delivered-image.read":
            self._handle_component_delivered_image(request, responder)
            return
        if request.operation in _COMPONENT_TASK_OPERATIONS:
            self._handle_component_task(request, responder)
            return
        if request.operation in _REMOTE_COMPONENT_TASK_OPERATIONS:
            self._handle_scoped_task(request, responder,
                operations=_REMOTE_COMPONENT_TASK_OPERATIONS,
                task_port_ref=REMOTE_COMPONENT_TASK_PORT_REF,
                grant=self._component_origin_authority.remote_component_grant)
            return
        from .task_runtime_projection import OPERATIONS as local_task_operations
        if request.operation in local_task_operations:
            self._handle_local_task_projection(request, responder)
            return
        if request.operation in _BEICHEN_TASK_OPERATIONS:
            self._handle_beichen_task(request, responder)
            return
        if request.operation in _RESOURCE_STRUCTURE_TASK_OPERATIONS:
            self._handle_resource_structure_task(request, responder)
            return
        if request.operation == REQUEST_FAILURES_OPERATION:
            self._handle_request_failures(request, responder)
            return
        if request.operation in _OBSERVATION_TASK_OPERATIONS:
            self._handle_observation_task(request, responder)
            return
        payload_operation = request.payload.get("operation")
        if payload_operation != request.operation:
            code = (
                "llm.workbench.settings.request_invalid"
                if request.operation == "llm.control.apply"
                else "llm.workbench.request_invalid"
            )
            self._record_management_failure(request, code)
            responder.fail(code)
            return
        if request.operation == "llm.task.submit":
            with self._task_admission_lock:
                if self._reject_unconfigured_submit(request, responder):
                    return
                with self._lock:
                    port = self._task_port
                if port is None:
                    responder.fail("llm.workbench.runtime_not_started", retryable=True)
                    return
                self._complete_standard_call(
                    responder,
                    lambda: port.call(request.payload),
                    diagnostic_request=request,
                )
            return
        if request.operation in _RECONFIGURATION_FENCED_CONTROL_OPERATIONS:
            # Do not capture a control port before taking the admission fence:
            # provider replacement may retire and republish the running host
            # while this request waits.  Once admitted, this call and provider
            # preflight/retirement/rebuild observe one configuration epoch.
            with self._task_admission_lock:
                with self._lock:
                    port = self._control_port
                if port is None:
                    self._record_management_failure(request, "llm.workbench.runtime_not_started")
                    responder.fail("llm.workbench.runtime_not_started", retryable=True)
                    return
                self._complete_standard_call(
                    responder,
                    lambda: port.call(request.payload),
                    diagnostic_request=request,
                )
            return
        with self._lock:
            if request.operation.startswith("llm.task."):
                port: WorkbenchV2TaskPort | WorkbenchV2ControlPort | None = (
                    self._task_port
                )
            elif request.operation.startswith("llm.control."):
                port = self._control_port
            else:
                responder.fail("sidecar.operation_unsupported")
                return
        if port is None:
            responder.fail("llm.workbench.runtime_not_started", retryable=True)
            return
        self._complete_standard_call(
            responder,
            lambda: port.call(request.payload),
            diagnostic_request=request,
        )

    def _handle_local_task_projection(self, request, responder):
        from .task_runtime_projection import LocalTaskProjectionScope
        if set(request.payload) != {"caller_scope", "task"}:
            responder.fail("standard_task.request_invalid")
            return
        try:
            native = request.payload["caller_scope"]
            if not isinstance(native, dict) or set(native) != {
                    "principal_id", "owner_person_id", "workspace_id", "source_id"}:
                raise ValueError("invalid local native scope")
            person_id = _component_scope_value(native["owner_person_id"], max_bytes=128)
            scope = LocalTaskProjectionScope.model_validate({
                "principal_id": native["principal_id"], "workspace_id": native["workspace_id"],
                "source_id": native["source_id"], "owner": {"owner_namespace": "desktop.component",
                    "owner_id": "person:" + _component_scope_digest(person_id)}}, strict=False)
        except (ValidationError, ValueError, TypeError):
            responder.fail("standard_task.owner_denied")
            return
        with self._lock:
            host = self._host
        if host is None:
            responder.fail("standard_task.owner_unavailable", retryable=True)
            return
        def call():
            try:
                return host.dispatch_trusted_local_task_projection(
                    operation=request.operation, scope=scope, payload=request.payload["task"])
            except StandardPortProtocolError as error:
                return {"error": error.error.model_dump(mode="json")}
        self._complete_standard_call(responder, call)

    def _handle_provider_management(
        self,
        request: SidecarRequest,
        responder: _ManagementDiagnosticResponder,
    ) -> None:
        if request.payload.get("operation") != request.operation:
            responder.fail("llm.workbench.providers.request_invalid")
            return
        if request.operation == "llm.management.providers.test":
            from .provider_connection_test import prepare_provider_connection_test
            if request.payload.get("schema_version") != "2.0":
                responder.fail("llm.workbench.providers.request_invalid")
                return
            payload = {key: value for key, value in request.payload.items() if key not in {"operation", "schema_version"}}
            responder.complete(self._provider_connection_tester.run(
                payload, lambda channel_id, model_id: prepare_provider_connection_test(
                    self._provider_catalog_authority, channel_id, model_id),
            ))
            return
        try:
            if request.operation == "llm.management.providers.snapshot":
                snapshot_request = validate_json_value(
                    ProviderCatalogSnapshotRequest,
                    request.payload
                )
                del snapshot_request
            else:
                apply_request = validate_json_value(
                    ProviderCatalogApplyRequest,
                    request.payload
                )
        except (ConfigError, ValidationError) as error:
            responder.fail(provider_request_error_code(error), error=error)
            return

        if request.operation == "llm.management.providers.snapshot":
            try:
                snapshot = self._provider_catalog_authority.snapshot()
            except ProviderManagementError as error:
                responder.fail(
                    _provider_management_error_code(error),
                    retryable=True,
                    error=error,
                )
                return
            responder.complete(snapshot.model_dump(mode="json"))
            return

        self._apply_provider_management(apply_request, responder)

    def _handle_desktop_settings_management(
        self,
        request: SidecarRequest,
        responder: _ManagementDiagnosticResponder,
    ) -> None:
        if request.payload.get("operation") != request.operation:
            responder.fail("llm.workbench.settings.request_invalid")
            return
        try:
            if request.operation == DESKTOP_MANAGED_CATALOG_SNAPSHOT_OPERATION:
                validate_json_value(DesktopManagedCatalogSnapshotRequest, request.payload)
                with self._lock:
                    projection = self._managed_catalog_projection
                if projection is None:
                    responder.fail("llm.workbench.runtime_not_started", retryable=True)
                    return
                responder.complete(dict(projection))
                return
            if request.operation == DESKTOP_WEB_SNAPSHOT_OPERATION:
                validate_json_value(DesktopWebManagementSnapshotRequest, request.payload)
                try:
                    snapshot = self._web_management_authority.freeze_snapshot()
                except WebManagementError as error:
                    responder.fail("llm.workbench.web.unavailable", retryable=True, error=error)
                    return
                responder.complete(snapshot.model_dump(mode="json"))
                return
            apply_request = validate_json_value(
                DesktopWebManagementApplyRequest,
                request.payload,
            )
        except (ConfigError, ValidationError) as error:
            responder.fail(
                "llm.workbench.web.request_invalid"
                if request.operation in {DESKTOP_WEB_APPLY_OPERATION, DESKTOP_WEB_SNAPSHOT_OPERATION}
                else "llm.workbench.settings.request_invalid",
                error=error,
            )
            return
        self._apply_web_management(apply_request, responder)

    def _apply_web_management(
        self,
        request: DesktopWebManagementApplyRequest,
        responder: _ManagementDiagnosticResponder,
    ) -> None:
        with self._task_admission_lock:
            try:
                current = self._web_management_authority.freeze_snapshot()
            except WebManagementError as error:
                responder.fail("llm.workbench.web.unavailable", retryable=True, error=error)
                return
            if current.revision != request.expected_revision:
                responder.fail("llm.workbench.web.settings_conflict", retryable=True)
                return
            mutation = request.mutation
            if isinstance(
                mutation,
                (DesktopWebCredentialSetMutation, DesktopWebCredentialClearMutation),
            ):
                if mutation.expected_credential_generation != current.credential_generation:
                    responder.fail("llm.workbench.web.credential_conflict", retryable=True)
                    return
                if current.credential_ref is None:
                    responder.fail("llm.workbench.web.credential_not_supported")
                    return

            with self._lock:
                host = self._host
                ocr_tasks = self._ocr_tasks
            if (
                host is None
                or host.phase is not ProductionHostPhase.RUNNING
                or ocr_tasks is None
            ):
                responder.fail("llm.workbench.web.unavailable", retryable=True)
                return
            try:
                live_task_count = host.reconfiguration_live_task_count()
                ocr_health = ocr_tasks.health()
                ocr_active_count = ocr_health.get("active_tasks")
                if (
                    ocr_health.get("status") != "healthy"
                    or type(live_task_count) is not int
                    or live_task_count < 0
                    or type(ocr_active_count) is not int
                    or ocr_active_count < 0
                ):
                    raise RuntimeError("web management activity facts are invalid")
            except (ProductionHostError, RuntimeError, TypeError, ValueError) as error:
                responder.fail("llm.workbench.web.unavailable", retryable=True, error=error)
                return
            if live_task_count or ocr_active_count:
                responder.fail("llm.workbench.web.active_tasks", retryable=True)
                return

            try:
                host.preflight_persisted_rebuild()
            except (ProductionHostError, RuntimeError, TypeError, ValueError) as error:
                responder.fail("llm.workbench.web.rebuild_failed", retryable=True, error=error)
                return

            try:
                self.stop()
            except Exception as error:
                responder.fail("llm.workbench.web.unavailable", retryable=True, error=error)
                return
            if not self.terminal_zero_active:
                responder.fail("llm.workbench.web.unavailable", retryable=True)
                return

            try:
                disposition, snapshot = apply_web_management_mutation(
                    self._web_management_authority,
                    request,
                )
            except WebManagementRevisionConflict as error:
                self._restore_web_runtime_after_failed_apply()
                responder.fail("llm.workbench.web.settings_conflict", retryable=True, error=error)
                return
            except WebCredentialGenerationConflict as error:
                self._restore_web_runtime_after_failed_apply()
                responder.fail("llm.workbench.web.credential_conflict", retryable=True, error=error)
                return
            except WebManagementError as error:
                self._restore_web_runtime_after_failed_apply()
                responder.fail("llm.workbench.web.apply_failed", retryable=True, error=error)
                return

            try:
                self.start()
                with self._lock:
                    running_snapshot = self._web_management_snapshot
                if running_snapshot != snapshot.model_dump(mode="json"):
                    raise RuntimeError("web runtime settings identity is unavailable")
            except Exception as error:
                self._stop_failed_provider_replacement()
                responder.fail("llm.workbench.web.persisted_rebuild_failed", retryable=True, error=error)
                return
            responder.complete(
                {
                    "schema_version": "1.0",
                    "operation": "llm.management.web.apply.result",
                    "disposition": disposition,
                    "snapshot": snapshot.model_dump(mode="json"),
                    "effect_boundary": "zero-active-rebuild",
                }
            )

    def _restore_web_runtime_after_failed_apply(self) -> None:
        try:
            self.start()
        except Exception:
            self._stop_failed_provider_replacement()

    def _apply_provider_management(
        self,
        request: ProviderCatalogApplyRequest,
        responder: _ManagementDiagnosticResponder,
    ) -> None:
        """Commit and publish provider definitions without restarting task owners."""

        authority = self._provider_catalog_authority
        command_ref = control_command_id(
            caller=self._control_grant,
            operation=request.operation,
            caller_idempotency_key=request.caller_idempotency_key,
            target_ref=_provider_catalog_target_ref(request.mutation),
        )
        request_sha256 = provider_catalog_request_sha256(request)
        with self._task_admission_lock:
            try:
                catalog, receipt, _replayed = authority.preflight_mutation(
                    request,
                    command_ref=command_ref,
                    request_sha256=request_sha256,
                )
            except ProviderManagementError as error:
                responder.fail(
                    _provider_management_error_code(error),
                    retryable=_provider_management_error_retryable(error),
                    error=error,
                )
                return

            with self._lock:
                host = self._host
                ocr_tasks = self._ocr_tasks
                configuration_only = self._configuration_only
            if (
                (not configuration_only and (
                    host is None or host.phase is not ProductionHostPhase.RUNNING))
                or ocr_tasks is None
            ):
                responder.fail("llm.workbench.providers.unavailable", retryable=True)
                return

            if not configuration_only and receipt is not None and self._runtime_matches_provider_catalog(
                host,
                catalog_revision=catalog.catalog_revision,
                catalog_sha256=catalog.catalog_sha256,
            ):
                responder.complete(
                    _provider_management_apply_payload(
                        ProviderCatalogApplyResult(
                            disposition=ProviderCatalogMutationDisposition.REPLAYED,
                            snapshot=catalog,
                            receipt=receipt,
                        )
                    )
                )
                return

            if receipt is None:
                try:
                    result = authority.apply_mutation(
                        request,
                        command_ref=command_ref,
                        request_sha256=request_sha256,
                    )
                except ProviderCatalogPartialCommitError as error:
                    responder.fail("llm.workbench.providers.partial_commit", retryable=True, error=error)
                    return
                except ProviderManagementError as error:
                    responder.fail(
                        _provider_management_error_code(error),
                        retryable=_provider_management_error_retryable(error),
                        error=error,
                    )
                    return
            else:
                result = ProviderCatalogApplyResult(
                    disposition=ProviderCatalogMutationDisposition.REPLAYED,
                    snapshot=catalog,
                    receipt=receipt,
                )

            try:
                if configuration_only:
                    self._refresh_configuration_control()
                    self._activate_configured_chat()
                else:
                    host.publish_provider_catalog(result.snapshot)
                    if not self._runtime_matches_provider_catalog(
                        host,
                        catalog_revision=result.snapshot.catalog_revision,
                        catalog_sha256=result.snapshot.catalog_sha256,
                    ):
                        raise RuntimeError("provider runtime catalog identity is unavailable")
            except Exception as error:
                responder.fail("llm.workbench.providers.rebuild_failed", retryable=True, error=error)
                return
            responder.complete(_provider_management_apply_payload(result))

    def _runtime_matches_provider_catalog(
        self,
        host: WorkbenchV2ProductionHost,
        *,
        catalog_revision: int,
        catalog_sha256: str,
    ) -> bool:
        try:
            return host.runtime_provider_catalog_identity() == (
                catalog_revision,
                catalog_sha256,
            )
        except (ProductionHostError, RuntimeError, TypeError, ValueError):
            return False

    def _stop_failed_provider_replacement(self) -> None:
        try:
            self.stop()
        except Exception:
            return

    def _handle_module_grant_register(self, request, responder):
        if set(request.payload) != {"schema_version", "scope"} or request.payload.get("schema_version") != "1.0":
            responder.fail("llm.workbench.request_invalid")
            return
        with self._lock:
            if self._host is None and not self._configuration_only:
                responder.fail("llm.workbench.runtime_not_started", retryable=True)
                return
        try:
            result = self._module_origin_authority.register(request.payload["scope"])
        except (TypeError, ValueError, KeyError):
            responder.fail("llm.workbench.request_invalid")
            return
        responder.complete(result)

    def _handle_module_task(self, request, responder):
        if request.operation == "module.llm_workbench.task.submit":
            with self._task_admission_lock:
                if self._reject_unconfigured_submit(request, responder):
                    return
        feature = _MODULE_TASK_OPERATIONS[request.operation].replace("terminal-report", "terminal_report")
        observer = responder
        if request.operation == "module.llm_workbench.task.submit" and set(request.payload) in (
                {"caller_scope", "task"}, {"caller_scope", "task", "tool_loan"}):
            from .standard_task_port import parse_standard_task_request
            try:
                scope = request.payload["caller_scope"]
                self._module_origin_authority.grant(scope, feature_slice=feature)
                task = parse_standard_task_request(request.payload["task"])
                if task.operation == "llm.task.submit" and task.task_port_ref == SIDECAR_MODULE_TASK_PORT_REF:
                    self._module_origin_authority.begin_request(scope, request.request_id, task.caller_idempotency_key)
                    observer = _ModuleSubmitResponder(responder, self._module_origin_authority, scope, request.request_id)
            except (KeyError, TypeError, ValueError, StandardPortFailure):
                pass
        self._handle_scoped_task(request, observer, operations=_MODULE_TASK_OPERATIONS,
            task_port_ref=SIDECAR_MODULE_TASK_PORT_REF,
            grant=lambda scope: self._module_origin_authority.grant(scope, feature_slice=feature))

    def _handle_module_grant_release(self, request, responder):
        if set(request.payload) != {"caller_scope", "loan_refs"}:
            responder.fail("llm.workbench.request_invalid")
            return
        refs = request.payload["loan_refs"]
        if (not isinstance(refs, list) or any(not isinstance(value, str) or not value or len(value) > 192 for value in refs)
                or len(refs) != len(set(refs))):
            responder.fail("llm.workbench.request_invalid")
            return
        scope = request.payload["caller_scope"]
        try:
            entry = self._module_origin_authority.cleanup_entry(scope)
        except (KeyError, TypeError, ValueError):
            responder.fail("llm.workbench.request_invalid")
            return
        released = False
        # This is the existing admission fence, not a new cleanup scheduler.
        # Origin authentication happens again during actual Task dispatch.
        with self._task_admission_lock:
            with self._lock:
                host = self._host
            if host is None:
                if self._configuration_only:
                    requests, attachments = self._module_origin_authority.cleanup_references(entry)
                    released = (not refs and not requests and not attachments
                        and self._module_origin_authority.retire_if_unchanged(scope, entry, requests, attachments))
                    responder.complete({"schema_version": "1.0", "scope_ref": scope["scope_ref"], "released": released})
                    return
                responder.fail("llm.workbench.runtime_not_started", retryable=True)
                return
            try:
                requests, attachments = self._module_origin_authority.cleanup_references(entry)
                tools_released = all(attachment.released for attachment in attachments.values())
                tools_released = tools_released and all(
                    loan_id in attachments and attachments[loan_id].released for loan_id in refs)
                if tools_released:
                    from .task_runtime_admission import CurrentTaskAdmissionStatusResponse
                    known = True
                    for key in set(requests.values()):
                        status = host.dispatch_trusted_host_task(caller=entry[2], payload={
                            "schema_version": "2.0", "operation": "llm.task.admission-status",
                            "caller_idempotency_key": key, "task_port_ref": SIDECAR_MODULE_TASK_PORT_REF})
                        if (type(status) is not CurrentTaskAdmissionStatusResponse or status.state != "current"
                                or status.worker_submitted is not True or status.dispatch_phase != "submitted"
                                or status.error is not None or status.caller_idempotency_key != key
                                or status.task_port_ref != SIDECAR_MODULE_TASK_PORT_REF):
                            known = False
                            break
                    if known:
                        tasks = host.dispatch_trusted_host_task(caller=entry[2], payload={
                            "schema_version": "2.0", "operation": "llm.task.list", "limit": 1,
                            "lifecycle_states": [state.value for state in TaskLifecycleState if state is not TaskLifecycleState.TERMINAL]})
                        reports = host.dispatch_trusted_host_task(caller=entry[2], payload={
                            "schema_version": "2.0", "operation": "llm.task.terminal-report.pull", "limit": 1})
                        if (type(tasks) is StandardTaskListResponse and not tasks.tasks and tasks.next_cursor is None
                                and type(reports) is StandardTaskTerminalReportPullResponse and not reports.reports):
                            released = self._module_origin_authority.retire_if_unchanged(scope, entry, requests, attachments)
            except Exception:
                # Probe failure is Unknown, never proof of zero responsibility.
                pass
        responder.complete({"schema_version": "1.0", "scope_ref": scope["scope_ref"], "released": released})

    def _handle_module_private_tools_prepare(self, request, responder):
        from .task_tool_prepare import prepare_module_private_tools
        if set(request.payload) != {"caller_scope"}:
            responder.fail("llm.workbench.request_invalid")
            return
        try:
            caller = self._module_origin_authority.grant(request.payload["caller_scope"], feature_slice="llm.task.submit")
            registration = self._module_origin_authority.registration(request.payload["caller_scope"])
            if registration["private_tools"] is None:
                raise ValueError("native Module did not declare private tools")
        except (TypeError, ValueError, KeyError):
            responder.fail("llm.workbench.request_invalid")
            return
        with self._lock:
            if self._host is None:
                responder.fail("llm.workbench.chat_unconfigured" if self._configuration_only
                    else "llm.workbench.runtime_not_started", retryable=not self._configuration_only)
                return
        self._complete_standard_call(responder, lambda: prepare_module_private_tools(caller=caller,
            module_id=registration["module_id"], module_version=registration["module_version"],
            declaration_ref=registration["declaration_ref"], declaration=registration["private_tools"]),
            diagnostic_request=request)

    def _handle_component_private_tools_prepare(self, request, responder):
        from .task_tool_prepare import prepare_component_private_tools

        if set(request.payload) != {"caller_scope", "declaration"}:
            responder.fail("llm.workbench.request_invalid")
            return
        try:
            caller = self._component_origin_authority.grant(request.payload["caller_scope"])
            declaration = request.payload["declaration"]
            component_id = request.payload["caller_scope"]["component_id"]
        except (TypeError, ValueError, KeyError):
            responder.fail("llm.workbench.request_invalid")
            return
        with self._lock:
            host = self._host
        if host is None:
            responder.fail("llm.workbench.chat_unconfigured" if self._configuration_only
                else "llm.workbench.runtime_not_started", retryable=not self._configuration_only)
            return
        self._complete_standard_call(responder, lambda: prepare_component_private_tools(
            caller=caller, component_id=component_id, declaration=declaration),
            diagnostic_request=request)

    def _handle_component_private_tool_retirement(self, request, responder):
        if set(request.payload) != {"caller_scope", "loan_id", "execution_ref"}:
            responder.fail("llm.workbench.request_invalid")
            return
        try:
            caller = self._component_origin_authority.grant(request.payload["caller_scope"])
            # Parse only the internal reference shape. This is not a Task or a
            # declaration of authority from its body; the registry owns the link.
            reference = PrivateTaskToolRetirementResponse.model_validate_json(json.dumps({
                "loan_id": request.payload["loan_id"], "execution_ref": request.payload["execution_ref"],
                "released": False}))
        except (TypeError, ValueError):
            responder.fail("llm.workbench.request_invalid")
            return
        self._complete_standard_call(responder, lambda: reference.model_copy(update={
            "released": self._private_tool_loans.reconcile(caller=caller,
                loan_id=reference.loan_id, public_execution_ref=reference.execution_ref)}),
            diagnostic_request=request)

    def _handle_component_delivered_image(self, request: SidecarRequest, responder: SidecarResponder) -> None:
        if set(request.payload) != {"caller_scope", "task"}:
            responder.fail("component_image.request_invalid")
            return
        try:
            caller = self._component_origin_authority.grant(request.payload["caller_scope"])
        except (TypeError, ValueError):
            responder.fail("component_image.scope_denied")
            return
        with self._lock:
            host = self._host
        if host is None:
            responder.fail("llm.workbench.runtime_not_started", retryable=True)
            return
        from .component_delivered_images import ComponentDeliveredImageError
        try:
            result = host.read_trusted_component_delivered_image(caller=caller, request=request.payload["task"])
        except ComponentDeliveredImageError as error:
            responder.complete({"error_code": str(error)})
            return
        except Exception:
            responder.complete({"error_code": "component_image.read_failed"})
            return
        responder.complete(result)

    def _handle_component_task(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        self._handle_scoped_task(
            request,
            responder,
            operations=_COMPONENT_TASK_OPERATIONS,
            task_port_ref=SIDECAR_COMPONENT_TASK_PORT_REF,
            grant=self._component_origin_authority.grant,
        )

    def _handle_beichen_task(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        self._handle_scoped_task(
            request,
            responder,
            operations=_BEICHEN_TASK_OPERATIONS,
            task_port_ref=SIDECAR_BEICHEN_TASK_PORT_REF,
            grant=self._component_origin_authority.beichen_grant,
        )

    def _handle_resource_structure_task(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        task = request.payload.get("task")
        if request.operation == "resource.llm_workbench.task.submit" and (
            not isinstance(task, dict)
            or set(task) - _RESOURCE_STRUCTURE_SUBMIT_FIELDS
            or not isinstance(task.get("external_task_ref"), str)
            or not task.get("external_task_ref")
        ):
            responder.fail(
                PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
                if "tool_loan" in request.payload else "llm.workbench.request_invalid"
            )
            return
        self._handle_scoped_task(
            request,
            responder,
            operations=_RESOURCE_STRUCTURE_TASK_OPERATIONS,
            task_port_ref=SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF,
            grant=self._component_origin_authority.resource_structure_grant,
        )

    def _handle_observation_task(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        if request.payload.get("operation") != request.operation:
            responder.fail("llm.workbench.request_invalid")
            return
        if (
            request.operation in {"llm.observation.task.timing.get", "llm.observation.task.failures.get"}
            and request.payload.get("view") != "task-state"
        ):
            responder.fail("llm.workbench.request_invalid")
            return
        payload = dict(request.payload)
        payload["operation"] = _OBSERVATION_TASK_OPERATIONS[request.operation]

        def dispatch() -> None:
            with self._lock:
                port = self._observer_control_port
            if port is None:
                responder.fail("llm.workbench.runtime_not_started", retryable=True)
                return
            self._complete_standard_call(
                responder,
                lambda: port.call(payload),
                diagnostic_request=request,
            )

        if request.operation == "llm.observation.task.timing.capture":
            # Arming and task admission must observe the same runtime epoch.
            with self._task_admission_lock:
                dispatch()
        else:
            dispatch()

    def _handle_request_failures(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        payload = request.payload
        if (
            set(payload) != {"schema_version", "operation", "limit"}
            or payload.get("schema_version") != "2.0"
            or payload.get("operation") != REQUEST_FAILURES_OPERATION
            or type(payload.get("limit")) is not int
            or not 1 <= payload["limit"] <= 8
        ):
            responder.fail("llm.workbench.request_invalid")
            return
        failures, truncated = self._request_failure_diagnostics.recent(
            limit=payload["limit"]
        )
        responder.complete(
            {
                "schema_version": "2.0",
                "operation": REQUEST_FAILURES_RESULT_OPERATION,
                "failures": failures,
                "truncated": truncated,
            }
        )

    def _handle_scoped_task(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        *,
        operations: dict[str, str],
        task_port_ref: str,
        grant: Callable[[object], StandardTaskCallerGrant],
    ) -> None:
        def reject_before_adoption(code, *, retryable=False):
            # Native correlates this private failure with its original request
            # and held loan. An unvalidated loan_id must never select cleanup.
            responder.fail(
                PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION if "tool_loan" in request.payload else code,
                retryable=retryable,
            )

        if set(request.payload) not in (
            {"caller_scope", "task"}, {"caller_scope", "task", "tool_loan"},
        ):
            reject_before_adoption("llm.workbench.request_invalid")
            return
        task = request.payload.get("task")
        if not isinstance(task, dict):
            reject_before_adoption("llm.workbench.request_invalid")
            return
        operation = operations[request.operation]
        if (
            task.get("operation") != operation
            or task.get("schema_version") != "2.0"
            or (
                operation == "llm.task.submit"
                and task.get("task_port_ref") != task_port_ref
            )
        ):
            reject_before_adoption("llm.workbench.request_invalid")
            return
        try:
            caller = grant(request.payload.get("caller_scope"))
            native_loan = None
            if "tool_loan" in request.payload:
                if (operation != "llm.task.submit"
                        or caller.origin.origin_kind not in {TaskOriginKind.COMPONENT, TaskOriginKind.MODULE}
                        or caller.remote_provenance is not None):
                    raise ValueError("private tools require a local caller's submit envelope")
                native_loan = NativeTaskToolLoan.model_validate_json(
                    json.dumps(request.payload["tool_loan"]))
        except (TypeError, ValueError, ValidationError):
            reject_before_adoption("llm.workbench.request_invalid")
            return
        def dispatch() -> None:
            if operation == "llm.task.submit" and self._reject_unconfigured_submit(request, responder):
                return
            with self._lock:
                host = self._host
            if host is None:
                reject_before_adoption("llm.workbench.runtime_not_started", retryable=True)
                return
            self._complete_standard_call(
                responder,
                lambda: self._dispatch_task_with_managed_inputs(
                    host, caller, task, native_loan=native_loan),
                diagnostic_request=request,
            )

        if operation == "llm.task.submit":
            with self._task_admission_lock:
                dispatch()
            return
        dispatch()

    def _dispatch_task_with_managed_inputs(
        self,
        host: WorkbenchV2ProductionHost,
        caller: StandardTaskCallerGrant,
        task: dict[str, object],
        *,
        native_loan: NativeTaskToolLoan | None = None,
    ) -> object:
        if native_loan is None:
            result = host.dispatch_trusted_host_task(caller=caller, payload=task)
        else:
            registry = getattr(self, "_private_tool_loans", None)
            attachment = build_sidecar_task_tool_attachment(
                gateway=self._host_gateway,
                native_loan=native_loan,
                caller=caller,
                request=task,
                on_released=None if registry is None else registry.observe_native_release,
            )
            if caller.origin.origin_kind is TaskOriginKind.MODULE and caller.origin.owner.owner_namespace == "desktop.module":
                self._module_origin_authority.bind_original_attachment(caller, native_loan.loan_id, attachment)
            try:
                result = host.dispatch_trusted_host_task(
                    caller=caller, payload=task, tool_attachment=attachment)
            except Exception as error:
                if attachment.adopted:
                    raise
                try:
                    attachment.release_unadopted()
                except Exception as cleanup_error:
                    raise PrivateToolLoanNotAdopted(
                        PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION) from cleanup_error
                raise PrivateToolLoanNotAdopted(
                    PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION) from error
            else:
                # A duplicate submission does not adopt this new loan. Lost
                # cleanup ACKs still carry proof about this unused loan only.
                if not attachment.adopted:
                    try:
                        attachment.release_unadopted()
                    except Exception as cleanup_error:
                        raise PrivateToolLoanNotAdopted(
                            PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION) from cleanup_error
            finally:
                if registry is not None and attachment.adopted:
                    registry.register(native_loan.loan_id, attachment)
        resolver = self._managed_input_resolver
        if resolver is None:
            return result
        if isinstance(result, StandardTaskTerminalReportPullResponse):
            for report in result.reports:
                resolver.observe_terminal_report(
                    report_ref=report.report_ref,
                    public_execution_ref=report.execution_ref,
                )
        elif (
            isinstance(result, StandardTaskTerminalReportAckResponse)
            and result.acknowledged
        ):
            execution_id = resolver.execution_for_report(result.report_ref)
            if execution_id is not None:
                release_probe = getattr(host, "record_task_release_probe", None)
                if callable(release_probe):
                    release_probe(
                        execution_id,
                        resource="managed-inputs",
                        phase="after-terminal-report-ack",
                        outcome="started",
                    )
                try:
                    host.release_managed_inputs(execution_id)
                except Exception:
                    if callable(release_probe):
                        release_probe(
                            execution_id,
                            resource="managed-inputs",
                            phase="after-terminal-report-ack",
                            outcome="failed",
                        )
                    raise
                if callable(release_probe):
                    release_probe(
                        execution_id,
                        resource="managed-inputs",
                        phase="after-terminal-report-ack",
                        outcome="released",
                    )
                resolver.released_report(result.report_ref)
        return result

    def _complete_standard_call(
        self,
        responder: SidecarResponder,
        call: Callable[[], object],
        *,
        diagnostic_request: SidecarRequest | None = None,
    ) -> None:
        try:
            result = call()
            if (isinstance(result, StandardControlApplyResponse) and result.error is None
                    and self._configuration_only):
                self._activate_configured_chat()
            try:
                payload = result.model_dump(mode="json")
                if not isinstance(payload, dict):
                    raise TypeError("standard port response is not a JSON object")
            finally:
                self._release_terminal_browser_owners(result)
            if isinstance(result, StandardControlApplyResponse) and result.error is not None:
                self._record_management_failure(diagnostic_request, result.error.code)
            responder.complete(payload)
            registry = getattr(self, "_private_tool_loans", None)
            if registry is not None:
                try:
                    registry.observe_cancellation(result, gateway=self._host_gateway)
                except Exception:
                    # Private cleanup/notifications cannot replace or delay
                    # the original public Task/Control cancellation receipt.
                    pass
        except PrivateToolLoanNotAdopted as error:
            self._record_submit_rejection(diagnostic_request, error)
            responder.fail(PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION)
        except StandardPortProtocolError as error:
            self._record_submit_rejection(diagnostic_request, error)
            code = (
                "llm.workbench.settings.request_invalid"
                if diagnostic_request is not None and diagnostic_request.operation == "llm.control.apply"
                else "llm.workbench.request_invalid"
            )
            self._record_management_failure(diagnostic_request, code, error=error)
            responder.fail(code)
        except StandardPortAuthorizationError as error:
            self._record_management_failure(diagnostic_request, "llm.workbench.operation_forbidden", error=error)
            responder.fail("llm.workbench.operation_forbidden")
        except StandardPortFailure as error:
            self._record_management_failure(diagnostic_request, "llm.workbench.operation_failed", error=error)
            responder.fail("llm.workbench.operation_failed")
        except KernelDormantError as error:
            self._record_management_failure(diagnostic_request, "llm.workbench.runtime_not_started", error=error)
            responder.fail("llm.workbench.runtime_not_started", retryable=True)
        except (TypeError, ValueError) as error:
            self._record_submit_rejection(diagnostic_request, error)
            code = (
                "llm.workbench.settings.request_invalid"
                if diagnostic_request is not None and diagnostic_request.operation == "llm.control.apply"
                else "llm.workbench.request_invalid"
            )
            self._record_management_failure(diagnostic_request, code, error=error)
            responder.fail(code)
        except Exception as error:
            self._record_operation_failure(diagnostic_request, error)
            responder.fail("llm.workbench.operation_failed", retryable=True)

    def _record_management_failure(
        self,
        request: SidecarRequest | None,
        code: str,
        *,
        error: BaseException | None = None,
    ) -> None:
        if request is None:
            return
        try:
            self._request_failure_diagnostics.record_management_failure(
                trace=request.trace,
                operation=request.operation,
                error_code=code,
                error=error,
            )
        except Exception:
            return

    def _record_submit_rejection(
        self,
        request: SidecarRequest | None,
        error: BaseException,
    ) -> None:
        if request is None:
            return
        payload_operation = request.payload.get("operation")
        nested_task = request.payload.get("task")
        if not isinstance(payload_operation, str) and isinstance(nested_task, dict):
            payload_operation = nested_task.get("operation")
        if payload_operation != "llm.task.submit":
            return
        try:
            self._request_failure_diagnostics.record_submit_rejection(
                trace=request.trace,
                error=error,
            )
        except Exception:
            return

    def _record_operation_failure(
        self,
        request: SidecarRequest | None,
        error: BaseException,
    ) -> None:
        if request is None:
            return
        if request.operation == "llm.control.apply":
            self._record_management_failure(request, "llm.workbench.operation_failed", error=error)
            return
        payload = request.payload
        nested_task = payload.get("task")
        if not isinstance(nested_task, dict):
            nested_task = None
        operation = payload.get("operation")
        if not isinstance(operation, str) and nested_task is not None:
            operation = nested_task.get("operation")
        if not isinstance(operation, str):
            operation = request.operation
        execution_ref = payload.get("execution_ref")
        if execution_ref is None and nested_task is not None:
            execution_ref = nested_task.get("execution_ref")
        try:
            self._request_failure_diagnostics.record_operation_failure(
                request_id=request.request_id,
                operation=operation,
                execution_ref=execution_ref,
                error=error,
            )
        except Exception:
            return

    def _release_terminal_browser_owners(self, result: object) -> None:
        transport = self._browser_transport
        if transport is None:
            return
        execution_refs: tuple[str, ...] = ()
        if isinstance(result, StandardTaskGetResponse):
            if (
                result.task is not None
                and result.task.lifecycle_state is TaskLifecycleState.TERMINAL
            ):
                execution_refs = (result.execution_ref,)
        elif isinstance(result, StandardTaskListResponse):
            execution_refs = tuple(
                item.execution_ref
                for item in result.tasks
                if item.lifecycle_state is TaskLifecycleState.TERMINAL
            )
        elif isinstance(result, StandardTaskCancelResponse):
            if result.lifecycle_state is TaskLifecycleState.TERMINAL:
                execution_refs = (result.execution_ref,)
        elif isinstance(result, StandardTaskTerminalReportPullResponse):
            execution_refs = tuple(item.execution_ref for item in result.reports)
        elif isinstance(result, (StandardControlTaskCancelResponse, StandardControlTaskFuseResponse)):
            if result.lifecycle_state is TaskLifecycleState.TERMINAL:
                execution_refs = (result.execution_ref,)
        for execution_ref in execution_refs:
            try:
                transport.release_public_execution(execution_ref)
            except GenericPackageHostError:
                # A terminal business response must remain readable. The mapping
                # stays live so a later terminal read can retry host cleanup.
                continue

    def _handle_ocr(
        self,
        request: SidecarRequest,
        responder: _ManagementDiagnosticResponder,
    ) -> None:
        invalid_request_code = (
            "llm.workbench.ocr.request_invalid"
            if request.operation in {
                OCR_CATALOG_OPERATION, OCR_POLICY_UPDATE_OPERATION,
                OCR_SETTINGS_GET_OPERATION, OCR_SETTINGS_UPDATE_OPERATION,
            }
            else "llm.workbench.request_invalid"
        )
        def invoke() -> None:
            with self._lock:
                manager = self._ocr_tasks
            if manager is None:
                responder.fail("llm.workbench.runtime_not_started", retryable=True)
                return
            operations: dict[str, Callable[[dict[str, object]], dict[str, Any]]] = {
                OCR_CATALOG_OPERATION: manager.catalog,
                OCR_TASK_START_OPERATION: manager.start_task,
                OCR_TASK_STATUS_OPERATION: manager.status,
                OCR_TASK_LIST_OPERATION: manager.list_recent,
                OCR_TASK_CANCEL_OPERATION: manager.cancel,
                OCR_TASK_RESULT_OPERATION: manager.result,
                OCR_POLICY_UPDATE_OPERATION: manager.update_policy,
                OCR_SETTINGS_GET_OPERATION: lambda _payload: manager.settings_snapshot(),
                OCR_SETTINGS_UPDATE_OPERATION: manager.update_settings,
            }
            if request.operation == OCR_SETTINGS_GET_OPERATION and request.payload:
                responder.fail(invalid_request_code)
                return
            try:
                responder.complete(operations[request.operation](dict(request.payload)))
            except ValidationError as error:
                responder.fail(invalid_request_code, error=error)
            except KeyError as error:
                code = str(error.args[0]) if error.args else ""
                if _stable_code(code):
                    responder.fail(code, retryable=_ocr_error_retryable(code), error=error)
                else:
                    responder.fail("llm.workbench.ocr.task_not_found", error=error)
            except WorkbenchOcrError as error:
                responder.fail(error.code, retryable=_ocr_error_retryable(error.code), error=error)
            except (TypeError, ValueError) as error:
                responder.fail(invalid_request_code, error=error)
            except RuntimeError as error:
                code = str(error)
                if _stable_code(code):
                    responder.fail(code, retryable=_ocr_error_retryable(code), error=error)
                else:
                    responder.fail("llm.workbench.operation_failed", retryable=True, error=error)
            except Exception as error:
                responder.fail("llm.workbench.operation_failed", retryable=True, error=error)

        if request.operation == OCR_TASK_START_OPERATION:
            with self._task_admission_lock:
                invoke()
            return
        invoke()

    def _handle_health(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        if request.payload:
            responder.fail("llm.workbench.request_invalid")
            return
        with self._lock:
            if self._activation_failed:
                responder.complete({"protocol": SIDECAR_RUNTIME_PROTOCOL,
                    "status": "failed", "diagnostic_code": "llm.workbench.bootstrap_failed"})
                return
            host = self._host
            configuration_only = self._configuration_only
            running = bool(
                (configuration_only or (host is not None
                    and host.phase is ProductionHostPhase.RUNNING
                    and self._task_port is not None))
                and self._control_port is not None
                and self._observer_control_port is not None
                and self._ocr_tasks is not None
                and self._ocr_tasks.health().get("status") == "healthy"
            )
        if not running:
            responder.fail("llm.workbench.runtime_not_started", retryable=True)
            return
        responder.complete(
            {
                "protocol": SIDECAR_RUNTIME_PROTOCOL,
                "status": "ready",
                **({"chat": {"status": "unconfigured", "diagnostic_code": "llm.workbench.chat_unconfigured"}}
                    if configuration_only else {}),
                "standard_ports": {
                    "task": "llm.task.*",
                    "control": "llm.control.*",
                    "ocr": "llm.ocr.*",
                },
                "ocr": self._ocr_tasks.health() if self._ocr_tasks is not None else None,
            }
        )


def _provider_catalog_target_ref(mutation: ProviderCatalogMutation) -> str:
    channel = getattr(mutation, "channel", None)
    channel_id = (
        getattr(channel, "channel_id", None)
        if channel is not None
        else getattr(mutation, "channel_id", None)
    )
    if not isinstance(channel_id, str) or not channel_id:
        raise ValueError("provider mutation target is invalid")
    return channel_id


def _provider_management_apply_payload(
    result: ProviderCatalogApplyResult,
) -> dict[str, object]:
    response = ProviderCatalogApplyResponse(
        catalog=result,
        runtime=ProviderCatalogRuntimeProjection(
            catalog_revision=result.snapshot.catalog_revision,
            catalog_sha256=result.snapshot.catalog_sha256,
        ),
    )
    payload = response.model_dump(mode="json")
    if not isinstance(payload, dict):
        raise TypeError("provider management response is not a JSON object")
    return payload


def _provider_management_error_code(error: ProviderManagementError) -> str:
    if isinstance(error, ProviderCatalogPartialCommitError):
        return "llm.workbench.providers.partial_commit"
    if isinstance(error, ProviderCatalogUnavailable):
        return "llm.workbench.providers.unavailable"
    if isinstance(error, ProviderCatalogRevisionConflict):
        return "llm.workbench.providers.revision_conflict"
    if isinstance(error, ProviderCatalogCredentialConflict):
        return "llm.workbench.providers.credential_conflict"
    if isinstance(error, ProviderCatalogIdempotencyConflict):
        return "llm.workbench.providers.idempotency_conflict"
    if isinstance(error, ProviderCatalogSettingsConflict):
        return "llm.workbench.providers.settings_conflict"
    if isinstance(error, ProviderCatalogUnsupportedChannel):
        return "llm.workbench.providers.nonchat_unsupported"
    for error_type, reason in (
        (ProviderCatalogAuthKindImmutable, "auth_kind_immutable"),
        (ProviderCatalogSystemManaged, "system_managed"),
        (ProviderCatalogChannelNotFound, "channel_not_found"),
        (ProviderCatalogReceiptCapacityExhausted, "receipt_capacity_exhausted"),
        (ProviderCatalogCredentialNotSupported, "credential_not_supported"),
        (ProviderCatalogCredentialInvalid, "credential_invalid"),
        (ProviderCatalogCredentialRequired, "credential_required"),
        (ProviderCatalogModelsRequired, "models_required"),
    ):
        if isinstance(error, error_type):
            return "llm.workbench.providers." + reason
    return "llm.workbench.providers.unavailable"


def _provider_management_error_retryable(error: ProviderManagementError) -> bool:
    return isinstance(
        error,
        (ProviderCatalogPartialCommitError, ProviderCatalogUnavailable),
    )


def _normalize_sidecar_request_operation(request: SidecarRequest) -> SidecarRequest:
    operation = _SIDECAR_OPERATION_ALIASES.get(request.operation)
    if operation is None:
        return request
    return replace(request, operation=operation)


def _stable_code(value: str) -> bool:
    return (
        1 <= len(value) <= 128
        and value.count(".") >= 1
        and all(
            part
            and all(character.isalnum() or character == "_" for character in part)
            for part in value.split(".")
        )
    )


def _ocr_error_retryable(code: str) -> bool:
    return code not in {
        "llm.workbench.v2.vision_model_unavailable",
        "llm.workbench.ocr.cancelled",
        "llm.workbench.ocr.interrupted_by_restart",
        "llm.workbench.ocr.model_unknown",
        "llm.workbench.ocr.source_changed",
        "llm.workbench.ocr.task_conflict",
        "llm.workbench.ocr.task_not_found",
        "llm.workbench.ocr.task_revision_conflict",
    }


__all__ = [
    "SIDECAR_BEICHEN_TASK_PORT_NAME",
    "SIDECAR_BEICHEN_TASK_PORT_REF",
    "SIDECAR_COMPONENT_TASK_PORT_NAME",
    "SIDECAR_COMPONENT_TASK_PORT_REF",
    "SIDECAR_CONTROL_PORT_NAME",
    "SIDECAR_OBSERVATION_CONTROL_PORT_NAME",
    "SIDECAR_RUNTIME_PROTOCOL",
    "SIDECAR_TASK_PORT_NAME",
    "SIDECAR_TASK_PORT_REF",
    "WorkbenchV2SidecarRuntime",
]
