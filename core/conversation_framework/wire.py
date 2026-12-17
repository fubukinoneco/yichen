"""Strict renderer projection; no identity or filesystem credentials enter here."""

from __future__ import annotations

from typing import Annotated, Any, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, ValidationInfo, field_validator

from core.yichen_llm_workbench.v2.agent_runtime.contracts import APPROVAL_TEXT_LIMIT, ObjectId, bounded_approval_text
from core.yichen_llm_workbench.v2.plugins.catalog import MAX_SELECTED_PLUGINS
from core.yichen_llm_workbench.v2.plugins.interactive_page import MAX_SAFE_INTEGER, PageChange
from core.yichen_llm_workbench.v2.plugins.manifest import Identifier

from .contracts import PermissionMode


MAX_PROJECT_DIRECTORIES = 16


class StrictModel(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


class PageRequest(StrictModel):
    cursor: ObjectId | None = None
    limit: int = Field(default=50, ge=1, le=100)


class SessionList(PageRequest):
    project_id: ObjectId | None = None


class AgentView(PageRequest):
    project_id: ObjectId
    conversation_id: ObjectId


class Mutation(StrictModel):
    mutation_id: ObjectId


class DirectorySelect(StrictModel):
    request_id: ObjectId
    project_id: ObjectId | None = None


class Title(Mutation):
    title: str = Field(min_length=1, max_length=128)

    @field_validator("title")
    @classmethod
    def normalize_title(cls, value: str) -> str:
        value = value.strip()
        if not value or "\0" in value:
            raise ValueError("invalid title")
        value.encode("utf-8")
        return value


class ProjectCreate(Title):
    directory_selection_ref: ObjectId | None = None
    parent_project_id: ObjectId | None = None


class ProjectMutation(Mutation):
    project_id: ObjectId
    expected_revision: int = Field(ge=1)


class ProjectRename(ProjectMutation, Title):
    pass


class ProjectDirectoryUpdate(ProjectMutation):
    retain_grant_refs: list[ObjectId] = Field(max_length=MAX_PROJECT_DIRECTORIES)
    directory_selection_refs: list[ObjectId] = Field(max_length=MAX_PROJECT_DIRECTORIES)


# Private project management. These requests are deliberately not in COMMANDS.
ProjectPluginAccess = Literal["read", "read_write"]


class ProjectPluginCreate(Title):
    purpose: str = Field(min_length=1, max_length=1024)
    directory_selections: dict[ObjectId, ProjectPluginAccess] = Field(min_length=1, max_length=MAX_PROJECT_DIRECTORIES)
    directory_order: list[ObjectId] | None = Field(default=None, min_length=2, max_length=MAX_PROJECT_DIRECTORIES)

    @field_validator("purpose")
    @classmethod
    def normalize_purpose(cls, value: str) -> str:
        value = value.strip()
        if not value or "\0" in value:
            raise ValueError("invalid purpose")
        value.encode("utf-8")
        return value

    @field_validator("directory_order")
    @classmethod
    def exact_selection_order(cls, value: list[str] | None, info: ValidationInfo) -> list[str] | None:
        selections = info.data.get("directory_selections")
        if value is not None and selections is not None and (
                len(value) != len(selections) or set(value) != selections.keys()):
            raise ValueError("directory order must match the selected directories")
        return value


class ProjectPluginPrepare(ProjectMutation):
    expected_plugin_id: ObjectId | None = None
    directory_access: dict[ObjectId, ProjectPluginAccess] = Field(max_length=MAX_PROJECT_DIRECTORIES)


class ProjectPluginRelease(ProjectMutation):
    plugin_id: ObjectId


class ProjectPluginDetails(ProjectMutation):
    name: str | None = Field(default=None, max_length=128)
    purpose: str = Field(min_length=1, max_length=1024)

    @field_validator("name", "purpose")
    @classmethod
    def plain_text(cls, value: str | None, info):
        if value is None:
            return None
        value = value.strip()
        if "\0" in value or (not value and info.field_name == "purpose"):
            raise ValueError("invalid project plugin text")
        value.encode("utf-8")
        return value or None


class ProjectPluginConvert(ProjectPluginDetails):
    directory_access: dict[ObjectId, ProjectPluginAccess] = Field(min_length=1, max_length=MAX_PROJECT_DIRECTORIES)


class ProjectPluginUpdate(ProjectPluginConvert):
    plugin_id: ObjectId


class ProjectPluginMetadataUpdate(ProjectPluginDetails):
    plugin_id: ObjectId
    mode: Literal["metadata_only"]


class ProjectDelete(ProjectMutation):
    confirm_internal_only: Literal[True]


class ProjectPluginDelete(ProjectDelete):
    plugin_id: ObjectId


class ProjectPluginReceiptLookup(StrictModel):
    operation: Literal["convert", "update", "release", "delete"]
    request: dict[str, Any]


class ProjectUsage(StrictModel):
    project_id: ObjectId


class EngineeringCommandStatusRequest(StrictModel):
    pass


class SessionCreate(Title):
    project_id: ObjectId | None
    permission_mode: PermissionMode = "user_approval"


class BranchSource(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    owner_epoch: int = Field(ge=0)
    turn_id: ObjectId
    turn_epoch: ObjectId
    final_item_id: ObjectId


class SessionBranch(Mutation):
    source: BranchSource
    project_id: ObjectId | None


class SessionMutation(ProjectMutation):
    conversation_id: ObjectId


class SessionRename(SessionMutation, Title):
    pass


class SessionDelete(SessionMutation):
    expected_owner_epoch: int = Field(ge=0)


class SessionPolicy(SessionDelete):
    permission_mode: PermissionMode


Digest = Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")]


class ApprovalResolve(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId
    approval_id: ObjectId
    action_sha256: Digest
    permission_revision: Digest
    decision: Literal["approve", "deny"]
    denial_feedback: str | None = Field(default=None, max_length=APPROVAL_TEXT_LIMIT, repr=False)
    approval_feedback: str | None = Field(default=None, max_length=APPROVAL_TEXT_LIMIT, repr=False)

    @field_validator("denial_feedback", "approval_feedback")
    @classmethod
    def normalize_decision_feedback(cls, value: str | None, info: ValidationInfo) -> str | None:
        if value is None:
            return None
        expected = "approve" if info.field_name == "approval_feedback" else "deny"
        if info.data.get("decision") != expected:
            raise ValueError("feedback must match the decision")
        if not value or value.isspace() and all(ord(char) >= 32 or char in "\t\r\n" for char in value):
            return None
        text = bounded_approval_text(value)
        if text is None:
            raise ValueError("invalid decision feedback")
        return text


class PluginList(StrictModel):
    pass


class PluginImportPreview(StrictModel):
    request_id: ObjectId


class PluginMutation(Mutation):
    expected_revision: int = Field(ge=0)


class PluginImportCommit(PluginMutation):
    preview_id: ObjectId


class PluginGenericCreate(PluginMutation):
    display_name: str = Field(min_length=1, max_length=80)


class PluginUpgradeCommit(PluginMutation):
    preview_id: ObjectId
    # The installed package, not the candidate selected by the picker.
    expected_digest: Digest


class PluginEnable(PluginMutation):
    plugin_id: Identifier
    enabled: bool


class PluginRemove(PluginMutation):
    plugin_id: Identifier
    confirm_internal_only: Literal[True]


class PluginPage(StrictModel):
    plugin_id: Identifier
    expected_digest: Digest


class PluginSelectionRead(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId


class PluginInteractiveOpen(PluginPage):
    page_id: Identifier = "legacy"


class PluginInteractiveClose(StrictModel):
    instance_id: ObjectId


class PluginInteractiveUpdate(PluginInteractiveClose):
    expected_revision: int = Field(ge=0, le=MAX_SAFE_INTEGER)
    change: PageChange


class PluginInteractiveSession(PluginInteractiveClose, PluginSelectionRead):
    pass


class PluginComponentOpen(PluginInteractiveOpen):
    component_instance_id: Annotated[str, StringConstraints(pattern=r"^instance-[a-f0-9]{32}$")] | None = None


class PluginComponentCheck(PluginComponentOpen):
    projection_id: Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{48}$")]
    issue_proof: bool = False


class PluginComponentClose(StrictModel):
    projection_id: Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{48}$")]


class PluginSelectionUpdate(PluginMutation, PluginSelectionRead):
    plugin_ids: list[Identifier] = Field(max_length=MAX_SELECTED_PLUGINS)

    @field_validator("plugin_ids")
    @classmethod
    def unique_plugins(cls, value: list[str]) -> list[str]:
        if len(set(value)) != len(value):
            raise ValueError("repeated plugin")
        return value


class MutationReceiptLookup(StrictModel):
    operation: Literal["project.create", "project.rename", "project.delete", "project.directory.update", "session.create",
                       "session.branch", "session.rename", "session.delete", "session.policy.update"]
    request: dict[str, Any]


class PluginMutationReceiptLookup(StrictModel):
    operation: Literal["create.generic", "import.commit", "upgrade.commit", "enable", "remove", "selection.update"]
    request: dict[str, Any]


def parse_mutation(model: type[Mutation], payload: dict) -> Mutation:
    # Pydantic Literal[True] alone accepts 1. A lookup requires the same
    # explicit boolean consent as the original delete or remove request.
    if (issubclass(model, (ProjectDelete, PluginRemove))
            and (not isinstance(payload, dict) or payload.get("confirm_internal_only") is not True)):
        raise ValueError("invalid mutation confirmation")
    return model.model_validate(payload)


PREFIX = "conversation.framework."
PROJECT_PLUGIN_MUTATIONS = {
    "convert": ProjectPluginConvert, "update": ProjectPluginUpdate,
    "release": ProjectPluginRelease, "delete": ProjectPluginDelete,
}
PROJECT_PLUGIN_NATIVE_COMMANDS = {PREFIX + "project.plugin." + action: model for action, model in {
    "view": ProjectUsage, "create": ProjectPluginCreate, "receipt": ProjectPluginReceiptLookup, **PROJECT_PLUGIN_MUTATIONS,
}.items()}
PROJECT_DIRECTORY_UPDATE = PREFIX + "project.directory.update"
SESSION_BRANCH = PREFIX + "session.branch"
ENGINEERING_COMMAND_STATUS = PREFIX + "engineering.command.status"
NATIVE_COMMANDS = {ENGINEERING_COMMAND_STATUS: EngineeringCommandStatusRequest}
PLUGIN_GENERIC_CREATE = PREFIX + "plugin.create.generic"
MUTATION_RECEIPT = PREFIX + "mutation.receipt"
PLUGIN_MUTATION_RECEIPT = PREFIX + "plugin.mutation.receipt"
STATUS_ONLY_RECEIPTS = frozenset({MUTATION_RECEIPT, PLUGIN_MUTATION_RECEIPT})
DIRECTORY_MUTATIONS = {
    "project.create": ProjectCreate,
    "project.rename": ProjectRename,
    "project.directory.update": ProjectDirectoryUpdate,
    "project.delete": ProjectDelete,
    "session.create": SessionCreate,
    "session.branch": SessionBranch,
    "session.rename": SessionRename,
    "session.delete": SessionDelete,
    "session.policy.update": SessionPolicy,
}
PLUGIN_MUTATIONS = {
    "import.commit": PluginImportCommit,
    "upgrade.commit": PluginUpgradeCommit,
    "enable": PluginEnable,
    "remove": PluginRemove,
    "selection.update": PluginSelectionUpdate,
}
PLUGIN_COMMANDS = {PREFIX + "plugin." + suffix: model for suffix, model in {
    "list": PluginList,
    "import.preview": PluginImportPreview,
    "page": PluginPage,
    "interactive.open": PluginInteractiveOpen,
    "interactive.update": PluginInteractiveUpdate,
    "interactive.session": PluginInteractiveSession,
    "interactive.close": PluginInteractiveClose,
    "component.open": PluginComponentOpen,
    "component.check": PluginComponentCheck,
    "component.close": PluginComponentClose,
    "selection.read": PluginSelectionRead,
    "mutation.receipt": PluginMutationReceiptLookup,
    **PLUGIN_MUTATIONS,
}.items()}
COMMANDS = {PREFIX + suffix: model for suffix, model in {
    "project.directory.select": DirectorySelect,
    "project.list": PageRequest,
    "project.usage": ProjectUsage,
    "session.list": SessionList,
    "agent.view": AgentView,
    "approval.resolve": ApprovalResolve,
    "mutation.receipt": MutationReceiptLookup,
    **DIRECTORY_MUTATIONS,
}.items()} | PLUGIN_COMMANDS
FRAMEWORK_OPERATIONS = frozenset(COMMANDS) - {PROJECT_DIRECTORY_UPDATE, SESSION_BRANCH}
