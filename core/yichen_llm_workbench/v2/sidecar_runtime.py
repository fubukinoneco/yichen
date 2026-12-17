from __future__ import annotations

import hashlib
import json
import logging
import secrets
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field, replace
from typing import Any

from pydantic import ValidationError

from core.llm_core.channel_registry import CHANNEL_OPERATIONS

from ..contracts import Operation
from .agent_runtime.contracts import (
    ConversationRequest, INTERACTIVE_RECEIPT_OPERATIONS, InteractiveError, MODEL_OPTIONS, READ_EVENTS,
    ReadEventsRequest, TURN_OPERATIONS, TurnRequest,
)
from .config import ConfigError, validate_json_value
from .interactive_voice import (
    ConversationVoiceService, VOICE_DISCARD, VOICE_OPERATIONS, VOICE_REQUESTS, VOICE_STAGE_CHUNK, VOICE_STATUS, VoiceEffectError,
)
from .interactive_voice_settings import (
    GET_VOICE_SETTINGS, VOICE_ROLES, VOICE_SETTINGS_OPERATIONS, GetVoiceSettings, SetVoiceSettings,
    SharedVoiceDefaults, VoiceSettingsAuthority, VoiceSettingsError,
)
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
from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError, SidecarRequest, SidecarResponder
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
    DesktopWebManagementSnapshotRequest,
)
from .child_model_notes import (
    CHILD_MODEL_NOTE_OPERATIONS,
    GET_CHILD_MODEL_NOTES,
    ChildModelNotesAuthority,
    ChildModelNotesConflict,
    ChildModelNotesInvalid,
    ChildModelNotesUnavailable,
    GetChildModelNotes,
    SetChildModelNotes,
)
from .provider_management import (
    ProviderCatalogSnapshotRequest,
    ProviderManagementError,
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
    is_native_database_ocr_scope,
)
from .task_runtime_attachments import TrustedTaskToolAttachment
from .request_failure_diagnostics import (
    REQUEST_FAILURES_OPERATION,
    REQUEST_FAILURES_RESULT_OPERATION,
    RecentRequestFailureDiagnostics,
)
from .web_management import WebManagementError
from .shared_channel_catalog import SharedWorkbenchChannelCache
from .shared_channel_state import CHANNEL_CACHE_REFRESH, CHANNEL_CACHE_STATUS, SharedChannelStateError


SIDECAR_RUNTIME_PROTOCOL = "yichen.llm-workbench-sidecar.v2"
_SHARED_SEARCH_OPERATIONS = frozenset({"beichen.search.channels.snapshot", "beichen.search.channels.apply"})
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

_DESKTOP_OCR_DEFAULT_OPERATION = "desktop.llm_workbench.ocr_default"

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
        _DESKTOP_OCR_DEFAULT_OPERATION,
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
        interactive_framework_factory: Callable[..., object] | None = None,
        interactive_tool_filter: Callable[[str], bool] | None = None,
        enable_plugin_mcp: bool = True,
        _host_factory: Callable[..., WorkbenchV2ProductionHost] = (
            prepare_workbench_v2_production_host
        ),
        _ocr_task_manager_factory: Callable[..., WorkbenchOcrTaskManager] = (
            WorkbenchOcrTaskManager
        ),
        _isolated_test_provider: bool = False,
    ) -> None:
        if type(roots) is not WorkbenchRoots:
            raise TypeError("sidecar Workbench roots are invalid")
        if (roots.channel_config_root is None or roots.search_channel_config is None
                or roots.channel_permit_root is None):
            raise ValueError("llm.workbench.channels.shared_authority_required")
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
        self._voice: ConversationVoiceService | None = None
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
        if type(enable_plugin_mcp) is not bool:
            raise ValueError("invalid trusted plugin MCP capability")
        self._enable_plugin_mcp = enable_plugin_mcp
        self._interactive_framework_factory = interactive_framework_factory
        if interactive_tool_filter is not None and not callable(interactive_tool_filter):
            raise TypeError("interactive tool filter must be a trusted predicate")
        self._interactive_tool_filter = interactive_tool_filter
        self._interactive_framework = None
        self._interactive_event_wait = threading.BoundedSemaphore(1)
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
        self._channel_refresh_lock = threading.Lock()
        self._channel_refresh_running = False
        self._pending_channel_refresh_revision: int | None = None
        self._channel_admission_closed = False
        self._shared_provider_identity = None
        from .furnace_client import FurnaceTransport
        # Local fixture harnesses explicitly exercise the isolated runtime.
        # The executable entry never sets this and never infers it on failure.
        self._furnace = None if _isolated_test_provider else FurnaceTransport(host_gateway)
        self._channel_cache = SharedWorkbenchChannelCache(
            roots.channel_config_root, roots.search_channel_config, channel_permit_root=roots.channel_permit_root,
            furnace=self._furnace,
        )
        self._roots = replace(roots, _channel_cache=self._channel_cache)
        self._provider_catalog_authority = self._channel_cache.providers
        self._web_management_authority = self._channel_cache.web
        self._child_model_notes = ChildModelNotesAuthority(self._roots.data_root)
        self._voice_settings = VoiceSettingsAuthority(self._roots.data_root)
        self._managed_catalog_projection: dict[str, Any] | None = None
        self._request_failure_diagnostics = RecentRequestFailureDiagnostics()
        self._lock = threading.RLock()
        # Channel projection publication and durable Task admission are mutually exclusive.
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
                if self._channel_cache.fence.current().status == "ready":
                    self._channel_cache.publish(self._channel_cache.capture())
                self._configuration_state = prepare_workbench_v2_configuration(roots=self._roots)
                if self._interactive_framework_factory is not None:
                    self._interactive_framework = self._interactive_framework_factory(
                        roots=self._roots, model_options=self._interactive_model_refs,
                        tool_options=self._interactive_tool_refs,
                    )
                else:
                    from core.conversation_framework.native_host import NativeConversationHost
                    self._interactive_framework = NativeConversationHost(
                        roots=self._roots, model_options=self._interactive_model_refs,
                        tool_options=self._interactive_tool_refs, gateway=self._host_gateway,
                        approval_model_ref=self._approval_model_ref, review_observed_action=self._review_action,
                        permission_model_options=self._permission_model_options,
                        plugin_tool_descriptors=self._interactive_tool_descriptors,
                        enable_plugin_mcp=self._enable_plugin_mcp,
                    )
                self._voice = ConversationVoiceService(self._roots.data_root)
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

    def _refresh_configuration_control(self, snapshot=None) -> None:
        snapshot = self._provider_catalog_authority.snapshot() if snapshot is None else snapshot
        self._publish_configuration_control(self._prepare_configuration_control(snapshot), snapshot)

    def _prepare_configuration_control(self, snapshot):
        state = self._configuration_state
        if state is None:
            raise RuntimeError("sidecar configuration authority is unavailable")
        state = replace(state, model_options=_configuration_model_options(snapshot))
        settings = ControlSettingsService(state.settings_store, state.model_options, state.name_catalog)
        service = _CurrentSettingsPort(settings, lambda: time.time_ns() // 1_000_000)
        return (state, _ConfigurationControlPort(service, self._control_grant),
                _ConfigurationControlPort(service, self._observer_control_grant))

    def _publish_configuration_control(self, prepared, snapshot):
        self._configuration_state, self._control_port, self._observer_control_port = prepared
        self._shared_provider_identity = (snapshot.catalog_revision, snapshot.catalog_sha256)

    def publish_host_channel_state(self, payload) -> dict:
        cache = self._channel_cache
        if cache is None:
            raise SharedChannelStateError("state_unavailable")
        with self._channel_refresh_lock:
            if self._channel_admission_closed:
                raise SharedChannelStateError("unavailable")
            state = cache.fence.publish(payload)
            self._pending_channel_refresh_revision = (
                state.state_revision if state.status == "ready" and self._channel_cache_needs_refresh() else None
            )
            if self._pending_channel_refresh_revision is not None and not self._channel_refresh_running:
                self._channel_refresh_running = True
                try:
                    threading.Thread(target=self._capture_pending_channel_cache, name="llm-workbench-channel-cache",
                                     daemon=True).start()
                except Exception:
                    self._channel_refresh_running = False
                    raise
        return {"state_revision": state.state_revision}

    def _channel_cache_needs_refresh(self) -> bool:
        status = self._channel_cache.status()
        return status["status"] == "ready" and (
            status["refreshed_at_unix_ms"] is None or self._furnace is not None and status["stale"]
        )

    def check_furnace_effect(self, payload) -> dict:
        return {"allowed": False} if self._furnace is None else self._furnace.checkpoint(payload)

    def close_channel_admission(self) -> None:
        if self._channel_cache is not None:
            with self._channel_refresh_lock:
                self._channel_admission_closed = True
                self._pending_channel_refresh_revision = None
                self._channel_cache.fence.stop()

    def _capture_pending_channel_cache(self) -> None:
        try:
            while True:
                with self._channel_refresh_lock:
                    if self._pending_channel_refresh_revision is None:
                        self._channel_refresh_running = False
                        return
                with self._task_admission_lock:
                    with self._channel_refresh_lock:
                        revision = self._pending_channel_refresh_revision
                        self._pending_channel_refresh_revision = None
                    cache = self._channel_cache
                    if (revision is None or self._root_authority is None
                            or cache.fence.current().state_revision != revision or not self._channel_cache_needs_refresh()):
                        continue
                    try:
                        self._publish_channel_cache(cache.capture(timeout_seconds=0.0))
                    except (ProviderManagementError, SharedChannelStateError, WebManagementError, ProductionHostError):
                        # Only another Ready publication can schedule a new automatic attempt.
                        pass
        except BaseException:
            with self._channel_refresh_lock:
                self._channel_refresh_running = False
            raise

    def _publish_channel_cache(self, candidate) -> None:
        cache = self._channel_cache
        authority, models, _search = candidate
        snapshot = models.snapshot
        identity = (snapshot.catalog_revision, snapshot.catalog_sha256)
        worker_changed = (models.furnace_generation is not None and cache.providers.furnace_catalog_revision()
                          != (snapshot.catalog_revision, models.furnace_generation))
        host = self._host
        if (host is not None and host.phase is ProductionHostPhase.RUNNING
                and (worker_changed or host.runtime_provider_catalog_identity() != identity)):
            host.publish_provider_catalog(
                snapshot, shared_candidate=cache.providers.candidate_view(models),
                publication_guard=lambda: cache.fence.adopt_ready(authority),
                commit_cache=lambda: cache.publish(candidate),
            )
        elif self._configuration_only:
            prepared = (self._prepare_configuration_control(snapshot)
                        if self._shared_provider_identity != identity else None)
            with self._lock, cache.fence.adopt_ready(authority):
                state = self._configuration_state if prepared is None else prepared[0]
                if state is not None and models.furnace_generation is not None:
                    try:
                        state.settings_store._finish_bundled_approval_bootstrap(state.model_options)
                    except ConfigError:
                        logging.getLogger(__name__).warning("llm.workbench.settings.reviewer_bootstrap_unavailable")
                cache.publish(candidate)
                if prepared is not None:
                    self._publish_configuration_control(prepared, snapshot)
            # A saved default can become selectable only after the first catalogue arrives.
            # Release the publication guard before starting the host under admission.
            self._activate_configured_chat()
        else:
            cache.publish(candidate)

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
        self._configuration_only = True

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
                interactive_scope=getattr(self._interactive_framework, "native_browser_scope", None),
                sequence_required=True,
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
            managed_tools = materialized.bundle
            create_sibling = getattr(self._interactive_framework, "create_sibling", None)
            execute_agent_effect = getattr(self._interactive_framework, "execute_agent_effect", None)
            read_plugin_skill = (None if getattr(self._interactive_framework, "_plugins", None) is None else
                                 getattr(self._interactive_framework, "execute_plugin_skill", None))
            if callable(create_sibling) or callable(execute_agent_effect) or callable(read_plugin_skill):
                from core.conversation_framework.tools import (
                    create_agent_tool_bundle, create_plugin_skill_tool_bundle, create_sibling_tool_bundle,
                )
                from .production_config import _merge_managed_non_web_tool_bundles

                checked_at = time.time_ns() // 1_000_000
                if callable(create_sibling):
                    managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, create_sibling_tool_bundle(
                        checked_at_unix_ms=checked_at, create_sibling=create_sibling))
                if callable(execute_agent_effect):
                    managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, create_agent_tool_bundle(
                        checked_at_unix_ms=checked_at, execute_effect=execute_agent_effect))
                if callable(read_plugin_skill):
                    managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, create_plugin_skill_tool_bundle(
                        checked_at_unix_ms=checked_at, read_skill=read_plugin_skill))
            engineering_bundle = getattr(self._interactive_framework, "engineering_tool_bundle", None)
            if callable(engineering_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles
                managed_tools = _merge_managed_non_web_tool_bundles(
                    managed_tools, engineering_bundle(checked_at_unix_ms=time.time_ns() // 1_000_000),
                )
            local_history_bundle = getattr(self._interactive_framework, "local_history_tool_bundle", None)
            if callable(local_history_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, local_history_bundle())
            window_note_bundle = getattr(self._interactive_framework, "window_note_bundle", None)
            if callable(window_note_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, window_note_bundle())
            design_bundle = getattr(self._interactive_framework, "design_tool_bundle", None)
            if callable(design_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, design_bundle())
            public_media_bundle = getattr(self._interactive_framework, "public_media_tool_bundle", None)
            if callable(public_media_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, public_media_bundle())
            document_scope = getattr(self._interactive_framework, "native_document_scope", None)
            if callable(document_scope):
                from .local_document_transport import LocalDocumentTransport, create_local_document_tool_bundle
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools,
                    create_local_document_tool_bundle(LocalDocumentTransport(self._host_gateway, scope=document_scope)))
            desktop_capture_scope = getattr(self._interactive_framework, "native_desktop_capture_scope", None)
            if callable(desktop_capture_scope):
                from .conversation_computer_use import DesktopCaptureTransport, create_desktop_capture_bundle
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools,
                    create_desktop_capture_bundle(DesktopCaptureTransport(self._host_gateway, scope=desktop_capture_scope)))
            image_scope = getattr(self._interactive_framework, "native_gpt_image_scope", None)
            image_publish = getattr(self._interactive_framework, "publish_gpt_image_artifact", None)
            if self._furnace is not None and callable(image_scope) and callable(image_publish):
                from .conversation_gpt_image import GptImageTransport, create_gpt_image_bundle
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools,
                    create_gpt_image_bundle(GptImageTransport(self._furnace, scope=image_scope, publish=image_publish)))
            sequence_transport = None
            skill_bundle = getattr(self._interactive_framework, "shared_sequence_skill_bundle", None)
            if callable(skill_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, skill_bundle())
            edit_bundle = getattr(self._interactive_framework, "sequence_edit_bundle", None)
            if callable(edit_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, edit_bundle())
            control_bundle = getattr(self._interactive_framework, "workbench_control_bundle", None)
            if callable(control_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, control_bundle())
            shared_mcp_bundle = getattr(self._interactive_framework, "shared_sequence_mcp_bundle", None)
            if callable(shared_mcp_bundle):
                from .production_config import _merge_managed_non_web_tool_bundles

                managed_tools = _merge_managed_non_web_tool_bundles(managed_tools, shared_mcp_bundle())
            sequence_scope = getattr(self._interactive_framework, "native_sequence_scope", None)
            sequence_preference = getattr(self._interactive_framework, "sequence_preference", None)
            sequence_publish = getattr(self._interactive_framework, "publish_sequence_artifact", None)
            if all(callable(item) for item in (sequence_scope, sequence_preference, sequence_publish)):
                from .production_config import _merge_managed_non_web_tool_bundles
                from .sequence_external_transport import ExternalSequenceTransport, sequence_tool_bundle

                sequence_transport = ExternalSequenceTransport(
                    self._host_gateway, scope=sequence_scope, preference=sequence_preference,
                    publish=sequence_publish,
                )
                sequence_transport.shared_mcp_discovery = getattr(
                    self._interactive_framework, "discover_shared_sequence_mcp", None,
                )
                sequence_transport.workbench_control_access = getattr(self._interactive_framework, "workbench_control_access", None)
                sequence_transport.local_expression_enabled = getattr(self._interactive_framework, "local_expression_enabled", None)
                sequence_transport.shared_mcp_disclosure_current = getattr(
                    self._interactive_framework, "shared_sequence_mcp_disclosure_current", None,
                )
                managed_tools = _merge_managed_non_web_tool_bundles(
                    managed_tools, sequence_tool_bundle(sequence_transport),
                )
            host = self._host_factory(
                roots=self._roots,
                _root_authority=self._root_authority,
                _native_module_task_port_ref=SIDECAR_MODULE_TASK_PORT_REF,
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
                managed_non_web_tools=managed_tools,
                task_port_non_web_tool_refs={
                    SIDECAR_TASK_PORT_REF: browser_descriptor_refs,
                    SIDECAR_COMPONENT_TASK_PORT_REF: (),
                    REMOTE_COMPONENT_TASK_PORT_REF: (),
                    SIDECAR_BEICHEN_TASK_PORT_REF: tuple(
                        sorted({*browser_descriptor_refs, *beichen_target_descriptor_refs})
                    ),
                    SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF: (
                        resource_structure_descriptor_refs
                    ),
                },
                task_port_web_enabled={
                    SIDECAR_MODULE_TASK_PORT_REF: True,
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
                if self._interactive_framework is not None:
                    sequence_options = {} if sequence_transport is None else {"sequence_transport": sequence_transport}
                    host.install_interactive_authority(self._interactive_framework.validate_binding,
                        browser_transport=browser_transport, **sequence_options)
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

    def stop(self) -> None:
        self.close_channel_admission()
        if self._voice is not None:
            self._voice.close()
            self._voice = None
        with self._lock:
            host = self._host
            self._task_port = None
            self._control_port = None
            self._observer_control_port = None
            self._managed_catalog_projection = None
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
                if self._interactive_framework is not None:
                    self._interactive_framework.close()
                    self._interactive_framework = None
                authority = self._root_authority
                if authority is not None:
                    authority.close()
                    self._root_authority = None
                self._configuration_only = False
                self._configuration_state = None
                if self._furnace is not None:
                    self._furnace.close_delivery()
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
        if request.operation == "host.conversation.invoke":
            self._handle_native_conversation(request, responder, cancelled)
            return
        from core.shared.workbench_control_wire import BEICHEN_CONTROL_INVOKE

        if request.operation == BEICHEN_CONTROL_INVOKE:
            from core.conversation_framework.native_host import NativeConversationHost

            framework = self._interactive_framework
            if type(framework) is not NativeConversationHost or not request.request_id.startswith("beichen-control-"):
                responder.fail("conversation.framework.beichen_control_denied")
            else:
                responder.complete(framework.beichen_control.dispatch(request.payload, request_id=request.request_id,
                    cancelled=getattr(cancelled, "is_set", lambda: False), select_runtime=self._interactive_chat_host))
            return
        if request.operation in VOICE_OPERATIONS or request.operation in VOICE_SETTINGS_OPERATIONS:
            responder.fail("sidecar.operation_unsupported")
            return
        if request.operation in CHANNEL_OPERATIONS or request.operation in _SHARED_SEARCH_OPERATIONS:
            responder.fail("beichen.channels.management_unavailable")
            return
        if request.operation in {CHANNEL_CACHE_STATUS, CHANNEL_CACHE_REFRESH}:
            self._handle_channel_cache(request, responder, cancelled)
            return
        if (request.operation in TURN_OPERATIONS or request.operation in {MODEL_OPTIONS, READ_EVENTS}
                or request.operation.startswith("conversation.framework.")):
            self._handle_interactive(request, responder, cancelled)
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
        if request.operation in CHILD_MODEL_NOTE_OPERATIONS:
            self._handle_child_model_notes(request, responder, cancelled)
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
        if request.operation == "beichen.llm_workbench.private_tools.prepare":
            self._handle_beichen_task_draft_prepare(request, responder)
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

    def _handle_channel_cache(self, request, responder, cancelled) -> None:
        cache = self._channel_cache
        if cache is None:
            responder.fail("llm.workbench.channels.unavailable")
            return
        if request.payload != {"schema_version": "2.0", "operation": request.operation}:
            responder.fail("llm.workbench.channels.request_invalid")
            return
        if request.operation == CHANNEL_CACHE_REFRESH:
            try:
                candidate = cache.capture(cancelled=cancelled)
                with self._task_admission_lock:
                    if cancelled is not None and cancelled.is_set():
                        raise SharedChannelStateError("cancelled")
                    self._publish_channel_cache(candidate)
            except SharedChannelStateError as error:
                responder.fail(error.code, retryable=not error.code.endswith(".cancelled"))
                return
            except (ProviderManagementError, WebManagementError, ProductionHostError, RuntimeError):
                responder.fail("llm.workbench.channels.unavailable", retryable=True)
                return
        responder.complete(cache.status())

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
        if request.operation != "llm.management.providers.snapshot":
            responder.fail("llm.workbench.providers.beichen_managed")
            return
        try:
            validate_json_value(ProviderCatalogSnapshotRequest, request.payload)
        except (ConfigError, ValidationError) as error:
            responder.fail(provider_request_error_code(error), error=error)
            return
        try:
            snapshot = self._provider_catalog_authority.snapshot()
        except ProviderManagementError as error:
            responder.fail("llm.workbench.providers.unavailable", retryable=True, error=error)
            return
        responder.complete(snapshot.model_dump(mode="json"))

    def _permission_model_options(self) -> list[dict]:
        host = self._host
        return [] if host is None else host.interactive_permission_model_options()

    def _interactive_model_refs(self) -> tuple[str, ...]:
        host = self._host
        return () if host is None else host.interactive_model_refs()

    def _interactive_tool_refs(self) -> tuple[str, ...]:
        host = self._host
        if host is None:
            return ()
        refs = host.interactive_tool_refs()
        filter_ref = self._interactive_tool_filter
        if filter_ref is not None:
            refs = tuple(ref for ref in refs if filter_ref(ref) is True)
        document_available = getattr(self._interactive_framework, "local_document_tools_available", None)
        if not callable(document_available) or not document_available():
            from core.conversation_framework.engineering_tools import PRESENT_HTML_REF
            from .local_document_transport import local_document_operation

            refs = tuple(ref for ref in refs if ref != PRESENT_HTML_REF and local_document_operation(ref) is None)
        desktop_capture_available = getattr(self._interactive_framework, "desktop_capture_available", None)
        if not callable(desktop_capture_available) or not desktop_capture_available():
            from .conversation_computer_use import desktop_capture_ref

            refs = tuple(ref for ref in refs if not desktop_capture_ref(ref))
        if callable(getattr(self._interactive_framework, "native_browser_scope", None)):
            return refs
        from .browser_service_transport import is_conversation_browser_ref
        return tuple(ref for ref in refs if not is_conversation_browser_ref(ref))

    def _interactive_tool_descriptors(self):
        host = self._host
        if host is None:
            return ()
        read = getattr(host, 'interactive_tool_descriptors', None)
        if not callable(read):
            return ()
        allowed = frozenset(self._interactive_tool_refs())
        return tuple(item for item in read() if item.descriptor_ref in allowed) if host is self._host else ()

    def _approval_model_ref(self, _actor, _scope) -> str | None:
        host = self._host
        return None if host is None else host.interactive_approval_model_ref()

    def _review_action(self, model_ref, review, record, *, deadline):
        from .approval_review import ApprovalReviewUnavailable

        host, framework = self._host, self._interactive_framework
        validator = getattr(framework, "validate_pending_model_review", None)
        if host is None or not callable(validator):
            raise ApprovalReviewUnavailable()
        return host.review_interactive_action(model_ref=model_ref, review=review, is_current=lambda: (
            host is self._host and framework is self._interactive_framework and validator(model_ref, review) is True
        ), record=record, deadline=deadline)

    @staticmethod
    def _shared_voice_defaults(framework):
        try:
            value = framework._native_request("voice.shared-defaults.read", {}, timeout=2.0)
            return validate_json_value(SharedVoiceDefaults, value)
        except (ConfigError, SidecarHostGatewayError):
            return SharedVoiceDefaults()

    def _handle_conversation_voice_settings(self, framework, operation, payload, cancelled):
        from core.conversation_framework.native_host import NativeConversationHost

        if type(framework) is not NativeConversationHost or not framework._actor().core_admin:
            raise VoiceSettingsError("unavailable")
        update = None
        try:
            if operation == GET_VOICE_SETTINGS:
                GetVoiceSettings.model_validate(payload)
            else:
                update = SetVoiceSettings.model_validate(payload)
        except ValidationError as error:
            raise VoiceSettingsError("request_invalid") from error
        with self._task_admission_lock:
            if cancelled is not None and cancelled.is_set():
                raise VoiceSettingsError("cancelled")
            if self._root_authority is None or framework is not self._interactive_framework:
                raise VoiceSettingsError("unavailable")
            host, configuration = self._host, self._configuration_state
            catalog = (host.interactive_voice_model_catalog() if host is not None
                       else None if configuration is None else configuration.model_options)
            settings = (self._voice_settings.snapshot() if update is None
                        else self._voice_settings.replace(update, catalog))
        shared = self._shared_voice_defaults(framework)
        return settings.reply({role: shared.model_ref(role, catalog) for role in VOICE_ROLES})

    def _handle_conversation_voice(self, framework, operation, payload):
        from core.conversation_framework.native_host import NativeConversationHost

        service, host = self._voice, self._host
        if type(framework) is not NativeConversationHost or service is None:
            raise VoiceEffectError("authority_unavailable")
        values = VOICE_REQUESTS[operation].model_validate(payload)
        binding = framework.issue_binding(values.project_id, values.conversation_id)

        def current():
            try:
                return (framework is self._interactive_framework and service is self._voice and host is self._host
                        and framework.validate_binding(binding) is True
                        and (operation in {VOICE_STATUS, VOICE_DISCARD}
                             or binding.authorize("start", None, None) is True))
            except InteractiveError:
                return False

        if not current():
            raise VoiceEffectError("authority_changed")
        settings = None
        if operation == VOICE_STATUS:
            try:
                settings = self._voice_settings.snapshot()
            except VoiceSettingsError:
                if values.request_id is None:
                    raise

        def model_allowed(ref):
            try:
                return framework.voice_model_allowed(binding, ref) is True
            except InteractiveError:
                return False

        shared = None

        def shared_ref(role, catalog):
            nonlocal shared
            if shared is None:
                shared = self._shared_voice_defaults(framework)
            return shared.model_ref(role, catalog)

        def require_enabled(purpose):
            selected_settings = self._voice_settings.snapshot()
            if not selected_settings.enabled_for(purpose.value):
                reason = "stt_disabled" if purpose is Operation.SPEECH_TO_TEXT else "tts_disabled"
                raise VoiceEffectError(reason)
            return selected_settings

        def model_ref_for(purpose, selected_settings=settings):
            if host is None or selected_settings is None or not selected_settings.enabled_for(purpose.value):
                return None
            try:
                ref = host.interactive_voice_model_ref(purpose, select_model_ref=lambda role, legacy, catalog:
                    selected_settings.model_ref(role, legacy, lambda: shared_ref(role, catalog)))
                return ref if ref is not None and model_allowed(ref) else None
            except ConfigError:
                return None

        def admit(*, operation, **kwargs):
            accepted_settings = require_enabled(operation)
            ref = model_ref_for(operation, accepted_settings)
            require_enabled(operation)
            if host is None or ref is None:
                raise VoiceEffectError("model_unavailable")
            return host._admit_interactive_voice(operation=operation, model_option_ref=ref, binding=binding,
                is_current=lambda: current() and self._voice_settings.enabled(operation.value),
                model_allowed=model_allowed, **kwargs)

        def run(**kwargs):
            return host.execute_interactive_voice(**kwargs)

        if operation == VOICE_STAGE_CHUNK:
            require_enabled(Operation.SPEECH_TO_TEXT)
        result = service.dispatch(operation, values, binding=binding, is_current=current, admit_effect=admit, run_effect=run,
            model_ref_for=model_ref_for)
        if operation == VOICE_STATUS:
            result.update(stt_enabled=settings is not None and settings.enabled.speech_to_text,
                          tts_enabled=settings is not None and settings.enabled.text_to_speech)
        return result

    def _handle_native_conversation(self, request, responder, cancelled) -> None:
        from core.conversation_framework.native_host import NativeConversationHost
        from core.conversation_framework.schedule_dispatch import SCHEDULE_POLL
        from core.conversation_framework.session_history import READ_SESSION_HISTORY, SessionHistoryRequest
        from .plugins.mcp_registry import MCP_OPERATIONS
        framework = self._interactive_framework
        if type(framework) is not NativeConversationHost:
            responder.fail("conversation.framework.native_authority_unavailable")
            return
        scheduled = type(request.payload) is dict and request.payload.get("operation") == SCHEDULE_POLL
        try:
            stopped = getattr(cancelled, "is_set", lambda: False)

            def fresh():
                return framework._schedule_poll_current(request.request_id, stopped)

            with framework.invocation(request.payload, _schedule_current=fresh) as invocation:
                if invocation.operation == SCHEDULE_POLL:
                    result = framework._poll_schedules(
                        fresh=fresh, cancelled=stopped, select_host=self._interactive_chat_host,
                        runtime_current=lambda host: (
                            framework is self._interactive_framework and host is self._host
                            and bool(host.interactive_model_refs())
                        ),
                    )
                    responder.complete(result)
                elif invocation.operation in MCP_OPERATIONS:
                    responder.complete(framework.dispatch_plugin_mcp(invocation.operation, invocation.payload, cancelled=cancelled))
                elif invocation.operation == READ_SESSION_HISTORY:
                    values = SessionHistoryRequest.model_validate(invocation.payload)
                    wait_slot = values.wait_ms > 0 and self._interactive_event_wait.acquire(blocking=False)
                    try:
                        if values.wait_ms and not wait_slot:
                            result = framework._session_history.read(values.model_copy(update={"wait_ms": 0}), cancelled=cancelled)
                            result["retry_after_ms"] = 250
                        else:
                            result = framework._session_history.read(values, cancelled=cancelled)
                        if stopped():
                            responder.fail("sidecar.request_cancelled")
                        else:
                            responder.complete(result)
                    finally:
                        if wait_slot:
                            self._interactive_event_wait.release()
                else:
                    self._handle_interactive(replace(request, operation=invocation.operation,
                                                     payload=invocation.payload), responder, cancelled)
        except ValidationError:
            responder.fail("conversation.framework.native_request_invalid")
        except InteractiveError as error:
            if scheduled:
                framework._schedule_dispatch.discontinue()
            responder.fail(error.code)

    def _interactive_chat_host(self, *, activate=True):
        with self._task_admission_lock:
            host = self._host
            if (activate and host is None and self._configuration_only
                    and self._configuration_state is not None and self._configuration_state.chat_configured
                    and self._activate_configured_chat()):
                host = self._host
            return host

    def _interactive_draft_cli_options(self, framework):
        from core.conversation_framework.native_host import NativeConversationHost
        from core.shared.official_cli_wire import private_cli_option
        from .furnace_client import FurnaceTransportError

        actor = framework._request_actor() if type(framework) is NativeConversationHost else None
        if actor is None or not actor.core_admin or self._root_authority is None:
            raise InteractiveError("llm.interactive.scope_denied")
        # A draft has no conversation authorization yet. Show a preview only;
        # the first send resolves the created session's current private catalog.
        options, generation = {}, 0
        if self._furnace is not None and self._interactive_chat_host() is not None:
            try:
                options, generation = self._furnace.cli_options()
            except FurnaceTransportError:
                pass
        return {"options": [private_cli_option(cli_id, label) for cli_id, label in options.items()],
                "default_model_option_ref": None, "settings_revision": 0, "catalog_revision": generation}

    def _handle_interactive(self, request, responder, cancelled) -> None:
        framework = self._interactive_framework
        if framework is None:
            responder.fail("llm.interactive.authority_unavailable")
            return
        operation = request.operation
        try:
            if operation in VOICE_SETTINGS_OPERATIONS:
                result = self._handle_conversation_voice_settings(framework, operation, request.payload, cancelled)
            elif operation in VOICE_OPERATIONS:
                result = self._handle_conversation_voice(framework, operation, request.payload)
            elif operation.startswith("conversation.framework."):
                from core.conversation_framework import FRAMEWORK_OPERATIONS
                from core.conversation_framework.native_host import NativeConversationHost, NATIVE_OPERATIONS
                if operation not in FRAMEWORK_OPERATIONS and not (
                    type(framework) is NativeConversationHost and operation in NATIVE_OPERATIONS
                ):
                    responder.fail("sidecar.operation_unsupported")
                    return
                result = framework.dispatch(operation, request.payload)
            elif operation == READ_EVENTS:
                values = ReadEventsRequest.model_validate(request.payload)
                from core.conversation_framework.native_host import NativeConversationHost

                if type(framework) is NativeConversationHost and not (cancelled is not None and cancelled.is_set()):
                    framework._recover_sequence_session(values.project_id, values.conversation_id)
                kwargs = {"after_sequence": values.after_sequence, "limit": values.limit}
                if values.after_live_revision is not None:
                    kwargs["after_live_revision"] = values.after_live_revision
                if values.wait_ms:
                    if not self._interactive_event_wait.acquire(blocking=False):
                        result = {**framework.read_events(values.project_id, values.conversation_id, **kwargs),
                                  "retry_after_ms": 250}
                    else:
                        try:
                            result = framework.read_events(values.project_id, values.conversation_id, **kwargs,
                                                           wait_ms=values.wait_ms, cancelled=cancelled)
                        finally:
                            self._interactive_event_wait.release()
                    if cancelled is not None and cancelled.is_set():
                        responder.fail("sidecar.request_cancelled")
                        return
                else:
                    result = framework.read_events(values.project_id, values.conversation_id, **kwargs)
            elif operation in INTERACTIVE_RECEIPT_OPERATIONS:
                values = TurnRequest.model_validate(request.payload)
                result = {"receipt": framework.read_operation_receipt(operation, values)}
                if cancelled is not None and cancelled.is_set():
                    responder.fail("sidecar.request_cancelled")
                    return
            elif operation == MODEL_OPTIONS and request.payload == {"draft": True} and request.payload["draft"] is True:
                result = self._interactive_draft_cli_options(framework)
            else:
                model = ConversationRequest if operation == MODEL_OPTIONS else TURN_OPERATIONS[operation]
                values = model.model_validate(request.payload)
                if operation in {"llm.interactive.turn.start", "llm.interactive.queue.start"}:
                    from core.conversation_framework.native_host import NativeConversationHost

                    if type(framework) is NativeConversationHost and not (cancelled is not None and cancelled.is_set()):
                        framework._recover_sequence_session(values.project_id, values.conversation_id)
                host = self._interactive_chat_host(activate=operation != "llm.interactive.queue.list")
                binding = framework.issue_binding(values.project_id, values.conversation_id)
                if host is None:
                    if operation == "llm.interactive.queue.list" and binding.read_queue is not None:
                        from .agent_runtime.queue import entry_view
                        if (framework.validate_binding(binding) is not True
                                or binding.authorize("queue.list", None, None) is not True):
                            raise InteractiveError("llm.interactive.scope_denied")
                        result = binding.read_queue()
                        result = {**result, "entries": [entry_view(item) for item in result["entries"]]}
                    elif operation != MODEL_OPTIONS or self._configuration_state is None:
                        raise InteractiveError("llm.interactive.model_unavailable")
                    else:
                        if (framework.validate_binding(binding) is not True
                                or binding.authorize("model_options", None, None) is not True):
                            raise InteractiveError("llm.interactive.scope_denied")
                        settings = self._configuration_state.settings_store.load()
                        result = {"options": [], "default_model_option_ref": None,
                            "settings_revision": settings.revision,
                            "catalog_revision": self._configuration_state.model_options.catalog_revision}
                else:
                    result = host.dispatch_interactive(binding=binding, operation=operation, request=values)
            responder.complete(result)
        except ValidationError:
            responder.fail("llm.interactive.request_invalid")
        except (KernelDormantError, ProductionHostError):
            responder.fail("llm.interactive.runtime_unavailable")
        except Exception as error:
            code = getattr(error, "code", None)
            if code is None and len(error.args) == 1:
                code = error.args[0]
            responder.fail(code if (isinstance(code, str) and code.isascii() and _stable_code(code)
                and code.startswith(("llm.interactive.", "conversation.", "agent.")))
                else "llm.interactive.operation_failed")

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
                    if self._configuration_only:
                        responder.fail("llm.workbench.chat_unconfigured")
                    else:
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
            if request.operation == DESKTOP_WEB_APPLY_OPERATION:
                responder.fail("llm.workbench.web.beichen_managed")
        except (ConfigError, ValidationError) as error:
            responder.fail(
                "llm.workbench.web.request_invalid"
                if request.operation in {DESKTOP_WEB_APPLY_OPERATION, DESKTOP_WEB_SNAPSHOT_OPERATION}
                else "llm.workbench.settings.request_invalid",
                error=error,
            )
            return

    def _handle_child_model_notes(self, request, responder, cancelled) -> None:
        get = request.operation == GET_CHILD_MODEL_NOTES
        try:
            payload = validate_json_value(GetChildModelNotes if get else SetChildModelNotes, request.payload)
        except ConfigError:
            responder.fail("llm.workbench.child_model_notes.request_invalid")
            return
        try:
            with self._task_admission_lock:
                if getattr(cancelled, "is_set", lambda: False)():
                    responder.fail("sidecar.request_cancelled")
                    return
                if self._root_authority is None:
                    raise ChildModelNotesUnavailable("desktop settings owner is unavailable")
                if get:
                    result = self._child_model_notes.snapshot(payload.catalog)
                else:
                    result = self._child_model_notes.replace(payload, available_refs=self._child_note_available_refs(payload.catalog))
        except ChildModelNotesConflict:
            responder.fail("llm.workbench.child_model_notes.conflict")
            return
        except ChildModelNotesInvalid:
            responder.fail("llm.workbench.child_model_notes.request_invalid")
            return
        except (ConfigError, OSError):
            responder.fail("llm.workbench.child_model_notes.unavailable", retryable=True)
            return
        responder.complete(result)

    def _child_note_available_refs(self, catalog) -> frozenset[str] | None:
        if catalog is None:
            return None
        status = self._channel_cache.status()
        if status["status"] != "ready" or status["stale"] or status["catalog_revision"] != catalog.catalog_revision:
            return None
        if self._host is not None:
            return frozenset(self._interactive_model_refs())
        state = self._configuration_state
        if state is None or not self._configuration_only:
            return None
        return frozenset(option.model_option_ref for option in state.model_options.options
                         if option.selectable and "chat" in option.operations and not option.private_route_binding.reviewer_only)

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
            grant=lambda scope: self._module_origin_authority.grant(scope, feature_slice=feature),
            module_registration=self._module_origin_authority.registration)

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
            allow_plugin_plan=request.operation == "component.llm_workbench.task.submit",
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
            allow_beichen_skill=request.operation == "beichen.llm_workbench.task.submit",
        )

    def _handle_beichen_task_draft_prepare(self, request, responder):
        from core.shared.sequence_skill_wire import BEICHEN_SKILL_TASK_CALLER_INSTANCE
        from .task_tool_prepare import prepare_beichen_task_draft

        if set(request.payload) != {"caller_scope", "declaration"}:
            responder.fail("llm.workbench.request_invalid")
            return
        try:
            scope = request.payload["caller_scope"]
            caller = self._component_origin_authority.beichen_grant(scope)
            if scope["instance_id"] != BEICHEN_SKILL_TASK_CALLER_INSTANCE:
                raise ValueError("Task draft requires the original native Beichen instance")
        except (TypeError, ValueError):
            responder.fail("llm.workbench.request_invalid")
            return
        with self._lock:
            host = self._host
        if host is None:
            responder.fail("llm.workbench.chat_unconfigured" if self._configuration_only
                else "llm.workbench.runtime_not_started", retryable=not self._configuration_only)
            return
        self._complete_standard_call(responder, lambda: prepare_beichen_task_draft(
            caller=caller, declaration=request.payload["declaration"]), diagnostic_request=request)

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
        allow_plugin_plan=False,
        allow_beichen_skill=False,
        module_registration=None,
    ) -> None:
        def reject_before_adoption(code, *, retryable=False):
            # Native correlates this private failure with its original request
            # and held loan. An unvalidated loan_id must never select cleanup.
            responder.fail(
                PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION if "tool_loan" in request.payload else code,
                retryable=retryable,
            )

        outer = set(request.payload)
        plugin_link = request.payload.get("component_plugin_link")
        has_plugin_link = "component_plugin_link" in outer
        has_beichen_skill = "sequence_skill_scope" in outer
        if (not {"caller_scope", "task"} <= outer
                or outer - {"caller_scope", "task", "tool_loan", "component_plugin_link", "sequence_skill_scope"}
                or (has_plugin_link and (not allow_plugin_plan or type(plugin_link) is not dict))
                or (has_beichen_skill and (not allow_beichen_skill or has_plugin_link))):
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
            scope = request.payload.get("caller_scope")
            caller = grant(scope)
            native_loan = None
            resource_database_ocr = False
            sequence_skill_pin = None
            beichen_skill_access = None
            if has_beichen_skill:
                from core.shared.sequence_skill_wire import BEICHEN_SKILL_TASK_CALLER_INSTANCE, BeichenTaskSkillScope
                from .sequence_skill_transport import BeichenTaskSkillAccess

                skill_scope = BeichenTaskSkillScope.model_validate(request.payload["sequence_skill_scope"])
                if (caller.origin.origin_kind is not TaskOriginKind.BEICHEN
                        or scope["instance_id"] != BEICHEN_SKILL_TASK_CALLER_INSTANCE
                        or skill_scope.owner_person_id != scope["person_id"]
                        or skill_scope.workspace_id != scope["workspace_id"]
                        or task.get("external_task_ref") != "beichen-task:" + skill_scope.call_id
                        or task.get("caller_idempotency_key") != "beichen-submit-" + skill_scope.call_id):
                    raise ValueError("Sequence Skill does not match the original native Beichen submission")
                beichen_skill_access = BeichenTaskSkillAccess(skill_scope, caller, self._host_gateway)
            if plugin_link is not None:
                self._validate_component_plugin_link(plugin_link, scope, caller, task)
            if "tool_loan" in request.payload:
                from core.shared.sequence_skill_wire import BEICHEN_SKILL_TASK_CALLER_INSTANCE

                beichen_draft = (task_port_ref == SIDECAR_BEICHEN_TASK_PORT_REF
                    and caller.origin.origin_kind is TaskOriginKind.BEICHEN
                    and caller.origin.owner.owner_namespace == "desktop.beichen"
                    and scope["instance_id"] == BEICHEN_SKILL_TASK_CALLER_INSTANCE)
                if (operation != "llm.task.submit"
                        or (caller.origin.origin_kind not in {TaskOriginKind.COMPONENT, TaskOriginKind.MODULE}
                            and not beichen_draft)
                        or caller.remote_provenance is not None):
                    raise ValueError("private tools require a local caller's submit envelope")
                native_loan = NativeTaskToolLoan.model_validate_json(
                    json.dumps(request.payload["tool_loan"]))
                if beichen_draft or has_plugin_link:
                    from .task_tool_prepare import require_scoped_task_draft_loan

                    if not isinstance(task.get("external_task_ref"), str) or not task["external_task_ref"]:
                        raise ValueError("native Task draft requires its original external Task reference")
                    require_scoped_task_draft_loan(caller=caller, loan=native_loan,
                        component_id=scope["component_id"] if has_plugin_link else None)
                if module_registration is not None:
                    original = module_registration(scope)
                    resource_database_ocr = is_native_database_ocr_scope(original, scope.get("task_type_id"))
                    declaration = original["private_tools"]
                    if declaration is not None and "sequence_skill" in declaration:
                        from core.shared.sequence_skill_wire import SkillMaterialPin
                        from .task_tool_prepare import prepare_module_private_tools

                        prepared = prepare_module_private_tools(caller=caller, module_id=original["module_id"],
                            module_version=original["module_version"], declaration_ref=original["declaration_ref"],
                            declaration=declaration)
                        if prepared.declaration_sha256 != native_loan.declaration_sha256 or prepared.packages != native_loan.packages:
                            raise ValueError("Sequence Skill is not in the original installed Task loan")
                        sequence_skill_pin = SkillMaterialPin.model_validate(declaration["sequence_skill"])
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
            plugin_plan = None
            if plugin_link is not None:
                from core.conversation_framework.native_host import NativeConversationHost
                framework = self._interactive_framework
                if type(framework) is not NativeConversationHost:
                    reject_before_adoption("inspiration.plugin_plan_unavailable")
                    return
                try:
                    plugin_plan = framework.capture_component_task_plugin(plugin_link, caller, task)
                except (OSError, RuntimeError, ValueError):
                    # This exact request has not entered the Task owner.
                    reject_before_adoption("inspiration.plugin_plan_unavailable")
                    return
            self._complete_standard_call(
                responder,
                lambda: self._dispatch_task_with_managed_inputs(
                    host, caller, task, native_loan=native_loan, plugin_plan=plugin_plan,
                    sequence_skill_pin=sequence_skill_pin, beichen_skill_access=beichen_skill_access,
                    resource_database_ocr=resource_database_ocr),
                diagnostic_request=request,
            )

        if operation == "llm.task.submit":
            with self._task_admission_lock:
                dispatch()
            return
        dispatch()

    @staticmethod
    def _validate_component_plugin_link(link, scope, caller, task):
        mapping = {"plugin_id", "installation_id", "package_digest", "activation_id", "dependency_stamp", "page_id",
                   "component_id", "surface_id", "instance_id", "projection_id", "owner_person_id",
                   "subject_id", "workspace_id", "identity_epoch"}
        if (set(link) != mapping or type(scope) is not dict
                or any(type(item) is not str or not 0 < len(item) <= 256 or not item.isascii() for item in link.values())
                or len(link["dependency_stamp"]) != 64
                or any(ch not in "0123456789abcdef" for ch in link["dependency_stamp"])
                or caller.origin.origin_kind is not TaskOriginKind.COMPONENT or caller.remote_provenance is not None
                or caller.producer_binding is None
                or caller.producer_binding.type_id != "yichen.inspiration_generator.generate"
                or link["component_id"] != "yichen.inspiration_generator"
                or link["surface_id"] != "yichen.inspiration_generator.surface.main"
                or any(link[left] != scope.get(right) for left, right in (("owner_person_id", "person_id"),
                    ("subject_id", "native_principal_id"), ("workspace_id", "workspace_id"),
                    ("component_id", "component_id"), ("instance_id", "instance_id")))
                or task.get("operation") != "llm.task.submit" or type(task.get("caller_idempotency_key")) is not str
                or task.get("external_task_ref") != task.get("caller_idempotency_key")):
            raise ValueError("component Task plugin scope is invalid")

    def _dispatch_task_with_managed_inputs(
        self,
        host: WorkbenchV2ProductionHost,
        caller: StandardTaskCallerGrant,
        task: dict[str, object],
        *,
        native_loan: NativeTaskToolLoan | None = None,
        plugin_plan=None,
        sequence_skill_pin=None,
        beichen_skill_access=None,
        resource_database_ocr=False,
    ) -> object:
        extras = {name: value for name, value in (("plugin_plan", plugin_plan),
            ("beichen_skill_access", beichen_skill_access)) if value is not None}
        if native_loan is None:
            result = host.dispatch_trusted_host_task(caller=caller, payload=task, **extras)
        else:
            registry = getattr(self, "_private_tool_loans", None)
            attachment = build_sidecar_task_tool_attachment(
                gateway=self._host_gateway,
                native_loan=native_loan,
                caller=caller,
                request=task,
                on_released=None if registry is None else registry.observe_native_release,
                sequence_skill_pin=sequence_skill_pin,
                resource_database_ocr=resource_database_ocr,
            )
            if caller.origin.origin_kind is TaskOriginKind.MODULE and caller.origin.owner.owner_namespace == "desktop.module":
                self._module_origin_authority.bind_original_attachment(caller, native_loan.loan_id, attachment)
            try:
                result = host.dispatch_trusted_host_task(
                    caller=caller, payload=task, tool_attachment=attachment, **extras)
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
                _DESKTOP_OCR_DEFAULT_OPERATION,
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
                _DESKTOP_OCR_DEFAULT_OPERATION: lambda payload: (
                    manager.set_default_engine(payload) if payload else manager.default_engine_snapshot()
                ),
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
                "channel_configuration": "beichen",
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
