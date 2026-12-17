"""Local native-owner adapter for the conversation framework.

The envelope is carried only by the authenticated private sidecar transport.
Renderer requests never contain identity, directory paths, or authority flags.
The existing native personal-workspace owner is the local core administrator;
remote subjects require a separate registered-roster adapter, not this port.
"""

from __future__ import annotations

from contextlib import ExitStack, contextmanager, nullcontext
from contextvars import ContextVar
from dataclasses import dataclass, replace
from pathlib import Path
from threading import RLock
from time import monotonic, time_ns
from typing import TYPE_CHECKING, Annotated
from urllib.parse import urlsplit
from weakref import ReferenceType, ref

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, TypeAdapter

from core.browser_security.local_document import LocalDocumentError, presentation_status
from core.shared.sequence_external_contract import CHART_DESIGN_ID, MEDIA_PLAN_ID
from core.shared.sequence_skill_wire import SKILL_MATERIAL_DESCRIPTOR_REF, SKILL_READ_DESCRIPTOR_REF
from core.shared.sequence_tool_groups import DATA_CHART_PACKAGE_ID, WORKBENCH_BROWSER_GROUP, WORKBENCH_ENGINEERING_GROUP
from core.shared.workbench_control_wire import (
    SEQUENCE_CONTROL_ACCESS, WORKBENCH_CONVERSATION_RESOURCE, WORKBENCH_CONTROL_GUIDE_ID, WORKBENCH_SCHEDULE_GROUP,
)
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    ConversationRequest, INTERACTIVE_RECEIPT_OPERATIONS, MODEL_OPTIONS, ObjectId, READ_EVENTS, TURN_OPERATIONS, valid_object_id,
)
from core.yichen_llm_workbench.v2.agent_runtime.window_note import WINDOW_NOTE_REF, window_note_argument
from core.yichen_llm_workbench.v2.plugins.manifest import PluginPackageError, Version
from core.yichen_llm_workbench.v2.plugins.mcp_registry import MCP_OPERATIONS
from core.yichen_llm_workbench.v2.plugins.mcp_transport import MCPServiceError
from core.yichen_llm_workbench.v2.plugins.task_lifecycle import TaskPluginNoticeQueue, TrustedTaskPluginPlan
from core.yichen_llm_workbench.v2.interactive_voice import VOICE_OPERATIONS
from core.yichen_llm_workbench.v2.interactive_voice_settings import GET_VOICE_SETTINGS, VOICE_SETTINGS_OPERATIONS
from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF

from .contracts import FrameworkActor, FrameworkError, ToolCapability
from .compaction_preference import COMPACTION_PREFERENCE_OPERATIONS, GET_COMPACTION_PREFERENCE, CompactionPreference
from .design_documents import (
    DESIGN_REFS, OPERATIONS as DESIGN_OPERATIONS, READ_OPERATIONS as DESIGN_READS, DesignDocuments,
    design_tool_arguments,
)
from .design_materials import PICK_VIDEO as DESIGN_VIDEO_PICKER
from .design_settings import SETTINGS_SAVE as DESIGN_SETTINGS_SAVE
from .design_tools import DESIGN_WRITES, create_design_tool_bundle
from .agents import ACTIVE, AGENT_DESCRIPTOR_REF, AgentState
from .attachment_port import AttachmentPort, OPERATIONS as ATTACHMENT_OPERATIONS
from .attachments import AttachmentError, GeneratedAttachmentOrigin
from .citations import LIST_CITATIONS, PRIVATE_CITATIONS, ConversationCitations
from .presentation import PRESENTATION_OPERATIONS, WorkbenchPresentation
from .additional_directories import ADDITIONAL_DIRECTORY_OPERATIONS, AdditionalDirectories, REVOKE_ADDITIONAL_DIRECTORY
from .directory_grants import ProjectDirectoryAuthority
from .engineering import EngineeringEffects
from .engineering_recovery import EngineeringRecovery, OPERATIONS as ENGINEERING_RECOVERY_OPERATIONS
from .original_outputs import (
    LIST_OUTPUTS, OPERATIONS as ORIGINAL_OUTPUT_OPERATIONS, ORIGINAL_ATTACHMENT_OPERATIONS, OriginalOutputs,
)
from .engineering_tools import (
    BROWSER_OBSERVE_REF, BROWSER_PAGE_OFFER_REF, NOTE_ENGINEERING_OPERATIONS, RUN_UNSANDBOXED_COMMAND_REF, EngineeringUnavailable,
    capture_browser_offer_approval, capture_engineering_plan, capture_host_command_authorization,
    create_engineering_tool_bundle, is_engineering_tool_ref,
)
from .owner import ConversationFramework, _SETTLED_STATES, project_plugin_management_identity
from .project_plugin_lifecycle import NativeProjectPluginPhase
from core.shared.project_skill_file_wire import (
    CHECK as PROJECT_SKILL_CHECK, OPERATION as PROJECT_SKILL_FILES, PREFIX as PROJECT_SKILL_PREFIX, NativeRead,
)
from .project_plugin_files import read_admitted_native
from .project_archive import OPERATIONS as PROJECT_ARCHIVE_OPERATIONS, READ_ONLY as PROJECT_ARCHIVE_READS, ProjectArchive
from .project_bound_skills import OPERATIONS as PROJECT_BOUND_SKILL_OPERATIONS, READ_ONLY as PROJECT_BOUND_SKILL_READS
from .project_bound_skills import dispatch as dispatch_project_bound_skills
from .project_plugin_pages import OPERATIONS as PROJECT_PAGE_OPERATIONS, READ_OPERATIONS as PROJECT_PAGE_READS, ProjectPluginPages
from .permission_settings import PERMISSION_OPERATIONS, PermissionSettings
from .public_media_tools import PUBLIC_MEDIA_REF, PublicMediaTools, capture_public_media_approval, create_public_media_bundle
from .public_web_consent import WEB_OPERATIONS, PublicWebConsent
from .plugin_delivery import PLUGIN_REPOSITORY_COMMIT, PLUGIN_REPOSITORY_PREVIEW, PLUGIN_REPOSITORY_RECEIPT
from .plugin_environment import GET as GET_PLUGIN_ENVIRONMENT, OPERATIONS as PLUGIN_ENVIRONMENTS, dispatch_environment
from .sequence_preference import SEQUENCE_PREFERENCE_OPERATIONS, SequencePreference
from .schedule_control import SCHEDULE_OPERATIONS, SCHEDULE_READ_ONLY_OPERATIONS, ScheduleControl
from .session_history import READ_SESSION_HISTORY, SessionHistory
from .session_links import SESSION_LINK_OPERATIONS, SessionLinks
from .session_sidebar import READ_SESSION_SIDEBAR, SessionSidebar
from .beichen_control import BeichenConversationControl
from .workbench_conversation_control import CONTROL_REFS, WorkbenchConversationControl
from .schedule_dispatch import (
    SCHEDULE_AUTHORIZE, SCHEDULE_EFFECT_CURRENT, SCHEDULE_EFFECT_ROUTE, SCHEDULE_POLL, ScheduleDispatch,
)
from .storage import STORAGE_FAILURES, digest
from .window_notes import (
    WindowNoteStore, create_window_note_bundle, matching_note_dispatch, note_owner_sha, note_record,
)
from .wire import (
    COMMANDS, ENGINEERING_COMMAND_STATUS, NATIVE_COMMANDS, PLUGIN_GENERIC_CREATE, PROJECT_PLUGIN_NATIVE_COMMANDS,
    PluginImportPreview, STATUS_ONLY_RECEIPTS,
)

if TYPE_CHECKING:
    from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
    from core.yichen_llm_workbench.v2.sequence_skill_transport import SkillOffer


NATIVE_INVOKE = "host.conversation.invoke"
_LOCAL_APPROVAL_RESOLVE = "conversation.framework.approval.resolve"
NATIVE_ROUTE = "conversation-framework-native"
NATIVE_DIALOG_ROUTE = "conversation-native-dialog"
NATIVE_DIALOG_ACTIONS = frozenset({
    "directory.access.select", "directory.select", "plugin.select-directory",
    "plugin.mcp.select-program", "plugin.mcp.confirm", "plugin.upgrade.confirm",
})
PROJECT_ARCHIVE_DIALOG_ROUTE = "conversation-project-archive-dialog"
PROJECT_ARCHIVE_DIALOG_ACTIONS = frozenset({
    "project.archive.open", "project.archive.save", "project.archive.parent",
    "project.archive.bind", "project.archive.confirm", "project.archive.skill_open",
})
ATTACHMENT_PICKER_ROUTE = "conversation-attachment-picker"
NATIVE_CALLBACK = "conversation.framework.native"
PLUGIN_BUILTIN_PREVIEW = "conversation.framework.plugin.builtin.preview"
NATIVE_OPERATIONS = frozenset({
    *COMMANDS, *NATIVE_COMMANDS, *PROJECT_PLUGIN_NATIVE_COMMANDS, *PROJECT_ARCHIVE_OPERATIONS, *PROJECT_PAGE_OPERATIONS,
    *PROJECT_BOUND_SKILL_OPERATIONS,
    *ATTACHMENT_OPERATIONS, *ENGINEERING_RECOVERY_OPERATIONS, *SEQUENCE_PREFERENCE_OPERATIONS,
    *COMPACTION_PREFERENCE_OPERATIONS, *ORIGINAL_OUTPUT_OPERATIONS,
    MODEL_OPTIONS, READ_EVENTS, *TURN_OPERATIONS,
    PLUGIN_REPOSITORY_PREVIEW, PLUGIN_REPOSITORY_COMMIT, PLUGIN_REPOSITORY_RECEIPT, *MCP_OPERATIONS,
    PLUGIN_BUILTIN_PREVIEW, PLUGIN_GENERIC_CREATE, *PLUGIN_ENVIRONMENTS,
    *VOICE_OPERATIONS, *VOICE_SETTINGS_OPERATIONS, *PERMISSION_OPERATIONS, *ADDITIONAL_DIRECTORY_OPERATIONS, *SCHEDULE_OPERATIONS,
    SCHEDULE_POLL, PROJECT_SKILL_FILES, READ_SESSION_SIDEBAR, READ_SESSION_HISTORY, LIST_CITATIONS,
    *SESSION_LINK_OPERATIONS, *PRESENTATION_OPERATIONS, *DESIGN_OPERATIONS,
})
_READ_ONLY_NATIVE_OPERATIONS = STATUS_ONLY_RECEIPTS | INTERACTIVE_RECEIPT_OPERATIONS | SCHEDULE_READ_ONLY_OPERATIONS | {
    ENGINEERING_COMMAND_STATUS, PLUGIN_REPOSITORY_RECEIPT, GET_PLUGIN_ENVIRONMENT, "conversation.framework.agent.view", GET_VOICE_SETTINGS,
    GET_COMPACTION_PREFERENCE, LIST_OUTPUTS, "conversation.framework.project.plugin.view",
    "conversation.framework.project.plugin.receipt", PROJECT_SKILL_FILES, READ_SESSION_SIDEBAR, READ_SESSION_HISTORY, LIST_CITATIONS,
    *SESSION_LINK_OPERATIONS, *PRESENTATION_OPERATIONS, *PROJECT_ARCHIVE_READS, *PROJECT_PAGE_READS, *PROJECT_BOUND_SKILL_READS,
    *DESIGN_READS,
}
_Identity = Annotated[str, StringConstraints(min_length=1, max_length=256, strip_whitespace=False)]
_MAX_SEQUENCE_SKILL_DISCLOSURES = 64
_DESIGN_PREVIEW_READER = ContextVar("conversation_native_design_preview_reader", default=None)


class NativeInvocation(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    owner_person_id: _Identity
    subject_id: _Identity
    workspace_id: _Identity
    identity_epoch: _Identity
    operation: str
    payload: dict
    local_document_available: bool = False
    computer_use_capture_available: bool = False
    host_version: Version | None = None
    project_plugin_phase: NativeProjectPluginPhase | None = None
    project_plugin_coordinator: bool = False


class _PluginChannelCatalog(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    generation: Annotated[int, Field(ge=1)]
    identity_epoch: Annotated[int, Field(ge=0)]
    worker_generation: Annotated[int, Field(ge=0)]
    channels: dict[Annotated[str, StringConstraints(min_length=1, max_length=256)], Version]


class _DeliveryAnchor(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    turn_id: ObjectId
    turn_epoch: ObjectId
    item_id: ObjectId
    terminal_event_id: ObjectId


class _AttachmentDeliveries(ConversationRequest):
    delivery_anchors: list[_DeliveryAnchor] = Field(max_length=96)


@dataclass(frozen=True, slots=True)
class _SequenceSkillDisclosure:
    binding: ReferenceType[InteractiveBinding]
    scope: dict
    offers: tuple[SkillOffer, ...]


class NativeConversationHost(ConversationFramework):
    def __init__(self, *, roots, model_options, tool_options, gateway,
                 approval_model_ref=None, review_action=None, enable_plugin_mcp: bool = True,
                 permission_model_options=None, review_observed_action=None, plugin_tool_descriptors=None,
                 project_plugin_skill_owner=None):
        if type(enable_plugin_mcp) is not bool:
            raise ValueError("invalid trusted plugin MCP capability")
        self._native_gateway = gateway
        self._plugin_tool_descriptors = plugin_tool_descriptors
        self._native_lock = RLock()
        self._native_identity = None
        self._native_actor = None
        self._native_document_available = False
        self._native_computer_use_capture_available = False
        self._native_cleanup_scanned = False
        self._native_context = ContextVar("conversation_native_actor", default=None)
        self._local_approval_resolver = ContextVar("conversation_local_approval_resolver", default=None)
        self._public_web_consent = PublicWebConsent(self)
        self._public_media_tools = PublicMediaTools(self)
        self._ordinary_session_listing = ContextVar("conversation_ordinary_session_listing", default=False)
        self._project_archive = ProjectArchive(self, roots.data_root)
        self._project_pages = ProjectPluginPages(self)
        self._project_plugin_context = ContextVar("native_project_plugin", default=None)
        self._project_plugin_projection = ContextVar("native_project_plugin_projection", default=None)
        self._project_plugin_phase = ContextVar("native_project_plugin_phase", default=None)
        self._project_plugin_coordinator = ContextVar("native_project_plugin_coordinator", default=False)
        self._native_generic_create = ContextVar("native_generic_plugin_create", default=None)
        self._plugin_environment_request = ContextVar("native_plugin_environment", default=None)
        self._plugin_environment_root = roots.data_root / "conversation_framework"
        from core.yichen_llm_workbench.v2.child_model_notes import ChildModelNotesAuthority

        self._child_model_notes = ChildModelNotesAuthority(roots.data_root)
        self._task_plugin_notices = TaskPluginNoticeQueue()
        self._engineering_context = ContextVar("conversation_engineering_context", default=None)
        self._host_command_steers: dict[str, str] = {}
        self._document_grants: dict[tuple[str, str, int, str], float] = {}
        self._schedule_control = ScheduleControl(self)
        self._session_sidebar = SessionSidebar(self)
        self._session_history = SessionHistory(self)
        self._citations = ConversationCitations(self)
        self._session_links = SessionLinks(self)
        self.presentation = WorkbenchPresentation(self)
        self.beichen_control = BeichenConversationControl(self)
        self._workbench_conversations = WorkbenchConversationControl(self)
        from .local_history import LocalWorkbenchHistory

        self._local_workbench_history = LocalWorkbenchHistory(self)
        self._local_history_context = ContextVar("conversation_local_history_context", default=None)
        self._schedule_dispatch = ScheduleDispatch(self)
        self._sequence_preference = SequencePreference(roots.data_root / "conversation_framework")
        self._compaction_preference = CompactionPreference(roots.data_root / "conversation_framework")
        self._sequence_skill_offers: dict[str, _SequenceSkillDisclosure] = {}
        from core.yichen_llm_workbench.v2.sequence_mcp_transport import SharedMcpTransport
        self._shared_mcp = SharedMcpTransport(gateway, scope=self.native_sequence_scope,
                                             turn_scope=self._active_shared_mcp_scope,
                                             preference=self.sequence_preference)
        self._permissions = PermissionSettings(
            self, roster=lambda: self._native_request("permission.roster", {}),
            model_options=permission_model_options if permission_model_options is not None else lambda: [],
        )
        self._additional_directories = AdditionalDirectories(self, lambda path: self._engineering.validate_directory_request(path))
        from .engineering_mxc import managed_workspace_parent

        self.directory_authority = ProjectDirectoryAuthority(
            roots.data_root / "project_directories", native_select=self._select_directory,
            managed_workspace_parent=managed_workspace_parent(roots),
        )
        try:
            super().__init__(
                roots.data_root / "conversation_framework",
                resolve_actor=self._request_actor,
                resolve_bound_actor=self._bound_actor,
                model_options=model_options,
                tool_options=tool_options,
                policy_capability=self._effect_policy,
                approval_model_ref=approval_model_ref,
                review_action=review_action,
                review_observed_action=review_observed_action,
                select_project_directory=self.directory_authority.select,
                resolve_directory_selection=self.directory_authority.resolve_selection,
                resolve_project_selections=self.directory_authority.resolve_project_selections,
                create_internal_directory=self.directory_authority.create_internal,
                forget_directory_grant=self.directory_authority.forget,
                resolve_attachment_input=self._resolve_attachment_input_source,
                plugin_data_root=roots.data_root / "conversation_plugins",
                select_plugin_directory=self._select_plugin_directory,
                authorize_project_plugin_management=self._authorize_native_project_plugin,
                can_manage_project_plugin=lambda actor: self._project_plugin_projection.get() is actor,
                project_plugin_skill_owner=project_plugin_skill_owner,
            )
        except BaseException:
            self.directory_authority.close()
            raise
        try:
            self._design_documents = DesignDocuments(self)
            self._window_notes = WindowNoteStore(self)
            self.attachments = AttachmentPort(self, roots.data_root / "conversation_attachments")
            self._engineering = EngineeringEffects(self, roots)
            self._engineering_recovery = EngineeringRecovery(self, self._engineering)
            self.original_outputs = OriginalOutputs(self, self._engineering)
            self._delete_owned_attachments = self._delete_conversation_resources
        except BaseException:
            self.close()
            raise
        if self._plugins is not None:
            self._plugins.attach_upgrade_confirmation(self._confirm_plugin_upgrade)
        if enable_plugin_mcp and self._plugins is not None:
            try:
                self._plugins.attach_mcp(roots.data_root / "conversation_plugin_mcp",
                    select_program=self._select_mcp_program, confirm=self._confirm_mcp, read_only=True)
            except (OSError, RuntimeError, ValueError):
                # A damaged optional registry cannot block the conversation owner.
                pass

    def dispatch(self, operation, payload):
        if operation in DESIGN_OPERATIONS:
            return self._design_documents.dispatch(operation, payload)
        if operation in {READ_SESSION_SIDEBAR, "conversation.framework.session.list", *SESSION_LINK_OPERATIONS}:
            token = self._ordinary_session_listing.set(True)
            try:
                if operation == READ_SESSION_SIDEBAR:
                    return self._session_sidebar.read(payload)
                if operation in SESSION_LINK_OPERATIONS:
                    return self._session_links.dispatch(operation, payload)
                return super().dispatch(operation, payload)
            finally:
                self._ordinary_session_listing.reset(token)
        if operation == LIST_CITATIONS:
            return self._citations.read(payload)
        if operation in PRESENTATION_OPERATIONS:
            return self.presentation.dispatch(operation, payload)
        if operation == PROJECT_SKILL_FILES:
            return read_admitted_native(self, payload)
        if operation in PROJECT_ARCHIVE_OPERATIONS:
            return self._project_archive.dispatch(operation, payload)
        if operation in PROJECT_BOUND_SKILL_OPERATIONS:
            return dispatch_project_bound_skills(self, operation, payload)
        if operation in PROJECT_PAGE_OPERATIONS:
            return self._project_pages.dispatch(operation, payload)
        if operation in PROJECT_PLUGIN_NATIVE_COMMANDS:
            return self._project_plugin_lifecycle.dispatch(operation, payload, phase=self._project_plugin_phase.get())
        if operation in PLUGIN_ENVIRONMENTS:
            actor = self._request_actor()
            if (actor is None or self._plugins is None or type(payload) is not dict
                    or self._plugin_environment_request.get() != (actor, operation, digest(payload))):
                raise FrameworkError("plugin_access_denied")
            return dispatch_environment(self._plugins, actor, self._plugin_environment_root, operation, payload)
        if operation == PLUGIN_GENERIC_CREATE:
            if (self._plugins is None or type(payload) is not dict
                    or payload != self._native_generic_create.get()):
                raise FrameworkError("plugin_access_denied")
            return self._plugins.create_generic(payload)
        if operation in SCHEDULE_OPERATIONS:
            return self._schedule_control.dispatch(operation, payload)
        if operation == ENGINEERING_COMMAND_STATUS:
            actor = self._request_actor()
            if actor is None or not actor.core_admin:
                raise FrameworkError("engineering_command_status_denied")
            try:
                NATIVE_COMMANDS[operation].model_validate(payload)
            except ValueError as error:
                raise FrameworkError("engineering_command_status_request_invalid") from error
            result = self._engineering.command_status()
            if self._request_actor() is not actor:
                raise FrameworkError("engineering_command_status_denied")
            return result
        if operation in PERMISSION_OPERATIONS:
            return self._permissions.dispatch(operation, payload)
        if operation in ADDITIONAL_DIRECTORY_OPERATIONS:
            if operation == REVOKE_ADDITIONAL_DIRECTORY:
                return self._additional_directories.dispatch(operation, payload, on_revoked=self._revoke_document_grant)
            return self._additional_directories.dispatch(operation, payload)
        if operation in MCP_OPERATIONS:
            return self.dispatch_plugin_mcp(operation, payload)
        if operation == PLUGIN_BUILTIN_PREVIEW:
            actor = self._request_actor()
            if actor is None or not actor.core_admin or self._plugins is None:
                raise FrameworkError("plugin_access_denied")
            try:
                request = PluginImportPreview.model_validate(payload)
            except ValueError as error:
                raise FrameworkError("request_invalid") from error
            try:
                result = self._native_request("plugin.builtin-inspiration", {}, timeout=1.0)
            except SidecarHostGatewayError as error:
                raise FrameworkError("plugin_import_unavailable") from error
            if (type(result) is not dict or set(result) != {"manifest"} or type(result["manifest"]) is not str
                    or len(result["manifest"]) > 4096):
                raise FrameworkError("plugin_import_unavailable")
            try:
                manifest_bytes = result["manifest"].encode("utf-8")
            except UnicodeError as error:
                raise FrameworkError("plugin_import_unavailable") from error
            if len(manifest_bytes) > 4096 or self._request_actor() is not actor:
                raise FrameworkError("plugin_import_unavailable")
            return self._plugins.preview_builtin_inspiration(request.request_id, manifest_bytes)
        if operation in {PLUGIN_REPOSITORY_PREVIEW, PLUGIN_REPOSITORY_COMMIT, PLUGIN_REPOSITORY_RECEIPT}:
            if self._plugins is None:
                raise FrameworkError("plugin_catalog_unavailable")
            try:
                if operation == PLUGIN_REPOSITORY_PREVIEW:
                    return self._plugins.repository.dispatch(payload)
                return self._plugins.repository.complete(operation, payload)
            except PluginPackageError as error:
                raise FrameworkError(error.code) from error
        if operation in SEQUENCE_PREFERENCE_OPERATIONS:
            actor = self._actor()
            if not actor.core_admin:
                raise FrameworkError("sequence_preference_denied")
            from .sequence_edits import sequence_preference_edit_fence
            from .sequence_preference import SET_SEQUENCE_PREFERENCE

            with sequence_preference_edit_fence() if operation == SET_SEQUENCE_PREFERENCE else nullcontext():
                return self._sequence_preference.dispatch(operation, payload)
        if operation in COMPACTION_PREFERENCE_OPERATIONS:
            if not self._actor().core_admin:
                raise FrameworkError("compaction_preference_denied")
            return self._compaction_preference.dispatch(operation, payload)
        if operation in ATTACHMENT_OPERATIONS:
            if operation == "conversation.framework.attachment.list" and type(payload) is dict and "delivery_anchors" in payload:
                return self._attachment_deliveries(_AttachmentDeliveries.model_validate(payload))
            if operation in ORIGINAL_ATTACHMENT_OPERATIONS and type(payload) is dict and payload.get("original") is True:
                return self.original_outputs.attachment(operation, payload)
            return self.attachments.dispatch(operation, payload)
        if operation in ENGINEERING_RECOVERY_OPERATIONS:
            return self._engineering_recovery.dispatch(operation, payload)
        if operation in ORIGINAL_OUTPUT_OPERATIONS:
            return self.original_outputs.dispatch(operation, payload)
        return super().dispatch(operation, payload)

    def dispatch_plugin_mcp(self, operation, payload, *, cancelled=None):
        if self._plugins is None or self._plugins.mcp is None:
            raise FrameworkError("plugin_mcp_registry_unavailable")
        try:
            return self._plugins.mcp.dispatch(operation, payload,
                cancelled=None if cancelled is None else cancelled.is_set)
        except MCPServiceError as error:
            raise FrameworkError(error.code) from error

    def sequence_preference(self):
        return self._sequence_preference.get()

    def shared_sequence_mcp_bundle(self):
        from core.yichen_llm_workbench.v2.sequence_mcp_transport import shared_mcp_tool_bundle

        return shared_mcp_tool_bundle(self._shared_mcp)

    def shared_sequence_skill_bundle(self):
        from time import time_ns
        from core.yichen_llm_workbench.v2.production_config import _merge_managed_non_web_tool_bundles
        from core.yichen_llm_workbench.v2.sequence_skill_transport import interactive_skill_tool_bundle, skill_tool_bundle

        checked_at = time_ns() // 1_000_000
        return _merge_managed_non_web_tool_bundles(skill_tool_bundle(checked_at_unix_ms=checked_at),
                                                    interactive_skill_tool_bundle(checked_at_unix_ms=checked_at))

    def sequence_edit_bundle(self):
        from time import time_ns
        from .sequence_edits import create_sequence_edit_bundle

        return create_sequence_edit_bundle(execute=self.execute_sequence_edit, checked_at_unix_ms=time_ns() // 1_000_000)

    def execute_sequence_edit(self, binding, action, arguments, *, current):
        from .sequence_edits import live_sequence_edit_lease, request_sequence_edit

        with self._guard:
            context = self._issued.get(binding)
            if (context is None or context.child is not None or context.control_subject is not None
                    or context.control_current is not None):
                return {"state": "rejected"}
        preference = self.sequence_preference()
        if not current() or not self.validate_binding(binding) or not preference["enabled"]:
            return {"state": "rejected"}
        scope = self.native_sequence_scope(binding)

        def send(lease=None):
            return request_sequence_edit(self._native_gateway, scope=scope, action=action, arguments=arguments,
                                         preference_revision=preference["revision"], lease=lease)

        def live():
            with self._guard:
                agent = self._agents.owner_record(context.agent_uid)
                if (self._issued.get(binding) is not context or agent is None or agent.turn_id is None
                        or agent.state not in ACTIVE or agent.state is AgentState.CANCELLING):
                    return False
            return (current() and self.validate_binding(binding) and self.native_sequence_scope(binding) == scope
                    and self.sequence_preference() == preference and current())

        try:
            if action != "apply":
                return send()
            with live_sequence_edit_lease(scope, arguments, preference["revision"], live) as lease:
                return send(lease)
        except SidecarHostGatewayError:
            return {"state": "outcome_unknown" if action == "apply" else "unavailable"}

    def workbench_control_bundle(self):
        from time import time_ns
        from .schedule_tools import create_workbench_control_bundle

        return create_workbench_control_bundle(execute=self.execute_workbench_control, checked_at_unix_ms=time_ns() // 1_000_000)

    def _control_access(self, scope, resource):
        try:
            reply = self._native_gateway.request(parent_request_id=SEQUENCE_CONTROL_ACCESS,
                operation=SEQUENCE_CONTROL_ACCESS, payload={'resource': resource, 'scope': scope}, timeout_seconds=1.0)
            if (type(reply) is not dict or reply.get('state') != 'current' or type(reply.get('revision')) is not int
                    or not 0 <= reply['revision'] <= 2**63 - 1):
                return None
            return reply
        except (OSError, RuntimeError, ValueError, AttributeError):
            return None

    def local_expression_enabled(self, binding):
        with self._guard:
            context = self._issued.get(binding)
            return context is not None and self._local_host_command_context(context)

    def workbench_control_access(self, binding, resource):
        try:
            if binding.child is not None or not self.validate_binding(binding):
                return None
            preference = self.sequence_preference()
            if not preference['enabled']:
                return None
            if resource == WORKBENCH_CONVERSATION_RESOURCE:
                with self._guard:
                    context = self._issued.get(binding)
                    if (context is None or not self._local_host_command_context(context)
                            or CONTROL_REFS.keys().isdisjoint(context.tool_refs)):
                        return None
            reply = self._control_access(self.native_sequence_scope(binding), resource)
            if reply is None or not self.validate_binding(binding):
                return None
            current = self.sequence_preference()
            if resource == WORKBENCH_CONVERSATION_RESOURCE:
                if current != preference:
                    return None
                revision = int(digest([resource, reply['revision'], preference['revision']])[:15], 16)
                return {**reply, 'revision': revision}
            return reply if current['enabled'] else None
        except (OSError, RuntimeError, ValueError):
            return None

    def due_workbench_schedule_revision(self, actor, source):
        preference = self.sequence_preference()
        if not preference['enabled']:
            return None
        with self._native_lock:
            if self._native_actor is not actor or self._native_identity is None:
                return None
            owner, subject, workspace, epoch = self._native_identity
        scope = {'owner_person_id': owner, 'subject_id': subject, 'workspace_id': workspace,
                 'identity_epoch': epoch, 'project_id': source.project_id, 'conversation_id': source.conversation_id,
                 'owner_epoch': source.owner_epoch}
        reply = self._control_access(scope, 'schedule')
        if reply is None or self.sequence_preference() != preference:
            return None
        return preference['revision'], reply['revision']

    def execute_workbench_control(self, binding, action, arguments, *, expected_revision, operation_id, current,
                                  on_admitted, descriptor_ref=None, turn_id=None, launch=None, on_disclosure=None):
        from .schedule_tools import workbench_control_resource

        resource = ('guide' if action == 'guide' else 'schedule') if descriptor_ref is None else workbench_control_resource(descriptor_ref)

        def fresh():
            reply = self.workbench_control_access(binding, resource) if current() else None
            return reply is not None and reply['revision'] == expected_revision and current()

        if resource == WORKBENCH_CONVERSATION_RESOURCE:
            return self._workbench_conversations.execute(binding, descriptor_ref, action, arguments,
                turn_id=turn_id, operation_id=operation_id, fresh=fresh, on_admitted=on_admitted, launch=launch,
                on_disclosure=on_disclosure)

        with self._guard:
            context = self._issued.get(binding)
            if context is None or context.child is not None:
                raise FrameworkError('schedule_source_denied')
            actor = context.actor
        if action == 'guide':
            reply = self.workbench_control_access(binding, 'guide') if current() else None
            content = None if reply is None else reply.get('content')
            if (reply is None or reply['revision'] != expected_revision or type(content) is not str
                    or not 0 < len(content.encode('utf-8')) <= 12 * 1024 or not current()):
                raise FrameworkError('schedule_source_denied')
            on_admitted()
            result = {'content': content, 'definition_hash': reply.get('definition_hash')}
            if self.local_expression_enabled(binding):
                from core.shared.conversation_expression import EXPRESSION_GUIDE
                result['local_expression'] = EXPRESSION_GUIDE
            return result
        return self._schedule_control.model_control(action, arguments, actor=actor, binding=binding,
            fresh=fresh, operation_id=operation_id, on_admitted=on_admitted)

    def _sequence_skill_discovery(self, *, binding_lookup):
        return lambda turn_id: self._discover_sequence_skills(binding_lookup(), turn_id)

    def _sequence_skill_check(self, *, binding_lookup):
        return lambda turn_id: self._sequence_skill_offers_current(binding_lookup(), turn_id)

    def _sequence_skill_input(self, context, *, binding_lookup):
        return (None if context.child is None or context.child.skill_offer is None else
                lambda turn_id: self._open_sequence_skill(binding_lookup(), turn_id))

    def _sequence_skill_direct_input(self, context, *, binding_lookup):
        return (None if SKILL_MATERIAL_DESCRIPTOR_REF not in context.tool_refs or not self._sequence_skill_conversation(context) else
                lambda turn_id, skill_ref: self._open_disclosed_sequence_skill(binding_lookup(), turn_id, skill_ref))

    @staticmethod
    def _sequence_skill_conversation(context):
        # A private conversation and its children are not scheduled or controlled projections.
        return (context.control_subject is None and context.control_current is None
                and context.effect_current is None and context.append_start is None)

    def _sequence_skill_material_rule(self, context):
        if context.scope.permission_mode != "custom":
            return "allow"
        rules = self._workspace_permission_policy(context.actor.workspace_id).custom_rules
        return rules.get(SKILL_MATERIAL_DESCRIPTOR_REF, rules.get(SKILL_READ_DESCRIPTOR_REF, "allow"))

    def _active_sequence_skill_scope_locked(self, binding, turn_id, *, descriptor_ref=None):
        context = self._issued.get(binding)
        refs = (AGENT_DESCRIPTOR_REF, SKILL_MATERIAL_DESCRIPTOR_REF) if descriptor_ref is None else (descriptor_ref,)
        if context is None or not any(ref in context.tool_refs and self._tool_ref_current(context, ref)
                and (ref != SKILL_MATERIAL_DESCRIPTOR_REF or (self._sequence_skill_conversation(context)
                     and self._sequence_skill_material_rule(context) != "deny"))
                for ref in refs):
            raise FrameworkError("agent_skill_unavailable")
        self._agent_effects._active(context, turn_id)
        return self.native_sequence_scope(binding)

    def _prune_sequence_skill_offers_locked(self):
        for turn_id, disclosure in tuple(self._sequence_skill_offers.items()):
            binding = disclosure.binding()
            context = None if binding is None else self._issued.get(binding)
            if context is not None:
                try:
                    agent = self._agents.owner_record(context.agent_uid)
                except (OSError, RuntimeError, ValueError):
                    continue  # Unavailable state is not proof that a turn ended.
                if (agent is not None and agent.turn_id == turn_id and agent.owner_epoch == context.agent_owner_epoch
                        and agent.state in ACTIVE and agent.state is not AgentState.CANCELLING):
                    continue
            del self._sequence_skill_offers[turn_id]

    def _sequence_skill_disclosure_current_locked(self, binding, turn_id, disclosure, *, descriptor_ref=None):
        return (self._sequence_skill_offers.get(turn_id) is disclosure and disclosure.binding() is binding
                and self._active_sequence_skill_scope_locked(binding, turn_id, descriptor_ref=descriptor_ref) == disclosure.scope)

    def _disclosed_sequence_skill_locked(self, context, turn_id, skill_ref, descriptor_ref):
        disclosure = self._sequence_skill_offers.get(turn_id)
        binding = None if disclosure is None else disclosure.binding()
        if (binding is None or self._issued.get(binding) is not context
                or not self._sequence_skill_disclosure_current_locked(binding, turn_id, disclosure,
                                                                      descriptor_ref=descriptor_ref)):
            raise FrameworkError("agent_skill_unavailable")
        selection = next((item for item in disclosure.offers if item.pin.content_pin == skill_ref), None)
        if selection is None:
            raise FrameworkError("agent_skill_unavailable")
        return binding, disclosure, selection

    def _discover_sequence_skills(self, binding, turn_id):
        from core.yichen_llm_workbench.v2.sequence_skill_transport import (
            interactive_request, material_monitoring_alerts, parse_offers,
        )

        try:
            with self._guard:
                scope = self._active_sequence_skill_scope_locked(binding, turn_id)
            if not self.sequence_preference()["enabled"]:
                return ()
            result = interactive_request(self._native_gateway, scope, "offer")
            offers = parse_offers(result, allow_official=True)
            if not offers:
                return offers, ''
            if not self.validate_binding(binding) or not self.sequence_preference()["enabled"]:
                return ()
            with self._guard:
                if self._active_sequence_skill_scope_locked(binding, turn_id) != scope:
                    return ()
                self._prune_sequence_skill_offers_locked()
                if (turn_id in self._sequence_skill_offers
                        or len(self._sequence_skill_offers) >= _MAX_SEQUENCE_SKILL_DISCLOSURES):
                    return ()
                # Keep the original disclosure for this turn, not for an approval-clock window.
                self._sequence_skill_offers[turn_id] = _SequenceSkillDisclosure(ref(binding), scope, offers)
            return offers, material_monitoring_alerts(result)
        except (OSError, RuntimeError, ValueError):
            return ()

    def _select_agent_skill(self, context, skill_ref):
        from core.yichen_llm_workbench.v2.sequence_skill_transport import interactive_request, material_revision

        try:
            with self._guard:
                agent = self._agent_effects._active(context)
                turn_id = agent.turn_id
                binding, row, selection = self._disclosed_sequence_skill_locked(context, turn_id, skill_ref,
                                                                                 AGENT_DESCRIPTOR_REF)
            if (not self.sequence_preference()["enabled"] or not self.validate_binding(binding)
                    or material_revision(interactive_request(self._native_gateway, row.scope, "check",
                            pin=selection.pin.model_dump(mode="json"))) != selection.revision
                    or not self.validate_binding(binding) or not self.sequence_preference()["enabled"]):
                raise FrameworkError("agent_skill_unavailable")
            with self._guard:
                if not self._sequence_skill_disclosure_current_locked(binding, turn_id, row,
                                                                      descriptor_ref=AGENT_DESCRIPTOR_REF):
                    raise FrameworkError("agent_skill_unavailable")
            return selection
        except (OSError, RuntimeError, ValueError):
            raise FrameworkError("agent_skill_unavailable") from None

    def _sequence_skill_offers_current(self, binding, turn_id):
        from core.yichen_llm_workbench.v2.sequence_skill_transport import interactive_request, parse_offers

        try:
            with self._guard:
                row = self._sequence_skill_offers.get(turn_id)
                if row is None or not self._sequence_skill_disclosure_current_locked(binding, turn_id, row):
                    return False
            if not self.sequence_preference()["enabled"]:
                return False
            refreshed = parse_offers(interactive_request(self._native_gateway, row.scope, "offer"), allow_official=True)
            if refreshed != row.offers or not self.validate_binding(binding) or not self.sequence_preference()["enabled"]:
                return False
            with self._guard:
                return self._sequence_skill_disclosure_current_locked(binding, turn_id, row)
        except (OSError, RuntimeError, ValueError):
            return False

    def _open_sequence_skill(self, binding, turn_id):
        from core.yichen_llm_workbench.v2.sequence_skill_transport import SkillUnavailable

        def current():
            try:
                with self._guard:
                    context = self._issued.get(binding)
                    if (context is None or context.child is None or context.child.skill_offer is not selected
                            or context.child.turn_id != turn_id):
                        return False
                    self._agent_effects._active(context, turn_id)
                return self.validate_binding(binding) and self.sequence_preference()["enabled"]
            except (OSError, RuntimeError, ValueError):
                return False

        with self._guard:
            context = self._issued.get(binding)
            if context is None or context.child is None or context.child.skill_offer is None:
                raise SkillUnavailable("sequence_skill_unavailable")
            selected = context.child.skill_offer
            scope = self.native_sequence_scope(binding)

        return self._bind_sequence_skill_material(turn_id, scope, selected, current)

    def _open_disclosed_sequence_skill(self, binding, turn_id, skill_ref):
        from core.yichen_llm_workbench.v2.sequence_skill_transport import SkillUnavailable

        try:
            with self._guard:
                issued, row, selected = self._disclosed_sequence_skill_locked(self._issued.get(binding), turn_id,
                                                                               skill_ref, SKILL_MATERIAL_DESCRIPTOR_REF)
                if issued is not binding:
                    raise FrameworkError("agent_skill_unavailable")
        except (OSError, RuntimeError, ValueError):
            raise SkillUnavailable("sequence_skill_unavailable") from None

        def current():
            try:
                if not self.validate_binding(binding) or not self.sequence_preference()["enabled"]:
                    return False
                with self._guard:
                    return self._sequence_skill_disclosure_current_locked(binding, turn_id, row,
                                                                          descriptor_ref=SKILL_MATERIAL_DESCRIPTOR_REF)
            except (OSError, RuntimeError, ValueError):
                return False

        return self._bind_sequence_skill_material(turn_id, row.scope, selected, current)

    def _bind_sequence_skill_material(self, turn_id, scope, selected, current):
        from core.yichen_llm_workbench.v2.sequence_skill_transport import (
            SkillChildMaterial, SkillUnavailable, interactive_request,
        )

        def invoke(kind, **payload):
            if kind != "terminal" and not current():
                raise SkillUnavailable("sequence_skill_unavailable")
            value = interactive_request(self._native_gateway, scope, kind, **payload)
            if kind != "terminal" and not current():
                raise SkillUnavailable("sequence_skill_unavailable")
            return value

        return SkillChildMaterial(selected.pin, "interactive-" + turn_id, invoke, selected.revision)

    def _active_shared_mcp_scope(self, binding, turn_id):
        from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding

        if type(binding) is not InteractiveBinding or binding.child is not None or not self.validate_binding(binding):
            raise FrameworkError("sequence_scope_denied")
        with self._guard:
            context = self._issued.get(binding)
            if context is None:
                raise FrameworkError("sequence_scope_denied")
            self._agent_effects._active(context, turn_id)
            return self.native_sequence_scope(binding)

    def discover_shared_sequence_mcp(self, binding, turn_id):
        return self._shared_mcp.discover(binding, turn_id)

    def shared_sequence_mcp_disclosure_current(self, binding, turn_id):
        return self._shared_mcp.disclosure_is_current(binding, turn_id)

    def _request_actor(self):
        value = self._native_context.get()
        with self._native_lock:
            return self._native_actor if value is not None and value is self._native_actor else None

    def _bound_actor(self, subject, workspace):
        with self._native_lock:
            actor = self._native_actor
            return actor if actor is not None and (actor.subject_id, actor.workspace_id) == (subject, workspace) else None

    def voice_model_allowed(self, binding, model_ref):
        with self._guard:
            context = self._issued.get(binding)
            if context is None:
                return False
            self._bound_scope(context, "send")
            actor = context.actor
            return actor.core_admin or ("voice.use" in actor.features and model_ref in actor.model_refs)

    @contextmanager
    def invocation(self, payload, *, _schedule_current=None, _control_only=False):
        request = NativeInvocation.model_validate(payload)
        if request.operation not in NATIVE_OPERATIONS:
            raise FrameworkError("native_operation_denied")
        project_plugin_operation = request.operation in PROJECT_PLUGIN_NATIVE_COMMANDS
        phase = request.project_plugin_phase
        if ("project_plugin_phase" in request.model_fields_set and (not project_plugin_operation or phase is None)
                or "project_plugin_coordinator" in request.model_fields_set and (
                    _control_only or request.operation not in {"conversation.framework.project.list", READ_SESSION_SIDEBAR})):
            raise FrameworkError("native_operation_denied")
        if phase is not None and (request.operation.endswith(".receipt")
                or request.operation.endswith(".view") != (phase.kind == "view")):
            raise FrameworkError("native_operation_denied")
        generic_create = request.operation == PLUGIN_GENERIC_CREATE
        if (project_plugin_operation or generic_create or request.operation in PLUGIN_ENVIRONMENTS or request.operation in PROJECT_ARCHIVE_OPERATIONS
                or request.operation in PROJECT_PAGE_OPERATIONS or request.operation in PROJECT_BOUND_SKILL_OPERATIONS
                or request.operation in {READ_SESSION_SIDEBAR, READ_SESSION_HISTORY, LIST_CITATIONS, *SESSION_LINK_OPERATIONS}
                or request.operation in PRESENTATION_OPERATIONS or request.operation in DESIGN_OPERATIONS) and _control_only:
            raise FrameworkError("native_operation_denied")
        project_plugin_request = (project_plugin_management_identity(request.operation, request.payload)
                                  if project_plugin_operation else None)
        if request.operation == PROJECT_SKILL_FILES:
            packet = NativeRead.model_validate(request.payload)
            if (_control_only or packet.owner_person_id != request.owner_person_id
                    or packet.workspace_id != request.workspace_id
                    or not self._schedule_native_check(PROJECT_SKILL_PREFIX + packet.challenge, PROJECT_SKILL_CHECK)):
                raise FrameworkError("project_plugin_file_denied")
        if (request.operation in PROJECT_ARCHIVE_OPERATIONS or request.operation in PROJECT_PAGE_OPERATIONS
                or request.operation in PROJECT_BOUND_SKILL_OPERATIONS or request.operation == PROJECT_SKILL_FILES):
            project_plugin_request = request.operation, digest(request.payload)
        identity = (request.owner_person_id, request.subject_id, request.workspace_id, request.identity_epoch)
        if any(value.strip() != value or any(ord(char) < 32 for char in value) for value in identity):
            raise FrameworkError("native_identity_invalid")
        if request.operation == SCHEDULE_POLL:
            if request.payload or not request.model_fields_set.isdisjoint({"local_document_available", "computer_use_capture_available"}):
                raise FrameworkError("schedule_request_invalid")
            # Do not install or reenter a cached actor without the exact native
            # request's independent challenge. Polling has no directory dialogs.
            if _schedule_current is None or _schedule_current() is not True:
                raise FrameworkError("schedule_poll_unavailable")
        with self._native_lock:
            if self._native_identity is None:
                self._native_actor = FrameworkActor(request.subject_id, request.workspace_id, core_admin=True)
                self._native_identity = identity
            elif self._native_identity != identity:
                # An authenticated native identity transition retires the old
                # process; never resurrect an earlier scope from a late frame.
                raise FrameworkError("native_identity_changed")
            if request.operation not in {SCHEDULE_POLL, PROJECT_SKILL_FILES, READ_SESSION_SIDEBAR, READ_SESSION_HISTORY, LIST_CITATIONS,
                                         *SESSION_LINK_OPERATIONS, *DESIGN_OPERATIONS} and not _control_only:
                self._native_document_available = request.local_document_available
                if "computer_use_capture_available" in request.model_fields_set:
                    self._native_computer_use_capture_available = request.computer_use_capture_available
            actor = self._native_actor
        token = self._native_context.set(actor)
        approval_token = self._local_approval_resolver.set(
            actor if not _control_only and request.operation == _LOCAL_APPROVAL_RESOLVE else None)
        project_plugin_token = self._project_plugin_context.set(
            (actor, *project_plugin_request) if project_plugin_request is not None else None)
        phase_token = self._project_plugin_phase.set(phase)
        coordinator_token = self._project_plugin_coordinator.set(request.project_plugin_coordinator)
        projection_token = self._project_plugin_projection.set(
            actor if not _control_only and request.operation in {"conversation.framework.project.list", READ_SESSION_SIDEBAR} else None)
        generic_create_token = self._native_generic_create.set(request.payload.copy() if generic_create else None)
        env_token = self._plugin_environment_request.set(
            (actor, request.operation, digest(request.payload)) if request.operation in PLUGIN_ENVIRONMENTS else None)
        preview_token = _DESIGN_PREVIEW_READER.set(
            (self, actor) if not _control_only and request.operation in {READ_EVENTS, READ_SESSION_HISTORY} else None)
        try:
            if request.host_version is not None and self._plugins is not None:
                self._plugins.note_host_version(request.host_version)
            # Read-only diagnostics and receipts must not finish a durable deletion on cold start.
            if (not _control_only and (phase is None or phase.kind != "check")
                    and request.operation not in {SCHEDULE_POLL, DESIGN_SETTINGS_SAVE}
                    and request.operation not in _READ_ONLY_NATIVE_OPERATIONS
                    and not self._native_cleanup_scanned):
                with self._cleanup_guard:
                    if not self._native_cleanup_scanned:
                        self.recover_cleanup()
                        # Remaining intents can be retried by their exact mutation or a later cold start.
                        self._native_cleanup_scanned = True
            requirements = (self._plugins.native_requirements(None, self._plugin_channel_catalog, self._plugin_component_request,
                    self._plugin_sequence_mcp_current, self._plugin_sequence_resource_current)
                if request.operation.startswith("conversation.framework.plugin.") and self._plugins is not None
                else nullcontext())
            with requirements:
                yield request
        finally:
            _DESIGN_PREVIEW_READER.reset(preview_token)
            self._project_plugin_coordinator.reset(coordinator_token)
            self._project_plugin_phase.reset(phase_token)
            self._native_generic_create.reset(generic_create_token)
            self._plugin_environment_request.reset(env_token)
            self._project_plugin_projection.reset(projection_token)
            self._project_plugin_context.reset(project_plugin_token)
            self._local_approval_resolver.reset(approval_token)
            self._native_context.reset(token)

    def _authorize_native_project_plugin(self, actor, action, request_sha):
        proof = self._project_plugin_context.get()
        return proof is not None and proof[0] is actor and proof[1:] == (action, request_sha)

    def _project_plugin_coordinator_identity(self, *, include_epoch):
        values = self._native_identity if include_epoch else self._native_identity[:3]
        return digest(["project.plugin.native.v1", *values])

    def _native_project_plugin_coordinator_available(self):
        return self._project_plugin_coordinator.get()

    def _schedule_poll_current(self, request_id, cancelled):
        return (not cancelled() and self._schedule_native_check(request_id, SCHEDULE_AUTHORIZE)
                and not cancelled())

    def _poll_schedules(self, *, fresh, cancelled, select_host, runtime_current):
        actor = self._actor()

        def effect_current():
            # Unlike admission, effect authorization can run after the poll
            # replies. Never use the request's Cancel event as turn cancellation.
            with self._native_lock:
                if self._native_actor is not actor:
                    return False
            return self._schedule_native_check(SCHEDULE_EFFECT_ROUTE, SCHEDULE_EFFECT_CURRENT)

        return self._schedule_dispatch.poll(fresh=fresh, cancelled=cancelled, effect_current=effect_current,
                                            select_host=select_host, runtime_current=runtime_current)

    def _schedule_native_check(self, parent, operation):
        try:
            result = self._native_gateway.request(parent_request_id=parent, operation=operation, payload={},
                                                  timeout_seconds=2.0)
            return type(result) is dict and result.keys() == {"current"} and result["current"] is True
        except SidecarHostGatewayError:
            return False

    def _native_request(self, action: str, payload: dict, *, timeout=30.0):
        actor = self._request_actor()
        if actor is None:
            raise FrameworkError("native_identity_required")
        with self._native_lock:
            owner, subject, workspace, epoch = self._native_identity
        route = NATIVE_ROUTE
        if action in PROJECT_ARCHIVE_DIALOG_ACTIONS:
            route = PROJECT_ARCHIVE_DIALOG_ROUTE
        elif action in NATIVE_DIALOG_ACTIONS:
            route = NATIVE_DIALOG_ROUTE
        elif action == DESIGN_VIDEO_PICKER or (
                action == "attachment.select" and "request_id" not in payload and "shortcut_ref" not in payload):
            route = ATTACHMENT_PICKER_ROUTE
        return self._native_gateway.request(
            parent_request_id=route,
            operation=NATIVE_CALLBACK,
            payload={"owner_person_id": owner, "subject_id": subject,
                     "workspace_id": workspace, "identity_epoch": epoch,
                     "action": action, "payload": payload}, timeout_seconds=timeout,
        )

    def _select_directory(self):
        result = self._native_request("directory.select", {}, timeout=90.0)
        if type(result) is not dict or set(result) != {"path"}:
            raise FrameworkError("directory_selection_invalid")
        path = result["path"]
        if path is None:
            return None
        if type(path) is not str or not path or not Path(path).is_absolute():
            raise FrameworkError("directory_selection_invalid")
        return Path(path)

    def _select_plugin_directory(self):
        result = self._native_request("plugin.select-directory", {}, timeout=90.0)
        if type(result) is not dict or result.keys() != {"path"}:
            raise FrameworkError("plugin_directory_selection_invalid")
        path = result["path"]
        if path is None:
            return None
        if type(path) is not str or not path or not Path(path).is_absolute():
            raise FrameworkError("plugin_directory_selection_invalid")
        return Path(path)

    def _confirm_plugin_upgrade(self, details):
        result = self._native_request("plugin.upgrade.confirm", details, timeout=60.0)
        if type(result) is not dict or result.keys() != {"approved"} or type(result["approved"]) is not bool:
            raise FrameworkError("plugin_upgrade_confirmation_failed")
        return result["approved"]

    def _plugin_channel_catalog(self):
        result = self._native_request("plugin.channel-catalog", {}, timeout=1.0)
        catalog = _PluginChannelCatalog.model_validate(result)
        if len(catalog.channels) > 128:
            raise FrameworkError("plugin_dependency_channel_owner_unavailable")
        return catalog.identity_epoch, catalog.worker_generation, catalog.generation, catalog.channels

    def _plugin_component_request(self, operation: str, payload: dict):
        if operation not in {"catalog", "open", "check", "close", "task-current", "task-admitted-current", "observe"}:
            raise FrameworkError("plugin_component_adapter_unavailable")
        try:
            return self._native_request(f"plugin.component-{operation}", payload,
                                        timeout=0.4 if operation == "observe" else 2.0)
        except SidecarHostGatewayError as error:
            if operation == "open" and error.code == "inspiration.instance_unavailable":
                raise FrameworkError("plugin_component_instance_unavailable") from error
            raise FrameworkError("plugin_component_adapter_unavailable") from error

    def _plugin_sequence_mcp_current(self, package_id, version, resource_sha256):
        preference = self.sequence_preference()
        if not preference["enabled"]:
            return None
        result = self._native_request("plugin.sequence-mcp.current", {"package_id": package_id,
            "version": version, "resource_sha256": resource_sha256}, timeout=0.85)
        if (type(result) is dict and result.keys() == {"current", "availability_revision"}
                and result["current"] is True and self.sequence_preference() == preference):
            return (result["availability_revision"], preference["revision"])
        return None

    def _plugin_sequence_resource_tools(self, actor, kind, ref_id):
        from .schedule_tools import workbench_control_resource
        from .agents import AGENT_DESCRIPTOR_REF
        from core.yichen_llm_workbench.v2.browser_service_transport import is_workbench_browser_descriptor
        from core.yichen_llm_workbench.v2.sequence_external_transport import is_sequence_chart_ref, is_sequence_tool_ref

        if actor is None or self._request_actor() is not actor or not callable(self._plugin_tool_descriptors):
            return ()
        permitted = frozenset(self._visible_refs(actor, tool=True))
        if kind == 'skill' and ref_id.startswith('user.tools.') and not {AGENT_DESCRIPTOR_REF, SKILL_READ_DESCRIPTOR_REF} <= permitted:
            return ()

        def matching(item):
            ref = item.descriptor_ref
            if kind == 'skill':
                if ref_id.startswith('user.tools.'):
                    return ref in {AGENT_DESCRIPTOR_REF, SKILL_READ_DESCRIPTOR_REF}
                if ref_id == WORKBENCH_CONTROL_GUIDE_ID:
                    return workbench_control_resource(ref) == 'guide'
                if ref_id == CHART_DESIGN_ID:
                    return is_sequence_chart_ref(ref)
                return ref_id == MEDIA_PLAN_ID and is_sequence_tool_ref(ref) and not is_sequence_chart_ref(ref)
            if ref_id == DATA_CHART_PACKAGE_ID:
                return is_sequence_chart_ref(ref)
            if ref_id == WORKBENCH_BROWSER_GROUP:
                return is_workbench_browser_descriptor(item)
            if ref_id == WORKBENCH_ENGINEERING_GROUP:
                return is_engineering_tool_ref(ref)
            return ref_id == WORKBENCH_SCHEDULE_GROUP and workbench_control_resource(ref) == 'schedule'

        return tuple(sorted((item.descriptor_ref, item.descriptor_version,
                            digest(item.model_dump(mode='json', exclude={'health', 'descriptor_sha256'})))
                            for item in self._plugin_tool_descriptors() if item.descriptor_ref in permitted and matching(item)))

    def _plugin_sequence_resource_current(self, kind, ref_id, expected_version):
        actor = self._request_actor()
        preference = self.sequence_preference()
        members = self._plugin_sequence_resource_tools(actor, kind, ref_id)
        if not members or not preference['enabled']:
            return None
        result = self._native_request('plugin.sequence-resource.current', {'kind': kind, 'ref_id': ref_id,
            'version': expected_version}, timeout=0.85)
        if (self._request_actor() is not actor or self.sequence_preference() != preference
                or self._plugin_sequence_resource_tools(actor, kind, ref_id) != members or type(result) is not dict):
            return None
        if result == {'state': 'version_mismatch'}:
            return 'version_mismatch'
        if (result.keys() != {'state', 'availability_revision', 'version', 'content_pin'} or result['state'] != 'current'
                or type(result['availability_revision']) is not int or not 0 <= result['availability_revision'] <= 2**53 - 1):
            return None
        version, content_pin = result['version'], result['content_pin']
        if version is None and content_pin is None and kind == 'tool_group' and ref_id in {WORKBENCH_ENGINEERING_GROUP, WORKBENCH_SCHEDULE_GROUP}:
            # These are native common descriptors, not a separately versioned package.
            versions = {item[1] for item in members}
            if len(versions) != 1:
                return None
            version, content_pin = str(versions.pop()), digest([list(item) for item in members])
        else:
            TypeAdapter(Version).validate_python(version, strict=True)
            if (type(content_pin) is not str or len(content_pin) != 64
                    or any(ch not in '0123456789abcdef' for ch in content_pin)):
                return None
        if expected_version not in {None, version}:
            return 'version_mismatch'
        return (version, content_pin, result['availability_revision'], preference['revision'])

    @contextmanager
    def _live_plugin_requirements(self, actor):
        # Runtime workers may borrow only the original issued actor, not a renderer scope.
        token = self._native_context.set(actor)
        try:
            if self._plugins is None:
                yield
            else:
                with self._plugins.native_requirements(None, self._plugin_channel_catalog, self._plugin_component_request,
                                                       self._plugin_sequence_mcp_current, self._plugin_sequence_resource_current):
                    yield
        finally:
            self._native_context.reset(token)

    def _plugin_turn_material(self, context, role, **admission):
        with self._live_plugin_requirements(context.actor):
            return super()._plugin_turn_material(context, role, **admission)

    def _current_plugin_turn_material(self, context, loan):
        with self._live_plugin_requirements(context.actor):
            return super()._current_plugin_turn_material(context, loan)

    def execute_plugin_skill(self, binding, skill_ref, offset):
        with self._guard:
            context = self._issued.get(binding)
        if context is None:
            raise FrameworkError('plugin_skill_unavailable')
        with self._live_plugin_requirements(context.actor):
            return super().execute_plugin_skill(binding, skill_ref, offset)

    def capture_component_task_plugin(self, link, caller, task):
        identity = tuple(link[key] for key in ("owner_person_id", "subject_id", "workspace_id", "identity_epoch"))
        with self._native_lock:
            actor = self._native_actor
            if actor is None or self._native_identity != identity or not actor.core_admin:
                raise FrameworkError("plugin_access_denied")

        def in_scope():
            return self._request_actor() is actor and self._plugins is not None

        token = self._native_context.set(actor)
        try:
            if not in_scope():
                raise FrameworkError("plugin_component_task_plan_unavailable")
            proof = self._plugin_component_request("task-current", link)
            if proof.get("current") is not True:
                raise FrameworkError("plugin_component_task_plan_unavailable")
            activation = proof.get("activation_generation")
            with self._plugins.native_requirements(None, self._plugin_channel_catalog, self._plugin_component_request,
                                                   self._plugin_sequence_mcp_current, self._plugin_sequence_resource_current):
                loan = self._plugins.admit_task_plugin_material(actor, link)
        finally:
            self._native_context.reset(token)

        def live():
            token = self._native_context.set(actor)
            try:
                if not in_scope():
                    return None
                current = self._plugin_component_request("task-admitted-current",
                    {"link": link, "activation_generation": activation}) if type(activation) is int else self._plugin_component_request("task-current", link)
                if current.get("current") is not True:
                    return None
                with self._plugins.native_requirements(None, self._plugin_channel_catalog, self._plugin_component_request,
                                                       self._plugin_sequence_mcp_current, self._plugin_sequence_resource_current):
                    return self._plugins.current_task_plugin_material(loan)
            finally:
                self._native_context.reset(token)

        original = loan.snapshot

        def emit(effect_id, phase, outcome, notices):
            token = self._native_context.set(actor)
            try:
                self._plugin_component_request("observe", {"link": link, "effect_id": effect_id,
                    "phase": phase, "outcome": outcome, "notices": notices})
            finally:
                self._native_context.reset(token)

        offer = None
        if any(hook.phase in {"after_tool", "after_turn"} for source in original.sources for hook in source.lifecycle):
            try:
                if self._task_plugin_notices.arm():
                    offer = self._task_plugin_notices.offer
            except RuntimeError:
                pass
        return TrustedTaskPluginPlan(caller, task["caller_idempotency_key"], original, live, offer, emit)

    def _select_mcp_program(self):
        result = self._native_request("plugin.mcp.select-program", {}, timeout=60.0)
        if type(result) is not dict or result.keys() != {"path"}:
            raise FrameworkError("plugin_mcp_program_invalid")
        path = result["path"]
        if path is None:
            return None
        if type(path) is not str or not path or not Path(path).is_absolute():
            raise FrameworkError("plugin_mcp_program_invalid")
        return Path(path)

    def _confirm_mcp(self, phase, details):
        result = self._native_request("plugin.mcp.confirm", {"phase": phase, **details}, timeout=60.0)
        if type(result) is not dict or result.keys() != {"approved"} or type(result["approved"]) is not bool:
            raise FrameworkError("plugin_mcp_review_unavailable")
        return result["approved"]

    def _resolve_attachment_input_source(self, actor, scope, attachment_id):
        if self._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
            raise FrameworkError("attachment_denied")
        token = self._native_context.set(actor)
        try:
            return self.attachments.input_source(actor, scope, attachment_id)
        finally:
            self._native_context.reset(token)

    def native_browser_scope(self, binding):
        return self._native_resource_scope(binding, denied="browser_scope_denied")

    def offer_engineering_browser_page(self, binding, *, turn_id, effect_id, arguments, sequence_revision, deadline_unix_ms):
        with self._guard:
            context = self._engineering._context(binding, BROWSER_PAGE_OFFER_REF, turn_id)
            if not self._browser_page_offer_allowed(context):
                raise EngineeringUnavailable("engineering_denied")
            native = self.native_browser_scope(binding)
            scope = {name: native[name] for name in ("project_id", "conversation_id", "owner_epoch")}
            remaining = deadline_unix_ms - time_ns() // 1_000_000
            if remaining <= 0:
                raise EngineeringUnavailable("engineering_cancelled")
            token = self._native_context.set(context.actor)
            try:
                result = self._native_request("browser.page.offer", {
                    **arguments, "scope": scope, "sequence_revision": sequence_revision,
                    "operation_id": digest([BROWSER_PAGE_OFFER_REF, turn_id, effect_id])[:32],
                    "deadline_unix_ms": deadline_unix_ms,
                }, timeout=(remaining + 250) / 1000)
            except SidecarHostGatewayError as error:
                if error.code == "browser_service.conversation_offer_unavailable":
                    raise EngineeringUnavailable("engineering_browser_offer_unavailable") from error
                raise FrameworkError("engineering_browser_offer_unconfirmed") from error
            finally:
                self._native_context.reset(token)
        if type(result) is dict and result.keys() == {"offer_ref", "origin"} and valid_object_id(result["offer_ref"]):
            origin = result["origin"]
            if type(origin) is str and 1 <= len(origin) <= 512 and all("!" <= char <= "~" for char in origin):
                try:
                    parsed = urlsplit(origin)
                    if (parsed.scheme in {"http", "https"} and parsed.hostname and parsed.username is None
                            and origin == f"{parsed.scheme}://{parsed.netloc}"):
                        return result
                except ValueError:
                    pass
        # An invalid response is not proof that the native owner skipped publication.
        raise FrameworkError("engineering_browser_offer_unconfirmed")

    def local_document_tools_available(self):
        with self._native_lock:
            return self._native_actor is not None and self._native_document_available

    def desktop_capture_available(self):
        with self._native_lock:
            return self._native_actor is not None and self._native_computer_use_capture_available

    def native_desktop_capture_scope(self, binding, turn_id, descriptor_ref):
        from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
        from core.yichen_llm_workbench.v2.conversation_computer_use import desktop_capture_ref

        with self._guard:
            context = self._issued.get(binding) if type(binding) is InteractiveBinding else None
            if (context is None or not self.desktop_capture_available() or not self._local_host_command_context(context)
                    or not desktop_capture_ref(descriptor_ref) or descriptor_ref not in context.tool_refs
                    or not self._tool_ref_current(context, descriptor_ref)):
                raise FrameworkError("desktop_capture_scope_denied")
            _, session = self._bound_scope(context, "send")
            agent = self._agents.owner_record(context.agent_uid)
            if (agent is None or agent.turn_id != turn_id or agent.state not in ACTIVE or agent.state is AgentState.CANCELLING
                    or session.owner_epoch != context.scope.owner_epoch):
                raise FrameworkError("desktop_capture_scope_denied")
            return self._native_resource_scope(binding, denied="desktop_capture_scope_denied")

    def native_gpt_image_scope(self, binding, turn_id, descriptor_ref):
        from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
        from core.yichen_llm_workbench.v2.conversation_gpt_image import gpt_image_ref

        with self._guard:
            context = self._issued.get(binding) if type(binding) is InteractiveBinding else None
            if (context is None or not self._local_host_command_context(context)
                    or not self._feature(context.actor, "attachment.attach") or not self._feature(context.actor, "attachment.read")
                    or not gpt_image_ref(descriptor_ref) or descriptor_ref not in context.tool_refs
                    or not self._tool_ref_current(context, descriptor_ref)):
                raise FrameworkError("gpt_image_scope_denied")
            _, session = self._bound_scope(context, "send")
            agent = self._bound_agent(context, session)
            if (session.owner_id != context.actor.subject_id or agent.turn_id != turn_id
                    or agent.state not in ACTIVE or agent.state is AgentState.CANCELLING):
                raise FrameworkError("gpt_image_scope_denied")
            return self._native_resource_scope(binding, denied="gpt_image_scope_denied")

    def native_document_scope(self, binding, turn_id, descriptor_ref):
        from core.yichen_llm_workbench.v2.local_document_transport import local_document_operation

        with self._guard:
            context = self._issued.get(binding)
            if (context is None or context.child is not None or local_document_operation(descriptor_ref) is None
                    or descriptor_ref not in context.tool_refs or not self._tool_ref_current(context, descriptor_ref)):
                raise FrameworkError("browser_document_scope_denied")
            self._engineering._assert_current(context, turn_id)
            self._engineering._allow_document(context)
            return self.native_browser_scope(binding)

    def _revoke_document_grant(self, session, grant_ref):
        self._revoke_document_grant_key((session.project_id, session.conversation_id, session.owner_epoch, grant_ref))

    def _prepare_project_directory_revocation(self, refs):
        for key in tuple(self._document_grants):
            if key[3] in refs:
                try:
                    self._revoke_document_grant_key(key)
                except FrameworkError as error:
                    # No project revision has been committed. The exact draft can be retried.
                    raise FrameworkError("project_directory_preview_busy") from error

    def _revoke_document_grant_key(self, key):
        project_id, conversation_id, owner_epoch, grant_ref = key
        if self._document_grants.get(key, 0) <= monotonic():
            self._document_grants.pop(key, None)
            return
        try:
            result = self._native_request("browser.document.revoke", {"scope": {
                "project_id": project_id, "conversation_id": conversation_id,
                "owner_epoch": owner_epoch,
            }, "grant_ref": grant_ref}, timeout=5.0)
        except SidecarHostGatewayError as error:
            raise FrameworkError("browser_document_revoke_unconfirmed") from error
        if result != {"revoked": True}:
            raise FrameworkError("browser_document_revoke_unconfirmed")
        self._document_grants.pop(key, None)

    def offer_engineering_document(self, binding, *, turn_id, effect_id, grant_ref, capture, commit_guard):
        with self._guard:
            context = self._issued.get(binding)
            if context is None or context.child is not None:
                raise EngineeringUnavailable("engineering_denied")
            actor = context.actor
            native = self.native_browser_scope(binding)
        scope = {name: native[name] for name in ("project_id", "conversation_id", "owner_epoch")}
        operation_id = digest(["local-document.v1", turn_id, effect_id])[:32]
        token = self._native_context.set(actor)
        try:
            with commit_guard():
                existing = self._native_request("browser.document.offer_receipt",
                    {"scope": scope, "operation_id": operation_id}, timeout=5.0)
            if existing != {"receipt": None}:
                if type(existing) is not dict or set(existing) != {"receipt"}:
                    raise LocalDocumentError("receipt_invalid")
                return presentation_status(existing["receipt"])
            if self._native_request("browser.document.status", {}, timeout=5.0) != {"available": True}:
                return {"status": "unavailable"}
            parts = capture()
            with commit_guard():
                now = monotonic()
                self._document_grants = {key: until for key, until in self._document_grants.items() if until > now}
                grant_key = (scope["project_id"], scope["conversation_id"], scope["owner_epoch"], grant_ref)
                if grant_key not in self._document_grants and len(self._document_grants) >= 80:
                    raise EngineeringUnavailable("engineering_document_unavailable")
                # Track a possibly published offer before dispatch. Retain only
                # the grant marker, long enough for offer + display expiration.
                self._document_grants[grant_key] = now + 430
                return presentation_status(self._native_request("browser.document.offer",
                    {"scope": scope, "operation_id": operation_id, "grant_ref": grant_ref, "source_turn_id": turn_id,
                     "top": parts[0], "resources": parts[1:]}, timeout=5.0))
        except LocalDocumentError as error:
            raise EngineeringUnavailable("engineering_document_unavailable") from error
        except SidecarHostGatewayError:
            # The host may already have published the exact intent. A retry
            # would not be evidence that the original offer was absent.
            return {"status": "unknown"}
        finally:
            self._native_context.reset(token)

    def request_additional_directory(self, binding, *, path, access, effect_id, expected_identity, is_current):
        return self._additional_directories.request(
            binding, path=path, access=access, effect_id=effect_id, expected_identity=expected_identity, is_current=is_current,
        )

    def _additional_directory_refs(self, context, *, access):
        return self._additional_directories.refs(context, access=access)

    def additional_directory_grants(self, binding, *, access):
        with self._guard:
            context = self._issued.get(binding)
            if context is None:
                raise FrameworkError("directory_access_denied")
            return self._additional_directory_refs(context, access=access)

    def native_sequence_scope(self, binding):
        return self._native_resource_scope(binding, denied="sequence_scope_denied")

    def _recover_sequence_session(self, project_id, conversation_id):
        # Compatibility hook: read_events and issue_binding recover the same
        # history locally after authorization. Never redispatch on reopen.
        return

    def _native_resource_scope(self, binding, *, denied):
        from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
        with self._guard:
            context = self._issued.get(binding) if type(binding) is InteractiveBinding else None
            if context is None:
                raise FrameworkError(denied)
            project, session = self._bound_scope(context, "send")
            with self._native_lock:
                if self._native_actor is not context.actor or self._native_identity is None:
                    raise FrameworkError("native_identity_required")
                owner, subject, workspace, epoch = self._native_identity
            return {"owner_person_id": owner, "subject_id": subject,
                    "workspace_id": workspace, "identity_epoch": epoch,
                    "project_id": project.project_id, "conversation_id": session.conversation_id,
                    "owner_epoch": session.owner_epoch}

    def publish_sequence_artifact(self, binding, descriptor_ref, proof, name, content):
        from core.yichen_llm_workbench.v2.sequence_external_transport import is_sequence_chart_ref

        def scope():
            native_scope = self.native_sequence_scope(binding)
            if not is_sequence_chart_ref(descriptor_ref) or descriptor_ref not in binding.tool_refs:
                raise FrameworkError("sequence_artifact_scope_denied")
            return native_scope

        return self._publish_owned_tool_png(binding, proof, name, content, scope=scope, error_prefix="sequence")

    def publish_gpt_image_artifact(self, binding, turn_id, descriptor_ref, proof, name, content):
        return self._publish_owned_tool_png(binding, proof, name, content, error_prefix="gpt_image",
            scope=lambda: self.native_gpt_image_scope(binding, turn_id, descriptor_ref))

    def _publish_owned_tool_png(self, binding, proof, name, content, *, scope, error_prefix):
        from core.yichen_llm_workbench.v2.contracts import canonical_sha256
        from core.yichen_llm_workbench.v2.tool_artifacts import CanonicalArtifactCommitReadback

        if (type(proof) is not CanonicalArtifactCommitReadback or proof.source_media_type != "image/png"
                or type(content) is not bytes or len(content) != proof.source_size_bytes):
            raise FrameworkError(error_prefix + "_artifact_proof_denied")
        with self._guard:
            native_scope = scope()
            context = self._issued[binding]
            agent = self._agents.owner_record(context.agent_uid)
            lane = None if context.child is None else context.agent_uid
            spans = [span for span in self._history.open_timing(context.history_id) if span["kind"] == "tool"
                     and span.get("lane_agent_uid") == lane and agent is not None and span["turn_id"] == agent.turn_id
                     and proof.attempt_ref == "attempt-" + span["tool_attempt_id"]]
            if len(spans) != 1:
                raise FrameworkError(error_prefix + "_artifact_proof_denied")
            span, = spans
        conversation_id = native_scope["conversation_id"]
        origin = GeneratedAttachmentOrigin(native_scope["project_id"], conversation_id, native_scope["owner_epoch"],
            span["turn_id"], span["turn_epoch"], span["tool_effect_id"], span["segment_id"],
            proof.attempt_ref, proof.attachment_ref, proof.proof_sha256)
        request_id = canonical_sha256([
            native_scope["project_id"], conversation_id, native_scope["owner_epoch"],
            proof.attempt_ref, proof.attachment_ref, proof.proof_sha256,
        ])[:32]

        @contextmanager
        def commit_guard():
            with self._guard:
                if scope() != native_scope:
                    raise FrameworkError(error_prefix + "_artifact_scope_denied")
                agent = self._agents.owner_record(context.agent_uid)
                if (agent is None or agent.turn_id != origin.turn_id
                        or self._history.timing_segment(context.history_id, origin.tool_timing_id) != span):
                    raise FrameworkError(error_prefix + "_artifact_proof_denied")
                self.attachment_scope(conversation_id, "attach")
                yield

        token = self._native_context.set(context.actor)
        try:
            return self.attachments.owner.publish_generated(
                conversation_id, request_id=request_id, name=name, content=content,
                sha256=proof.source_sha256, receipt_ref=proof.commit_receipt_ref, commit_guard=commit_guard, origin=origin,
            )
        finally:
            self._native_context.reset(token)

    def _attachment_deliveries(self, request):
        conversation_id = request.conversation_id
        try:
            with self._guard:
                _, scope = self.attachment_scope(conversation_id, "read")
                if scope.project_id != request.project_id:
                    raise FrameworkError("attachment_scope_denied")
                ids = tuple(dict.fromkeys(anchor.terminal_event_id for anchor in request.delivery_anchors))
                terminal = {event["event_id"]: event["payload"] for event in self._history.events_by_id(conversation_id, ids)
                            if event["kind"] == "turn.state" and event["payload"].get("state") == "completed"
                            and not event["payload"].get("code")}
            matched = {}
            for index, anchor in enumerate(request.delivery_anchors):
                event = terminal.get(anchor.terminal_event_id)
                if event is not None and (event.get("turn_id"), event.get("turn_epoch"), event.get("final_item_id")) == (
                        anchor.turn_id, anchor.turn_epoch, anchor.item_id):
                    matched[index] = (anchor.turn_id, anchor.turn_epoch)
            if not matched:
                return {"deliveries": []}
            # The attachment owner takes the host guard for permission checks.
            # Leave that guard free while reading the attachment journal.
            deliveries = self.attachments.owner.generated_for_turns(
                conversation_id, scope.project_id, scope.owner_epoch, set(matched.values()))
            with self._guard:
                _, current = self.attachment_scope(conversation_id, "read")
                if (current.project_id, current.owner_epoch) != (scope.project_id, scope.owner_epoch):
                    raise FrameworkError("attachment_scope_denied")
                timing = {}
                groups = []
                for index, turn in matched.items():
                    rows = []
                    for attachment, origin in deliveries.get(turn, ()):
                        if origin.tool_timing_id not in timing:
                            timing[origin.tool_timing_id] = self._history.timing_segment(conversation_id, origin.tool_timing_id)
                        span = timing[origin.tool_timing_id]
                        if (span is not None and span["kind"] == "tool" and "lane_agent_uid" not in span
                                and span["state"] == "completed" and span["outcome"] == "succeeded"
                                and (span["turn_id"], span["turn_epoch"], span["tool_effect_id"], "attempt-" + span["tool_attempt_id"])
                                    == (*turn, origin.tool_effect_id, origin.attempt_ref)):
                            rows.append(attachment)
                    if rows:
                        groups.append({"anchor": index, "attachments": rows})
                return {"deliveries": groups}
        except (AttachmentError, *STORAGE_FAILURES) as error:
            raise FrameworkError("attachment_unavailable") from error

    def _delete_conversation_resources(self, conversation_id):
        with self._guard:
            self.original_outputs.forget(conversation_id)
            session = self._catalog.state.sessions.get(conversation_id)
            if session is not None:
                self._design_documents.retire(conversation_id)
                self._window_notes.retire(conversation_id)
                self._session_sidebar.forget(session)
            directories = () if session is None else tuple(session.additional_directories)
            target = None if session is None else {
                "project_id": session.project_id, "conversation_id": session.conversation_id,
                "owner_epoch": session.owner_epoch,
            }
        # Child histories share their root's browser pool, not independent tabs.
        # Restart cleanup waits for native identity rather than reviving a grant
        # from a persisted path or silently abandoning an owned native page.
        if target is not None:
            result = self._native_request("browser.close_owned", target, timeout=5.0)
            if type(result) is not dict or type(result.get("closed")) is not int or result["closed"] < 0:
                raise FrameworkError("browser_cleanup_unconfirmed")
        self.attachments.owner.delete_owned(conversation_id)
        self._engineering.backups.delete_owned(conversation_id)
        for ref in directories:
            self.directory_authority.forget(ref)

    def engineering_tool_bundle(self, *, checked_at_unix_ms):
        return create_engineering_tool_bundle(checked_at_unix_ms=checked_at_unix_ms,
            execute_effect=self.execute_engineering_effect, allow_process=self._engineering.commands is not None,
            allow_host_process=self._engineering.host_commands is not None)

    def local_history_tool_bundle(self):
        return self._local_workbench_history.bundle()

    def _local_host_command_context(self, context):
        # A native owner binding also exists for scheduled and delegated turns.
        # Those callers, and managed children, do not get local-only material or effects.
        actor = context.actor
        return (actor.core_admin and self._bound_actor(actor.subject_id, actor.workspace_id) is actor
                and context.child is None and context.control_subject is None and context.control_current is None
                and context.effect_current is None and context.append_start is None)

    def _note_engineering_context(self, context):
        actor = context.actor
        session = self._catalog.state.sessions.get(context.scope.conversation_id)
        if (not actor.core_admin or self._bound_actor(actor.subject_id, actor.workspace_id) is not actor
                or session is None or session.owner_id != actor.subject_id
                or context.control_subject is not None or context.control_current is not None
                or context.effect_current is not None or context.append_start is not None):
            return False
        # A Skill is guidance, not a prerequisite for an already authorized tool.
        return True

    def _window_note_owner(self, context, session):
        return (session is not None and session.state == "open" and session.owner_id == context.actor.subject_id
                and session.project_id == context.scope.project_id and session.agent_uid == context.agent_uid
                and session.owner_epoch == context.scope.owner_epoch and self._local_host_command_context(context))

    def _window_note_write_allowed(self, context, session):
        return self._window_notes.writable and self._window_note_owner(context, session) and (
            context.scope.permission_mode != "custom" or self._workspace_permission_policy(
                context.actor.workspace_id).custom_rules.get(WINDOW_NOTE_REF, "allow") == "allow")

    def window_note_bundle(self):
        return create_window_note_bundle(checked_at_unix_ms=time_ns() // 1_000_000, save=self._save_window_note)

    def _rollout(self, context):
        from .local_history import redact_archived_foreign_reads

        with self._guard:
            snapshot = redact_archived_foreign_reads(super()._rollout(context), context.scope)
            session = self._catalog.state.sessions[context.scope.conversation_id]
            if not self._window_note_owner(context, session):
                return snapshot
            if not self._window_notes.readable(session.conversation_id):
                return replace(snapshot, window_note_state="unavailable")
            note = self._window_notes.current(session.conversation_id)
            if note is not None and (note.project_id != session.project_id
                    or note.owner_sha256 != note_owner_sha(session, context.actor.workspace_id)):
                return replace(snapshot, window_note_state="unavailable")
            text = "" if note is None else note.text
            return replace(snapshot, window_note=text, window_note_state="present" if text else "empty")

    def _save_window_note(self, proof, text, *, current):
        with self._guard:
            context = self._issued.get(proof.binding)
            if context is None:
                raise FrameworkError("window_note_denied")
            project, session = self._bound_scope(context, "send")
            agent = self._bound_agent(context, session)
            if (not self._window_note_write_allowed(context, session) or WINDOW_NOTE_REF not in context.tool_refs
                    or not self._tool_ref_current(context, WINDOW_NOTE_REF)
                    or agent.turn_id != proof.turn_id or agent.state is not AgentState.WAITING):
                raise FrameworkError("window_note_denied")
            note = note_record(proof, note_owner_sha(session, project.workspace_id), text, project=project)
            if not matching_note_dispatch(self._history, session.conversation_id, note) or current() is not True:
                raise FrameworkError("window_note_denied")
            previous = self._window_notes.current(session.conversation_id)
            if previous is not None and previous.attempt_ref == note.attempt_ref:
                if previous != note:
                    raise FrameworkError("window_note_denied")
                return previous
            # The note and exact receipt share the owner's atomic replacement.
            self._window_notes.save(session.conversation_id, note)
            return note

    def _browser_page_offer_allowed(self, context):
        if (not self._local_host_command_context(context) or BROWSER_OBSERVE_REF not in context.tool_refs
                or not self._tool_ref_current(context, BROWSER_OBSERVE_REF)):
            return False
        return (context.scope.permission_mode != "custom" or self._workspace_permission_policy(
            context.actor.workspace_id).custom_rules.get(BROWSER_OBSERVE_REF, "deny") != "deny")

    def is_private_design(self, project_id, conversation_id):
        with self._guard:
            return self._design_documents.contains(project_id, conversation_id)

    def _allow_logical_session_create(self, actor, project, request, key):
        return self._design_documents.allows_session_create(actor, project, request, key)

    def _session_allowed(self, actor, project, session, right):
        if (project.logical and (self._ordinary_session_listing.get()
                or self._bound_actor(actor.subject_id, actor.workspace_id) is not actor or actor.subject_id != session.owner_id)
                and self.is_private_design(project.project_id, session.conversation_id)):
            return False
        return super()._session_allowed(actor, project, session, right)

    def _branch_source(self, actor, source, destination_project_id):
        session = super()._branch_source(actor, source, destination_project_id)
        if self.is_private_design(session.project_id, session.conversation_id):
            raise FrameworkError("branch_denied")
        return session

    def issue_binding(self, project_id, conversation_id, *, _effect_current=None, _append_start=None,
                      _control_subject=None, _control_current=None, _beichen_cards=False):
        if ((_effect_current is not None or _append_start is not None or _control_subject is not None
                or _control_current is not None or _beichen_cards)
                and valid_object_id(project_id) and valid_object_id(conversation_id)
                and self.is_private_design(project_id, conversation_id)):
            raise FrameworkError("session_denied")
        return super().issue_binding(project_id, conversation_id, _effect_current=_effect_current, _append_start=_append_start,
            _control_subject=_control_subject, _control_current=_control_current, _beichen_cards=_beichen_cards)

    def _visible_refs(self, actor, *, tool=False):
        published = super()._visible_refs(actor, tool=tool)
        return tuple(item for item in published if item not in DESIGN_REFS) if tool else published

    def _design_ref_allowed(self, context, descriptor_ref):
        return (self._design_documents.allows(context) and not context.beichen_cards
                and (context.scope.permission_mode != "custom" or self._workspace_permission_policy(
                    context.actor.workspace_id).custom_rules.get(descriptor_ref) != "deny"))

    def _design_preview_refs(self, context):
        return tuple(ref for ref in context.tool_refs
                     if DESIGN_REFS.get(ref) in DESIGN_WRITES and self._tool_ref_current(context, ref))

    def _design_preview_reader_current(self, actor, project, session):
        reader = _DESIGN_PREVIEW_READER.get()
        return (reader is not None and reader[0] is self and reader[1] is actor and project.logical
                and project.owner_id == session.owner_id == actor.subject_id)

    def _tool_ref_current(self, context, ref):
        if ref == PUBLIC_MEDIA_REF:
            return (ref in context.tool_refs and self._public_media_tools.available(context)
                    and super()._tool_ref_current(context, ref))
        if ref in DESIGN_REFS:
            with self._guard:
                return (ref in context.tool_refs and ref in super()._visible_refs(context.actor, tool=True)
                        and self._design_ref_allowed(context, ref))
        return super()._tool_ref_current(context, ref)

    def design_tool_bundle(self):
        return create_design_tool_bundle(checked_at_unix_ms=time_ns() // 1_000_000, execute=self._execute_design_tool)

    def public_media_tool_bundle(self):
        return create_public_media_bundle(self._public_media_tools, checked_at_unix_ms=time_ns() // 1_000_000)

    def _read_design_template(self, binding):
        with self._guard:
            context = self._issued.get(binding)
            if context is None or not self._design_documents.allows(context):
                raise FrameworkError("design_denied")
            return self._design_documents.selected_template_prompt(context.actor)

    def _execute_design_tool(self, binding, action, arguments, *, turn_id, turn_epoch, operation_id, fresh):
        with self._guard:
            context = self._issued.get(binding)
            if context is None or self._history.unsettled_turn_epoch(context.history_id, turn_id) != turn_epoch:
                raise FrameworkError("design_denied")
            descriptor_ref = next(item for item, name in DESIGN_REFS.items() if name == action)
            if not self._tool_ref_current(context, descriptor_ref):
                raise FrameworkError("design_denied")
            return self._design_documents.execute(binding, action, arguments, turn_id=turn_id,
                                                  operation_id=operation_id, fresh=fresh)

    def _new_binding(self, context):
        from core.shared.official_cli_wire import CLI_MODEL_REFS
        from core.yichen_llm_workbench.v2.conversation_computer_use import desktop_capture_ref
        from core.yichen_llm_workbench.v2.conversation_gpt_image import gpt_image_ref
        from .local_history import local_history_ref

        if not DESIGN_REFS.keys().isdisjoint(context.tool_refs):
            context = replace(context, tool_refs=tuple(item for item in context.tool_refs if item not in DESIGN_REFS))
        local_owner = self._local_host_command_context(context)
        own_conversation = False
        private_design = False
        if local_owner:
            session = self._catalog.state.sessions.get(context.scope.conversation_id)
            project = self._catalog.state.projects.get(context.scope.project_id)
            if (session is not None and project is not None and session.owner_id == context.actor.subject_id
                    and self._session_allowed(context.actor, project, session, "send")):
                own_conversation = True
                if self.is_private_design(project.project_id, session.conversation_id):
                    private_design = True
                    design_refs = tuple(item for item in super()._visible_refs(context.actor, tool=True)
                                        if item in DESIGN_REFS and self._design_ref_allowed(context, item))
                    context = replace(context, tool_refs=(*context.tool_refs, *design_refs))
                else:
                    context = replace(context, model_refs=(*context.model_refs, *CLI_MODEL_REFS))
        if not local_owner and local_history_ref() in context.tool_refs:
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if ref != local_history_ref()))
        if PUBLIC_MEDIA_REF in context.tool_refs and (not own_conversation or not self._public_media_tools.available(context)):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if ref != PUBLIC_MEDIA_REF))
        if any(desktop_capture_ref(ref) for ref in context.tool_refs) and (not local_owner or not self.desktop_capture_available()):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if not desktop_capture_ref(ref)))
        if (any(gpt_image_ref(ref) for ref in context.tool_refs) and (not own_conversation
                or not self._feature(context.actor, "attachment.attach") or not self._feature(context.actor, "attachment.read"))):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if not gpt_image_ref(ref)))
        if (not NOTE_ENGINEERING_OPERATIONS.keys().isdisjoint(context.tool_refs)
                and not self._note_engineering_context(context)):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs
                                                       if ref not in NOTE_ENGINEERING_OPERATIONS))
        elif context.child is not None:
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs
                                                       if NOTE_ENGINEERING_OPERATIONS.get(ref) != "set_default"))
        if not local_owner and not CONTROL_REFS.keys().isdisjoint(context.tool_refs):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if ref not in CONTROL_REFS))
        if WINDOW_NOTE_REF in context.tool_refs and not self._window_note_write_allowed(
                context, self._catalog.state.sessions.get(context.scope.conversation_id)):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if ref != WINDOW_NOTE_REF))
        if (RUN_UNSANDBOXED_COMMAND_REF in context.tool_refs
                and (self._engineering.host_commands is None or context.scope.directory_grant_ref is None
                     or not local_owner)):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if ref != RUN_UNSANDBOXED_COMMAND_REF))
        if BROWSER_PAGE_OFFER_REF in context.tool_refs and not self._browser_page_offer_allowed(context):
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if ref != BROWSER_PAGE_OFFER_REF))
        if AGENT_DESCRIPTOR_REF in context.tool_refs and not self._child_model_notes.enabled():
            context = replace(context, tool_refs=tuple(ref for ref in context.tool_refs if ref != AGENT_DESCRIPTOR_REF))
        return super()._new_binding(context,
            read_child_model_notes=self._child_model_notes.prompt_snapshot if local_owner else None,
            read_compaction_retain_percent=self._compaction_preference.retain_percent,
            read_interactive_limits=self._compaction_preference.runtime_limits,
            read_design_template=self._read_design_template if private_design else None)

    def execute_agent_effect(self, binding, turn_id, effect_id, arguments, *, launch):
        # A turn admitted before the switch changed may still hold the tool declaration.
        if not self._child_model_notes.enabled():
            raise FrameworkError("agent_disabled")
        return super().execute_agent_effect(binding, turn_id, effect_id, arguments, launch=launch)

    def _transition(self, context, turn_id, state):
        super()._transition(context, turn_id, state)
        with self._guard:
            if state in _SETTLED_STATES or state == "cancelling":
                self._sequence_skill_offers.pop(turn_id, None)
                self._shared_mcp.release_disclosure(turn_id)
            self._session_sidebar.transition(context, turn_id, state)
            if state in _SETTLED_STATES and self._host_command_steers.get(context.agent_uid) == turn_id:
                self._host_command_steers.pop(context.agent_uid)

    def _host_command_steering_clear(self, context):
        fenced = self._host_command_steers.get(context.agent_uid)
        if context.scope.permission_mode not in {"full", "auto_review"} or fenced is None:
            return True
        agent = self._agents.owner_record(context.agent_uid)
        return agent is not None and agent.turn_id != fenced

    def _fence_delegated_steer(self, context, turn_id) -> bool:
        fenced = super()._fence_delegated_steer(context, turn_id)
        if (fenced and self._engineering.host_commands is not None
                and (context.control_subject is not None or context.control_current is not None)):
            self._host_command_steers[context.agent_uid] = turn_id
        return fenced

    def _authorize_tool(self, context, ref, arguments, *, model_explanation=None, review_inputs=None):
        authorize_exactly = super()._authorize_tool

        def exact():
            return authorize_exactly(context, ref, arguments, model_explanation=model_explanation, review_inputs=review_inputs)

        decision = self._public_web_consent.authorize(context, ref, arguments, exact) if ref in WEB_OPERATIONS else exact()
        if ref == RUN_UNSANDBOXED_COMMAND_REF and decision is True:
            capture_host_command_authorization(context, arguments, "allow")
        return decision

    def _pending_inactive_status(self, pending):
        status = super()._pending_inactive_status(pending)
        if status is not None:
            return status
        if self._public_web_consent.pending_is_stale(pending):
            return "invalidated"
        if self._public_media_tools.needs_local_decision(pending):
            current = self._public_media_tools.policy(pending.context, pending.original_arguments)
            if current.effect_revision != pending.original_policy.effect_revision:
                return "invalidated"
        return None

    def _settle_explicit_approval_locked(self, pending, decision, *, approval_feedback, denial_feedback,
                                         fresh=None, beichen_operation_id=None):
        local_human = (beichen_operation_id is None and fresh is None
                       and self._local_approval_resolver.get() is pending.context.actor)
        if self._public_media_tools.needs_local_decision(pending) and not local_human:
            raise FrameworkError("approval_denied")
        result = super()._settle_explicit_approval_locked(pending, decision, approval_feedback=approval_feedback,
            denial_feedback=denial_feedback, fresh=fresh, beichen_operation_id=beichen_operation_id)
        if local_human:
            self._public_web_consent.local_decision(pending)
        return result

    def _mutate(self, actor, operation, request, key, request_sha, *, session_grants=None):
        prior = (self._catalog.state.sessions.get(request.conversation_id)
                 if operation == "session.policy.update" else None)
        result = super()._mutate(actor, operation, request, key, request_sha, session_grants=session_grants)
        if prior is not None and prior.permission_mode != request.permission_mode:
            self._public_web_consent.revoke(prior.project_id, prior.conversation_id)
        return result

    def _invalidate_stale_approvals(self, project_id, conversation_id):
        if project_id is not None:
            with self._guard:
                self._public_web_consent.revoke(project_id, conversation_id)
        return super()._invalidate_stale_approvals(project_id, conversation_id)

    def _consume_approval(self, pending, arguments, *, after_feedback=False):
        consumed = super()._consume_approval(pending, arguments, after_feedback=after_feedback)
        if consumed:
            from .local_history import capture_history_approval

            capture_history_approval(pending, arguments)
        if (consumed and pending.review.ref == RUN_UNSANDBOXED_COMMAND_REF
                and (pending.mode == "auto_review" or (pending.mode == "user_approval"
                    and pending.model_ref is None and pending.review_escalation is None))):
            capture_host_command_authorization(pending.context, arguments, pending.mode, deadline=pending.deadline)
        if consumed and pending.review.ref == BROWSER_PAGE_OFFER_REF:
            capture_browser_offer_approval(pending.context, arguments, pending.mode, deadline=pending.deadline,
                expires_at_unix_ms=pending.expires_at_unix_ms)
        if consumed and pending.review.ref == PUBLIC_MEDIA_REF:
            capture_public_media_approval(pending, arguments)
        return consumed

    def execute_engineering_effect(self, binding, **effect):
        return self._engineering.execute(binding, **effect)

    def _runtime_event(self, context, event_id, kind, payload, *, allow_queue_promotion=False):
        if type(payload) is dict and PRIVATE_CITATIONS in payload:
            raise FrameworkError("event_invalid")
        plugin_context = (self._live_plugin_requirements(context.actor)
                          if isinstance(payload, dict) and "plugin_notices" in payload else nullcontext())
        with plugin_context, self._guard:
            outputs = self.original_outputs
            if kind == "turn.state" and type(payload) is dict and payload.get("state") == "completed" and valid_object_id(event_id):
                outputs.prepare_final(context, event_id, payload)
                record = self._citations.final_record(context, payload)
                if record is not None:
                    payload = {**payload, PRIVATE_CITATIONS: record}
            sequence = super()._runtime_event(context, event_id, kind, payload, allow_queue_promotion=allow_queue_promotion)
            outputs.observe(context, sequence, kind, payload)
            return sequence

    def _read_event_fields(self, actor, session, event, *, can_approve):
        payload = event["payload"]
        if PRIVATE_CITATIONS in payload:
            event = {**event, "payload": {key: value for key, value in payload.items() if key != PRIVATE_CITATIONS}}
        return super()._read_event_fields(actor, session, event, can_approve=can_approve)

    def engineering_sequence_visibility(self, binding):
        from core.yichen_llm_workbench.v2.browser_service_transport import SidecarBrowserServiceTransport

        if not self.validate_binding(binding):
            return None
        transport = SidecarBrowserServiceTransport(self._native_gateway, interactive_scope=self.native_browser_scope)
        return transport.sequence_visibility(binding, engineering=True)

    def observe_engineering_sequence(self, binding, fact):
        from core.yichen_llm_workbench.v2.browser_service_transport import SidecarBrowserServiceTransport

        transport = SidecarBrowserServiceTransport(self._native_gateway, interactive_scope=self.native_browser_scope)
        transport.observe_engineering(binding, fact)

    def observe_workbench_control_sequence(self, binding, fact):
        from core.yichen_llm_workbench.v2.browser_service_transport import SidecarBrowserServiceTransport

        transport = SidecarBrowserServiceTransport(self._native_gateway, interactive_scope=self.native_browser_scope)
        transport.observe_workbench_control(binding, fact)

    def _tool_policy(self, context, ref, arguments):
        if ref in WEB_OPERATIONS:
            policy, action_sha = super()._tool_policy(context, ref, arguments)
            return self._public_web_consent.preview(context, ref, policy), action_sha

        from core.yichen_llm_workbench.v2.conversation_computer_use import desktop_capture_ref
        from core.yichen_llm_workbench.v2.conversation_gpt_image import gpt_image_ref
        from .local_history import capture_history_plan, local_history_ref
        from .sequence_effect_lease import MCP_DESCRIPTOR_REF
        from .sequence_edits import sequence_edit_action
        from .tools import PLUGIN_SKILL_DESCRIPTOR_REF
        from .schedule_tools import workbench_control_action

        if ref == local_history_ref():
            capture = [context, None]
            marker = self._local_history_context.set(capture)
            try:
                policy, action_sha = super()._tool_policy(context, ref, arguments)
                if capture[1] is not None:
                    capture_history_plan(context, ref, arguments, capture[1])
                return policy, action_sha
            finally:
                self._local_history_context.reset(marker)
        if desktop_capture_ref(ref) and (not self.desktop_capture_available() or not self._local_host_command_context(context)):
            return ToolCapability("denied"), ""
        if gpt_image_ref(ref) and (not self._local_host_command_context(context)
                or not self._feature(context.actor, "attachment.attach") or not self._feature(context.actor, "attachment.read")):
            return ToolCapability("denied"), ""
        if ref == WINDOW_NOTE_REF:
            try:
                window_note_argument(arguments)
            except ValueError:
                return ToolCapability("denied"), ""
            with self._guard:
                if not self._window_note_write_allowed(context, self._catalog.state.sessions.get(context.scope.conversation_id)):
                    return ToolCapability("denied"), ""
            return ToolCapability("covered", custom="allow", effect_revision=WINDOW_NOTE_REF), digest([
                "tool", ref, arguments, context.actor.subject_id, context.scope.project_id,
                context.scope.conversation_id, context.agent_uid, context.agent_owner_epoch])

        edit = sequence_edit_action(ref)
        if edit is not None:
            if context.child is not None or context.control_subject is not None or context.control_current is not None:
                return ToolCapability("denied"), ""
            if edit == "apply":
                with self._guard:
                    binding = next((value for value, issued in self._issued.items() if issued is context), None)
                if (binding is None or self.execute_sequence_edit(binding, "authorize", arguments,
                        current=lambda: self.validate_binding(binding)) != {"state": "authorized"}):
                    return ToolCapability("denied"), ""
        if ref == PLUGIN_SKILL_DESCRIPTOR_REF:
            with self._live_plugin_requirements(context.actor):
                return super()._tool_policy(context, ref, arguments)

        action = workbench_control_action(ref)
        if action is not None:
            if context.child is not None or (ref in CONTROL_REFS and not self._local_host_command_context(context)):
                return ToolCapability('denied'), ''
            return super()._tool_policy(context, ref, arguments)

        if ref == SKILL_MATERIAL_DESCRIPTOR_REF:
            from core.yichen_llm_workbench.v2.sequence_skill_transport import interactive_skill_args

            try:
                skill_ref, path, line = interactive_skill_args(arguments)
                with self._guard:
                    turn_id = self._agent_effects._active(context).turn_id
                    _, row, selection = self._disclosed_sequence_skill_locked(context, turn_id, skill_ref, ref)
                    custom = self._sequence_skill_material_rule(context)
                if not self.sequence_preference()["enabled"]:
                    return ToolCapability("denied"), ""
            except (OSError, RuntimeError, ValueError):
                return ToolCapability("denied"), ""
            return self._review_risk_policy(context, ToolCapability("covered",
                preview={"operation": "sequence_skill_material", "skill_ref": skill_ref,
                         **({"path": path, "start_line": line} if path is not None else {})},
                custom=custom, effect_revision=digest([selection.pin.model_dump(mode="json"), selection.revision]),
                review_risk="low", review_risk_reason="installed_content_read"),
                digest([ref, row.scope, turn_id, skill_ref, path, line, context.agent_uid, context.agent_owner_epoch]))

        if ref == SKILL_READ_DESCRIPTOR_REF:
            from core.yichen_llm_workbench.v2.sequence_skill_transport import skill_resource_args

            try:
                path, line = skill_resource_args(arguments)
                selection = context.child.skill_offer if context.child is not None else None
                if selection is None or not self.sequence_preference()["enabled"]:
                    return ToolCapability("denied"), ""
            except (RuntimeError, ValueError):
                return ToolCapability("denied"), ""
            # This exact package member has its own bounded owner fence. It
            # cannot use this selection as a file grant.
            return self._review_risk_policy(context, ToolCapability("covered",
                preview={"operation": "sequence_skill_resource", "path": path, "start_line": line},
                custom="allow", effect_revision=selection.pin.content_pin, review_risk="low",
                review_risk_reason="installed_content_read"), digest(
                [ref, path, line, context.agent_uid, context.agent_owner_epoch, selection.pin.content_pin]))

        if ref == MCP_DESCRIPTOR_REF:
            # Only an issued conversation binding may obtain the live native
            # path. One exact original action and policy stamp, no second prompt.
            with self._guard:
                matches = [binding for binding, issued in self._issued.items() if issued is context]
                agent = self._agents.owner_record(context.agent_uid)
                if len(matches) != 1 or agent is None or agent.turn_id is None:
                    return ToolCapability("denied"), ""
                binding, turn_id = matches[0], agent.turn_id
                scope = self.native_sequence_scope(binding)
            self._checked_arguments(arguments)
            policy = self._shared_mcp.policy(binding, turn_id, scope, arguments)
            self._validate_tool_policy(policy)
            if policy.disposition != "denied":
                policy = replace(policy, review_risk="high", review_risk_reason="external_mcp_call")
                if context.scope.permission_mode == "custom":
                    with self._guard:
                        custom = self._workspace_permission_policy(context.actor.workspace_id).custom_rules.get(ref)
                    if custom is not None:
                        policy = replace(policy, custom=custom)
            return self._review_risk_policy(context, policy, digest(
                ["tool", ref, arguments, context.actor.subject_id, context.scope.project_id,
                 context.scope.conversation_id, context.agent_uid, context.agent_owner_epoch]))
        if not is_engineering_tool_ref(ref):
            return super()._tool_policy(context, ref, arguments)
        capture = [context, None]
        marker = self._engineering_context.set(capture)
        try:
            policy, action_sha = super()._tool_policy(context, ref, arguments)
            mode = self._tool_approval_mode(context.scope.permission_mode, policy, context=context)
            if capture[1] is not None and mode != "deny":
                capture_engineering_plan(context, ref, arguments, capture[1], mode,
                                         approval_revision=self._effect_approval_revision(policy),
                                         risk_revision=policy.review_risk_revision)
            return policy, action_sha
        finally:
            self._engineering_context.reset(marker)

    def _owner_tool_policy(self, context, ref, arguments):
        if ref == PUBLIC_MEDIA_REF:
            self._checked_arguments(arguments)
            return self._public_media_tools.policy(context, arguments), digest([
                "tool", ref, arguments, context.actor.subject_id,
                context.scope.project_id, context.scope.conversation_id, context.agent_uid, context.agent_owner_epoch,
            ])
        action = DESIGN_REFS.get(ref)
        if action is None:
            return super()._owner_tool_policy(context, ref, arguments)
        try:
            self._checked_arguments(arguments)
            values = design_tool_arguments(action, arguments)
        except FrameworkError:
            return ToolCapability("denied"), ""
        if not self._tool_ref_current(context, ref):
            return ToolCapability("denied"), ""
        writes = action in DESIGN_WRITES
        preview = {"operation": "design." + action}
        preview.update({key: getattr(values, key) for key in ("file_id", "format", "title", "expected_revision",
                        "start_page", "delete_count", "page_count") if hasattr(values, key)})
        if writes:
            preview["pages_submitted"] = len(values.pages)
        # The owner has opened this exact private design for editing. The normal
        # risk/review policy still applies; page batches add no mandatory gate.
        return (ToolCapability("covered", preview=preview, custom="allow", effect_revision=ref,
                               review_risk="medium" if writes else "low", review_risk_reason="own_design_document"),
                digest(["tool", ref, arguments, context.actor.subject_id, context.scope.project_id,
                        context.scope.conversation_id, context.agent_uid, context.agent_owner_epoch]))

    def _effect_policy(self, actor, scope, descriptor, arguments):
        from core.shared.sequence_edit_wire import EDIT_ARGUMENT_MODELS
        from core.yichen_llm_workbench.v2.browser_service_transport import conversation_browser_policy
        from core.yichen_llm_workbench.v2.conversation_computer_use import desktop_capture_policy
        from core.yichen_llm_workbench.v2.conversation_gpt_image import gpt_image_policy, gpt_image_ref
        from core.yichen_llm_workbench.v2.local_document_transport import local_document_policy
        from core.yichen_llm_workbench.v2.sequence_external_transport import is_sequence_tool_ref, sequence_policy
        from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF
        from core.yichen_llm_workbench.web_policy import WebPolicyError, normalize_public_url
        from .schedule_tools import READS, workbench_control_action
        from .schedule_control import TIMER_MODELS
        from .schedule_models import WorkbenchScheduleSource
        from .sequence_edits import sequence_edit_action
        from .local_history import local_history_ref

        if descriptor == local_history_ref():
            capture = self._local_history_context.get()
            if capture is None or capture[0].actor is not actor or capture[0].scope != scope:
                return ToolCapability("denied")
            policy, capture[1] = self._local_workbench_history.policy(capture[0], arguments)
            return policy
        edit = sequence_edit_action(descriptor)
        if edit is not None:
            try:
                if not self.sequence_preference()["enabled"]:
                    return ToolCapability("denied")
                specific = EDIT_ARGUMENT_MODELS[edit].model_validate(arguments)
            except (RuntimeError, ValueError, TypeError):
                return ToolCapability("denied")
            preview = {"operation": f"sequence_edit_{edit}",
                       **specific.model_dump(exclude={"material_text", "skill_materials", "protocol_graph"})}
            if edit == "apply":
                return ToolCapability("approvable", preview=preview, custom="user_approval", effect_revision=descriptor,
                    requires_human_approval=scope.permission_mode != "full", review_risk="high",
                    review_risk_reason="sequence_definition_edit")
            read = edit in {"inspect", "receipt"}
            return ToolCapability("covered", preview=preview, custom="allow", effect_revision=descriptor,
                review_risk="low" if read else "medium",
                review_risk_reason="scoped_sequence_metadata" if read else "sequence_definition_edit")
        if descriptor in CONTROL_REFS:
            return self._workbench_conversations.policy(actor, scope, CONTROL_REFS[descriptor], arguments)
        control = workbench_control_action(descriptor)
        if control is not None:
            try:
                if control == 'guide':
                    if arguments:
                        return ToolCapability('denied')
                else:
                    request = TIMER_MODELS[control].model_validate(arguments)
                    if hasattr(request, 'definition'):
                        source = WorkbenchScheduleSource(project_id=scope.project_id, conversation_id=scope.conversation_id,
                                                         owner_epoch=scope.owner_epoch)
                        with self._guard:
                            self._schedule_control._source_scope(actor, source, request.definition)
                            self._schedule_control._preflight(actor, request.definition)
                read = control in READS
                return ToolCapability('covered' if read else 'approvable', preview={'operation': control, **arguments},
                    custom='allow' if read else 'deny', effect_revision=descriptor,
                    review_risk='low' if read else 'medium', review_risk_reason='schedule_metadata_read' if read else 'schedule_mutation')
            except (RuntimeError, ValueError):
                return ToolCapability('denied')
        browser = conversation_browser_policy(descriptor, arguments)
        if browser is not None:
            if browser.disposition == "approvable":
                return replace(browser, requires_human_approval=scope.permission_mode != "full",
                    review_risk="high", review_risk_reason="browser_network_or_external_interaction")
            if browser.disposition == "covered" and browser.preview["operation"] in {
                    "browser_service.observe", "browser_service.find", "browser_service.status"}:
                return replace(browser, review_risk="low", review_risk_reason="scoped_browser_read")
            return browser
        local_document = local_document_policy(descriptor, arguments)
        if local_document is not None:
            if local_document.disposition == "covered" and local_document.preview["operation"] == "local_document.observe":
                return replace(local_document, review_risk="low", review_risk_reason="scoped_local_document_read")
            return local_document
        desktop_capture = desktop_capture_policy(descriptor, arguments)
        if desktop_capture is not None:
            return desktop_capture if self.desktop_capture_available() else ToolCapability("denied")
        if gpt_image_ref(descriptor):
            return gpt_image_policy(arguments)
        if is_sequence_tool_ref(descriptor):
            try:
                preference = self.sequence_preference()
            except FrameworkError:
                return ToolCapability("denied")
            policy = sequence_policy(descriptor, arguments, preference=preference)
            if policy.disposition == "covered" and policy.preview.get("external_effect") == "read_plan":
                return replace(policy, review_risk="low", review_risk_reason="installed_content_read")
            return policy
        if is_engineering_tool_ref(descriptor):
            capture = self._engineering_context.get()
            if capture is None or capture[0].actor is not actor or capture[0].scope != scope:
                return ToolCapability("denied")
            policy, capture[1] = self._engineering.policy_and_plan(capture[0], descriptor, arguments)
            return policy
        if descriptor == WEB_SEARCH_DESCRIPTOR_REF:
            query = arguments.get("query") if type(arguments) is dict else None
            if type(query) is not str or not 1 <= len(query) <= 512:
                return ToolCapability("denied")
            return ToolCapability("approvable", preview={"operation": "public_search", "query": query},
                effect_revision="conversation.public-web.v1", requires_human_approval=scope.permission_mode != "full",
                review_risk="high", review_risk_reason="network_request")
        if descriptor == WEB_OPEN_DESCRIPTOR_REF:
            if type(arguments) is not dict or arguments.keys() != {"url"}:
                return ToolCapability("denied")
            try:
                _, scheme, host, port, _ = normalize_public_url(arguments["url"])
            except WebPolicyError:
                return ToolCapability("denied")
            # This does no DNS or I/O. The original web owner still pins and
            # checks every connection/redirect; approval cannot bypass it.
            return ToolCapability("approvable", preview={"operation": "public_read", "host": host,
                "scheme": scheme, "port": port}, effect_revision="conversation.public-web.v1",
                requires_human_approval=scope.permission_mode != "full", review_risk="high",
                review_risk_reason="network_request")
        # No general tool becomes authorized just because the local user owns
        # the workspace. Resource-owning adapters must provide confinement.
        if (descriptor == DATA_CHART_DESCRIPTOR_REF and type(arguments) is dict
                and arguments.get("action") == "read_guide" and arguments.keys() <= {"action", "chart_type"}
                and ("chart_type" not in arguments or (type(arguments["chart_type"]) is str
                     and 0 < len(arguments["chart_type"]) <= 80))):
            return ToolCapability("covered", preview=dict(arguments), custom="allow",
                effect_revision="conversation.data-chart.guide.v1", review_risk="low",
                review_risk_reason="bundled_static_guide")
        return ToolCapability("denied")

    def close(self):
        with ExitStack() as cleanup:
            cleanup.callback(self.directory_authority.close)
            cleanup.callback(self.presentation.close)
            if hasattr(self, "original_outputs"):
                cleanup.callback(self.original_outputs.close)
            if hasattr(self, "attachments"):
                cleanup.callback(self.attachments.close)
            cleanup.callback(super().close)
            self._task_plugin_notices.close()
            with self._native_lock:
                self._native_actor = None
                self._native_document_available = False
            with self._guard:
                self._public_web_consent.close()
                self._sequence_skill_offers.clear()
                self._shared_mcp.clear_disclosures()
            self._schedule_control.close()
