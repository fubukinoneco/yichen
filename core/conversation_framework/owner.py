"""The registered host's project, session, and execution authority."""

from __future__ import annotations

import re
from collections import OrderedDict
from collections.abc import Callable
from concurrent.futures import Future, InvalidStateError
from contextlib import contextmanager
from copy import deepcopy
from dataclasses import dataclass, field, replace
from hashlib import sha256
from pathlib import Path
from threading import Condition, RLock, Timer
from time import monotonic, time_ns
from uuid import uuid4
from weakref import WeakKeyDictionary

from core.shared.sequence_mcp_wire import MCP_HISTORY_FIELD, _interactive_history_binding_valid
from core.shared.sequence_edit_wire import EDIT_HISTORY_FIELD, valid_edit_history
from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    CONTEXT_RECEIPT,
    HARD_DENIAL_REASONS,
    INTERACTIVE_RECEIPT_OPERATIONS,
    QUEUE_RECEIPT,
    InteractiveApprovalRequired,
    InteractiveBinding,
    InteractiveHardDenial,
    TurnRequest,
    valid_object_id,
)
from core.yichen_llm_workbench.v2.agent_runtime.context import valid_rollout_event
from core.yichen_llm_workbench.v2.agent_runtime.ledger import valid_ledger_event
from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event, queue_notification, validate_queue_event
from core.yichen_llm_workbench.v2.agent_runtime.timeline import (
    TIMING_EVENT, PhysicalTiming, finish_wait, queue_wait_facts, recover_timing, segment_event_id, timing_facts,
    valid_effect_timing, wait_segment,
)
from core.yichen_llm_workbench.v2.agent_runtime.window_note import WINDOW_NOTE_FENCE_FIELD, WINDOW_NOTE_RECEIPT_FIELD
from core.yichen_llm_workbench.v2.conversations.agents import (
    ACTIVE,
    AgentActor,
    AgentConflict,
    AgentDenied,
    AgentDirectory,
    AgentRecord,
    AgentState,
)
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory, HistoryError, HistoryWriteUnknown
from core.yichen_llm_workbench.v2.conversations.provider_protocol import ProviderProtocolRecords
from core.yichen_llm_workbench.v2.plugins.manifest import PluginPackageError
from core.yichen_llm_workbench.v2.prompting import AgentRole

from .agent_projection import AgentHistorySource, current_agent_outcomes, projected_agent_state, read_agent_outcomes
from .agents import DEFAULT_INTERACTIVE_CHILD_DEPTH, ChildAdmission, PersistentAgentEffects
from .additional_directories import SELECT_SCOPE_DIRECTORY
from .contracts import (
    ApprovalReview, ApprovalReviewDecision, ConversationScope, DirectoryGrant, FrameworkActor, FrameworkError,
    PermissionMode, SessionRight, ToolCapability,
)
from .permission_policy import PERMISSION_MODES, PermissionPolicy
from .plugins import PluginConversationPort
from .project_plugin_lifecycle import ProjectPluginLifecycle, ProjectPluginSkillOwner, project_plugin_management_identity
from .project_usage import ProjectUsageError, ProjectUsageStore, UsageSource, owner_scope
from .session_branch import branch_seed
from .storage import (
    STORAGE_FAILURES, CatalogStore, MutationRecord, ProjectDirectoryRecord, ProjectPluginBinding, ProjectRecord,
    SessionRecord, canonical, digest,
)
from .wire import (
    COMMANDS, DIRECTORY_MUTATIONS, MAX_PROJECT_DIRECTORIES, PLUGIN_COMMANDS, PREFIX, AgentView, ApprovalResolve, BranchSource,
    DirectorySelect, Mutation, MutationReceiptLookup, PageRequest, ProjectDirectoryUpdate, ProjectPluginPrepare,
    ProjectUsage, SessionBranch, SessionCreate, SessionList, parse_mutation,
)

_DEFAULT_PERMISSION_POLICY = PermissionPolicy()
_CURSOR_LIMIT = 256
_APPROVAL_LIMIT = 64
_APPROVAL_REJECTION_LIMIT = 256
_APPROVAL_SECONDS = 120
_HUMAN_APPROVAL_SECONDS = 30 * 60
_APPROVAL_MAX_BYTES = 64 * 1024
_APPROVAL_DENIAL_BY_STATUS = {"denied": "approval_denied", "expired": "approval_expired",
                              "invalidated": "approval_invalidated"}
_APPROVAL_LIFECYCLE_REJECTIONS = {"expired": "approval_expired", "invalidated": "approval_invalidated",
                                  "stopped": "approval_stopped"}
_LEDGER_EVENTS = frozenset({"item.started", "item.completed", "model.usage", "compaction.state", "context.state"})
_ROLLOUT_EVENTS = frozenset({"rollout.compacted", "rollout.exchange"})
_RUNTIME_EVENTS = _LEDGER_EVENTS | _ROLLOUT_EVENTS | frozenset({"turn.command", "turn.state", "message", "effect.state",
    "tool.state", "sequence.state", "queue.state"})
_SETTLED_STATES = {
    "completed": AgentState.COMPLETED, "failed": AgentState.FAILED,
    "interrupted": AgentState.INTERRUPTED, "unknown": AgentState.INTERRUPTED,
}
_ACTIVE_STATES = {
    "queued": AgentState.QUEUED, "running": AgentState.RUNNING,
    "waiting_model": AgentState.WAITING, "waiting_tool": AgentState.WAITING,
    "waiting_approval": AgentState.WAITING, "cancelling": AgentState.CANCELLING,
}


def _now() -> int:
    return time_ns() // 1_000_000


@dataclass(frozen=True, slots=True)
class _Cursor:
    actor: FrameworkActor
    generation: int
    kind: str
    project_id: str | None
    last_id: str


@dataclass(frozen=True, slots=True)
class _ApprovalSelection:
    mode: PermissionMode
    custom_revision: int | None


@dataclass(frozen=True, slots=True)
class _SteerSubmission:
    turn_id: str
    turn_epoch: str
    request_id: str
    selection: _ApprovalSelection


@dataclass(frozen=True, slots=True)
class _BindingContext:
    actor: FrameworkActor
    scope: ConversationScope
    agent_uid: str
    permission_revision: str
    model_refs: tuple[str, ...]
    tool_refs: tuple[str, ...]
    root_agent_uid: str
    agent_owner_epoch: int
    child: ChildAdmission | None = None
    effect_current: Callable[[], bool] | None = field(default=None, repr=False)
    append_start: Callable[[dict, Callable[[], int]], int] | None = field(default=None, repr=False)
    control_subject: str | None = None
    control_current: Callable[[], bool] | None = field(default=None, repr=False)
    issued_selection: _ApprovalSelection | None = None
    steered_selection: _SteerSubmission | None = None

    @property
    def history_id(self) -> str:
        return self.scope.conversation_id if self.child is None else self.agent_uid

    @property
    def approval_selection(self) -> _ApprovalSelection | None:
        return self.issued_selection if self.steered_selection is None else self.steered_selection.selection

    @property
    def approval_revision(self) -> str:
        if self.steered_selection is None:
            return self.permission_revision
        return digest(["conversation.steered-approval.v1", self.permission_revision, self.steered_selection.request_id])


@dataclass(slots=True)
class _PendingApproval:
    context: _BindingContext
    review: ApprovalReview
    mode: str
    model_ref: str | None
    expires_at_unix_ms: int
    deadline: float
    turn_id: str | None
    turn_epoch: str | None
    human_denial_event_id: str
    risk_revision: int | None = None
    decision: Future[bool] = field(default_factory=Future)
    timer: Timer | None = None
    status: str = "pending"
    review_escalation: str | None = None
    reviewer_decoder_reason: str | None = None
    reviewer_failure_reason: str | None = None
    reviewer_http_status: int | None = None
    reviewer_provider_code: str | None = None
    timing: dict | None = field(default=None, repr=False)

    @property
    def human_decision(self) -> bool:
        return self.mode == "user_approval" or self.review_escalation is not None


@dataclass(frozen=True, slots=True)
class _ApprovalResolveProof:
    actor: FrameworkActor
    owner_epoch: int
    project_id: str
    conversation_id: str
    action_sha256: str
    permission_revision: str

    @classmethod
    def issued(cls, pending: _PendingApproval) -> _ApprovalResolveProof:
        review = pending.review
        return cls(pending.context.actor, pending.context.scope.owner_epoch, review.project_id,
                   review.conversation_id, review.action_sha256, review.permission_revision)


class ConversationFramework:
    def __init__(
        self,
        root: Path,
        *,
        resolve_actor: Callable[[], FrameworkActor | None],
        model_options: Callable[[], tuple[str, ...]],
        resolve_bound_actor: Callable[[str, str], FrameworkActor | None] | None = None,
        tool_options: Callable[[], tuple[str, ...]] = lambda: (),
        policy_capability: Callable[[FrameworkActor, ConversationScope, str, dict], ToolCapability] | None = None,
        approval_model_ref: Callable[[FrameworkActor, ConversationScope], str | None] | None = None,
        review_action: Callable[[str, ApprovalReview], Future[ApprovalReviewDecision | bool]] | None = None,
        review_observed_action: Callable | None = None,
        resolve_directory_selection: Callable[[FrameworkActor, str, str], DirectoryGrant | None] | None = None,
        select_project_directory: Callable[..., dict] | None = None,
        resolve_project_selections: Callable[[FrameworkActor, str, tuple[tuple[str, str], ...],
                                              tuple[DirectoryGrant, ...], Callable[[], None]],
                                             tuple[DirectoryGrant, ...]] | None = None,
        create_internal_directory: Callable[[FrameworkActor, str], DirectoryGrant] | None = None,
        forget_directory_grant: Callable[[str], None] | None = None,
        delete_owned_attachments: Callable[[str], None] | None = None,
        resolve_attachment_input: Callable | None = None,
        maximum_interactive_child_depth: int = DEFAULT_INTERACTIVE_CHILD_DEPTH,
        plugin_data_root: Path | None = None,
        select_plugin_directory: Callable[[], Path | None] | None = None,
        authorize_project_plugin_management: Callable[[FrameworkActor, str, str], bool] | None = None,
        can_manage_project_plugin: Callable[[FrameworkActor], bool] | None = None,
        project_plugin_skill_owner: ProjectPluginSkillOwner | None = None,
    ) -> None:
        self.root = Path(root).absolute()
        self._resolve_actor = resolve_actor
        self._resolve_bound_actor = resolve_bound_actor
        self._model_options = model_options
        self._tool_options = tool_options
        self._policy_capability = policy_capability
        self._approval_model_ref = approval_model_ref
        self._review_action = review_action
        self._review_observed_action = review_observed_action
        self._resolve_directory_selection = resolve_directory_selection
        self._select_project_directory = select_project_directory
        self._resolve_project_selections = resolve_project_selections
        self._authorize_project_plugin_management = authorize_project_plugin_management
        self._project_plugin_lifecycle = ProjectPluginLifecycle(self, project_plugin_skill_owner, can_manage_project_plugin)
        self._create_internal_directory = create_internal_directory
        self._forget_directory_grant = forget_directory_grant
        self._delete_owned_attachments = delete_owned_attachments
        self._resolve_attachment_input = resolve_attachment_input
        self._guard = RLock()
        self._changes = Condition(self._guard)
        self._live_revision = 0
        self._live_items: OrderedDict[str, tuple[int, tuple[dict, ...], _BindingContext | None]] = OrderedDict()
        self._cleanup_guard = RLock()
        self._closed = False
        self._cursors: OrderedDict[str, _Cursor] = OrderedDict()
        self._agent_actors: dict[int, FrameworkActor] = {}
        self._issued: WeakKeyDictionary[InteractiveBinding, _BindingContext] = WeakKeyDictionary()
        self._steer_submissions: WeakKeyDictionary[InteractiveBinding, dict[str, _SteerSubmission]] = WeakKeyDictionary()
        self._scope_grant_steers: dict[str, str] = {}
        self._recovered: set[str] = set()
        self._unknown_history: set[str] = set()
        self._approvals: dict[str, _PendingApproval] = {}
        self._approval_rejections: OrderedDict[str, tuple[_ApprovalResolveProof, str]] = OrderedDict()
        self._children_generation = -1
        self._children: dict[str, tuple[str, ...]] = {}
        self._agent_effects = PersistentAgentEffects(self, maximum_child_depth=maximum_interactive_child_depth)
        self._plugins = None
        self._plugin_catalog_configured = plugin_data_root is not None
        self._project_usage = ProjectUsageStore(self.root / "project-usage")
        self._catalog = CatalogStore(self.root)
        from .control_drafts import WorkbenchControlDrafts
        self.control_drafts = WorkbenchControlDrafts(self)
        try:
            self._history = ConversationHistory(self.root / "history")
            try:
                self._provider_protocol = ProviderProtocolRecords(self.root / "provider_protocol")
                try:
                    self._agents = AgentDirectory(self.root / "agents", access=self._agent_access)
                except BaseException:
                    self._provider_protocol.close()
                    raise
                if plugin_data_root is not None:
                    try:
                        self._plugins = PluginConversationPort(self, plugin_data_root, select_directory=select_plugin_directory)
                    except PluginPackageError:
                        # A plugin owner failure is not a conversation/provider outage.
                        pass
            except BaseException:
                self._history.close()
                raise
        except BaseException:
            self._catalog.close()
            raise

    def _open(self) -> None:
        if self._closed:
            raise FrameworkError("source_unavailable")
        self._catalog.ensure_open()

    def _actor(self) -> FrameworkActor:
        actor = self._resolve_actor()
        if type(actor) is not FrameworkActor:
            raise FrameworkError("actor_denied")
        return actor

    @staticmethod
    def _feature(actor: FrameworkActor, feature: str) -> bool:
        return actor.core_admin or feature in actor.features

    def _workspace_permission_policy(self, workspace_id: str) -> PermissionPolicy:
        return self._catalog.state.permission_policies.get(workspace_id, _DEFAULT_PERMISSION_POLICY)

    def registered_permission_actor(self, registration, workspace_id: str) -> FrameworkActor | None:
        """Project independently authenticated registration into this workspace's current ceiling."""
        with self._guard:
            self._open()
            return self._workspace_permission_policy(workspace_id).actor_for(registration, workspace_id)

    def permission_defaults(self, actor: FrameworkActor) -> dict:
        with self._guard:
            self._open()
            allowed = [mode for mode in PERMISSION_MODES if self._permission_mode_allowed(actor, mode)]
            default = self._workspace_permission_policy(actor.workspace_id).default_mode
            return {"allowed_modes": allowed, "default_mode": default if default in allowed else "user_approval"}

    @staticmethod
    def _permission_mode_allowed(actor: FrameworkActor, mode: str) -> bool:
        return actor.core_admin or mode in actor.allowed_permission_modes

    def _project_allowed(self, actor: FrameworkActor, project: ProjectRecord, right: str) -> bool:
        return (actor.workspace_id == project.workspace_id and self._feature(actor, "project." + right)
                and (actor.core_admin or actor.subject_id == project.owner_id
                     or right in project.grants.get(actor.subject_id, ())))

    def _session_allowed(self, actor: FrameworkActor, project: ProjectRecord, session: SessionRecord, right: str) -> bool:
        return (actor.workspace_id == project.workspace_id and self._feature(actor, "session." + right)
                and (actor.core_admin or actor.subject_id == session.owner_id
                     or right in session.grants.get(actor.subject_id, ())))

    def _directory_allowed(self, actor: FrameworkActor, project: ProjectRecord) -> bool:
        # A project or conversation ACL grants metadata/interaction, not the local directory.
        return ((actor.core_admin or project.owner_id == actor.subject_id)
                and self._project_allowed(actor, project, "read"))

    def _project_directory_grants(self, actor: FrameworkActor, project: ProjectRecord) -> tuple[ProjectDirectoryRecord, ...]:
        return project.directory_grants(include_selected=actor.core_admin) if self._directory_allowed(actor, project) else ()

    def _can_set_project_directories(self, actor: FrameworkActor, project: ProjectRecord) -> bool:
        return (actor.core_admin and not project.deleting and not project.logical
                and self._directory_allowed(actor, project) and self._project_allowed(actor, project, "manage")
                and self._select_project_directory is not None and self._resolve_project_selections is not None
                and self._forget_directory_grant is not None)

    def _project(self, actor: FrameworkActor, project_id: str, right: str, *, allow_deleting: bool = False) -> ProjectRecord:
        project = self._catalog.state.projects.get(project_id)
        if (project is None or (project.deleting and not allow_deleting)
                or not self._project_allowed(actor, project, right)):
            raise FrameworkError("project_denied")
        return project

    def _session(self, actor: FrameworkActor, project_id: str, conversation_id: str, right: str) -> tuple[ProjectRecord, SessionRecord]:
        project = self._catalog.state.projects.get(project_id)
        session = self._catalog.state.sessions.get(conversation_id)
        if (project is None or project.deleting or session is None or session.project_id != project_id
                or session.state != "open" or not self._session_allowed(actor, project, session, "read")
                or not self._session_allowed(actor, project, session, right)):
            raise FrameworkError("session_denied")
        return project, session

    def _project_view(self, actor: FrameworkActor, project: ProjectRecord, *, deleted: bool = False) -> dict:
        live = not deleted and not project.deleting
        directories = self._project_directory_grants(actor, project) if live else ()
        plugin_view, plugin_capabilities = self._project_plugin_lifecycle.list_fields(actor, project, deleted=deleted)
        return {"project_id": project.project_id, "title": "" if deleted else project.title,
                "revision": project.revision, "created_at_unix_ms": project.created_at_unix_ms,
                "updated_at_unix_ms": project.updated_at_unix_ms,
                "has_directory": bool(directories),
                "directory_display_path": directories[0].display_path if directories else None,
                "directories": [item.model_dump(mode="json") for item in directories] if actor.core_admin else [],
                "parent_project_id": project.parent_project_id,
                **plugin_view,
                "capabilities": {"create_session": live and self._project_allowed(actor, project, "create_session")
                                 and self._feature(actor, "session.create"),
                                 "create_project": live and project.parent_project_id is None
                                 and self._project_allowed(actor, project, "manage")
                                 and self._feature(actor, "project.create"),
                                 "rename": live and self._project_allowed(actor, project, "manage"),
                                 "set_directories": live and self._can_set_project_directories(actor, project),
                                 "delete": live and project.project_plugin is None and project.project_plugin_pending is None
                                 and self._project_allowed(actor, project, "manage"), **plugin_capabilities}}

    def _session_view(self, actor: FrameworkActor, project: ProjectRecord, session: SessionRecord, *, deleted: bool = False) -> dict:
        manage = not deleted and self._session_allowed(actor, project, session, "manage")
        return {"session": {"authority": "workbench", "source_workspace_id": project.workspace_id,
                            "conversation_id": session.conversation_id}, "target": {"kind": "workbench"},
                "project_id": project.project_id, "logical_project": project.logical,
                "owner_epoch": session.owner_epoch, "permission_mode": session.permission_mode,
                **({"can_branch": True} if not deleted and actor.core_admin else {}),
                "title": "" if deleted else session.title, "state": "closed" if deleted else "open",
                "revision": session.revision, "created_at_unix_ms": session.created_at_unix_ms,
                "updated_at_unix_ms": session.updated_at_unix_ms,
                "capabilities": {"send": not deleted and self._session_allowed(actor, project, session, "send"),
                                 "rename": manage, "close": manage}}

    def _page(self, actor: FrameworkActor, request: PageRequest, kind: str) -> dict:
        state = self._catalog.state
        project_id = request.project_id if isinstance(request, SessionList) else None
        after = ""
        if request.cursor is not None:
            cursor = self._cursors.get(request.cursor)
            if (cursor is None or cursor.actor != actor or cursor.generation != state.generation
                    or cursor.kind != kind or cursor.project_id != project_id):
                raise FrameworkError("cursor_invalid")
            after = cursor.last_id
        rows = []
        if kind == "projects":
            for key in sorted(state.projects):
                project = state.projects[key]
                if (key > after and not project.logical and (not project.deleting or project.project_plugin_pending is not None)
                        and self._project_allowed(actor, project, "read")):
                    row = self._project_view(actor, project)
                    # A local owner can find an interrupted private withdrawal; it exposes no directories or sessions.
                    if not project.deleting or row.get("project_plugin_pending") is True:
                        rows.append((key, row))
                if len(rows) > request.limit:
                    break
        else:
            for key in sorted(state.sessions):
                session = state.sessions[key]
                project = state.projects[session.project_id]
                if (key > after and session.state == "open" and not project.deleting
                        and (project_id is None or project_id == project.project_id)
                        and self._session_allowed(actor, project, session, "read")):
                    rows.append((key, self._session_view(actor, project, session)))
                if len(rows) > request.limit:
                    break
        next_cursor = None
        if len(rows) > request.limit:
            rows.pop()
            next_cursor = uuid4().hex
            if len(self._cursors) >= _CURSOR_LIMIT:
                self._cursors.popitem(last=False)
            self._cursors[next_cursor] = _Cursor(actor, state.generation, kind, project_id, rows[-1][0])
        return {kind: [row for _, row in rows], "next_cursor": next_cursor}

    @staticmethod
    def _mutation_key(actor: FrameworkActor, mutation_id: str) -> str:
        return digest([actor.workspace_id, actor.subject_id, mutation_id])

    @staticmethod
    def _mutation_request_sha(operation: str, request: Mutation, prior: MutationRecord | None) -> str:
        data = request.model_dump(mode="json")
        if operation == "project.create" and data.get("parent_project_id") is None:
            data.pop("parent_project_id", None)
        if operation == "session.create" and "permission_mode" not in request.model_fields_set:
            # Older receipts included the default mode, even if the caller omitted it.
            if prior is None or prior.request_sha256 != digest([operation, data]):
                data.pop("permission_mode")
        return digest([operation, data])

    def _mutation_receipt(self, actor: FrameworkActor, lookup: MutationReceiptLookup) -> dict:
        if lookup.operation == "session.branch" and not actor.core_admin:
            raise FrameworkError("branch_denied")
        try:
            request = parse_mutation(DIRECTORY_MUTATIONS[lookup.operation], lookup.request)
        except ValueError as error:
            raise FrameworkError("request_invalid") from error
        prior = self._catalog.state.mutations.get(self._mutation_key(actor, request.mutation_id))
        if prior is None:
            return {"status": "unknown"}
        if prior.operation != lookup.operation or prior.request_sha256 != self._mutation_request_sha(lookup.operation, request, prior):
            raise FrameworkError("mutation_conflict")
        if prior.state != "done" or prior.response is None:
            return {"status": "unknown"}
        if prior.operation in {"project.delete", "session.delete"}:
            # The deleted entity no longer has a live ACL. Only the original
            # actor's exact durable receipt and current management ceiling apply.
            resource = "session" if prior.conversation_id is not None else "project"
            if not self._feature(actor, resource + ".manage") or not self._feature(actor, resource + ".read"):
                raise FrameworkError("mutation_denied")
        elif prior.conversation_id is not None:
            self._session(actor, prior.project_id, prior.conversation_id, "read")
        else:
            project = self._project(actor, prior.project_id, "read")
            if isinstance(request, ProjectDirectoryUpdate) and not self._can_set_project_directories(actor, project):
                raise FrameworkError("project_directory_denied")
        # Do not replay the historical response, which may contain a local path
        # or stale capabilities. Callers refresh the current scoped projection.
        return {"status": "committed", "project_id": prior.project_id, "conversation_id": prior.conversation_id}

    def _record_mutation(self, key: str, record: MutationRecord, **changes: object) -> None:
        self._catalog.commit(mutations={**self._catalog.state.mutations, key: record}, **changes)
        self._changes.notify_all()

    def _replay(self, actor: FrameworkActor, key: str, prior: MutationRecord) -> dict | str:
        if prior.operation == "session.branch" and not actor.core_admin:
            raise FrameworkError("branch_denied")
        if prior.state == "retired":
            raise FrameworkError("session_closed" if prior.conversation_id else "project_closed")
        if prior.operation in {"session.create", "session.branch"} and prior.state == "preparing":
            return self._publish_session(actor, key, prior)
        if prior.state == "deleting":
            self._check_deletion_actor(actor, prior)
            return key
        project = None
        if prior.operation in {"project.delete", "session.delete"}:
            feature = "session.manage" if prior.conversation_id else "project.manage"
            if not self._feature(actor, feature):
                raise FrameworkError("mutation_denied")
        elif prior.conversation_id is not None:
            self._session(actor, prior.project_id, prior.conversation_id,
                          "read" if prior.operation in {"session.create", "session.branch"} else "manage")
        else:
            project = self._project(actor, prior.project_id, "manage" if prior.operation == "project.rename" else "read")
        if prior.response is None:
            raise FrameworkError("mutation_result_unknown")
        result = deepcopy(prior.response)
        if project is not None:
            current = self._project_view(actor, project)
            if prior.operation == "project.directory.update":
                if not self._can_set_project_directories(actor, project):
                    raise FrameworkError("project_directory_denied")
                return {"mutation_id": result["mutation_id"], "project": current}
            # Historical title/revision are the mutation receipt; paths and
            # capabilities must not resurrect a revoked local projection.
            result["project"].update({name: current[name] for name in (
                "has_directory", "directory_display_path", "directories", "capabilities")})
            for name in ("project_plugin", "project_plugin_pending"):
                result["project"].pop(name, None)
                if name in current:
                    result["project"][name] = current[name]
        return result

    def dispatch(self, operation: str, payload: dict) -> dict:
        if operation == SELECT_SCOPE_DIRECTORY and isinstance(payload, dict) and "scope_access" in payload:
            # The registered native owner has the picker; generic owners cannot issue a scope grant.
            directories = getattr(self, "_additional_directories", None)
            if directories is None:
                raise FrameworkError("directory_access_denied")
            return directories.select_scope(payload)
        if operation in PLUGIN_COMMANDS:
            if self._plugins is None:
                raise FrameworkError("plugin_catalog_unavailable")
            return self._plugins.dispatch(operation, payload)
        model = COMMANDS.get(operation)
        if model is None:
            raise FrameworkError("operation_unsupported")
        try:
            request = parse_mutation(model, payload) if issubclass(model, Mutation) else model.model_validate(payload)
        except ValueError as error:
            raise FrameworkError("request_invalid") from error
        if isinstance(request, ApprovalResolve):
            return self._resolve_user_approval(request)
        if isinstance(request, AgentView):
            return self.agent_view(request.project_id, request.conversation_id,
                                   cursor=request.cursor, limit=request.limit)
        if isinstance(request, ProjectUsage):
            return self.project_usage(request.project_id)
        actor = self._actor()
        if isinstance(request, DirectorySelect):
            with self._guard:
                self._open()
                if not actor.core_admin or self._select_project_directory is None:
                    raise FrameworkError("directory_selection_denied")
                if request.project_id is not None:
                    self._require_project_directory_editor(actor, request.project_id)
            result = (self._select_project_directory(actor, request.request_id) if request.project_id is None else
                      self._select_project_directory(actor, request.request_id, project_id=request.project_id))
            with self._guard:
                self._open()
                if self._actor() != actor:
                    raise FrameworkError("actor_denied")
                if request.project_id is not None:
                    self._require_project_directory_editor(actor, request.project_id)
            return result
        suffix = operation.removeprefix(PREFIX)
        with self._guard:
            self._open()
            if isinstance(request, PageRequest):
                return self._page(actor, request, "projects" if suffix == "project.list" else "sessions")
            if isinstance(request, MutationReceiptLookup):
                return self._mutation_receipt(actor, request)
            if isinstance(request, ProjectDirectoryUpdate) and (not actor.core_admin or self._actor() != actor):
                raise FrameworkError("project_directory_denied")
            assert isinstance(request, Mutation)
            key = self._mutation_key(actor, request.mutation_id)
            prior = self._catalog.state.mutations.get(key)
            request_sha = self._mutation_request_sha(suffix, request, prior)
            if prior is not None:
                if prior.operation != suffix or prior.request_sha256 != request_sha:
                    raise FrameworkError("mutation_conflict")
                result = self._replay(actor, key, prior)
            else:
                result = self._mutate(actor, suffix, request, key, request_sha)
        if isinstance(request, ProjectDirectoryUpdate) and prior is None:
            self._invalidate_stale_approvals(request.project_id, None)
            parent = result["project"]["parent_project_id"]
            if parent is not None:
                self._invalidate_stale_approvals(parent, None)
        return self._finish_deletion(result) if isinstance(result, str) else result

    def _mutate(self, actor: FrameworkActor, operation: str, request, key: str, request_sha: str, *,
                session_grants: dict[str, list[SessionRight]] | None = None) -> dict | str:
        state = self._catalog.state
        now = _now()
        if operation == "project.create":
            if not self._feature(actor, "project.create") or not self._feature(actor, "project.read"):
                raise FrameworkError("project_denied")
            parent = None
            if request.parent_project_id is not None:
                parent = self._project(actor, request.parent_project_id, "manage")
                if parent.logical or parent.parent_project_id is not None:
                    raise FrameworkError("project_depth_exceeded")
                if not self._project_allowed(actor, parent, "read"):
                    raise FrameworkError("project_denied")
            project_id = digest([key, "project"])[:32]
            grant = None
            if request.directory_selection_ref is not None:
                grant = (self._resolve_directory_selection(actor, request.directory_selection_ref, project_id)
                         if self._resolve_directory_selection is not None else None)
                if type(grant) is not DirectoryGrant or not valid_object_id(grant.grant_ref):
                    raise FrameworkError("directory_selection_denied")
            elif self._create_internal_directory is not None:
                grant = self._create_internal_directory(actor, project_id)
            project = ProjectRecord(project_id=project_id, title=request.title, owner_id=actor.subject_id,
                                    workspace_id=actor.workspace_id, created_at_unix_ms=now, updated_at_unix_ms=now,
                                    directory_grant_ref=grant.grant_ref if grant else None,
                                    directory_display_path=grant.display_path if grant else None,
                                    parent_project_id=parent.project_id if parent else None)
            result = {"mutation_id": request.mutation_id, "project": self._project_view(actor, project)}
            record = MutationRecord(operation=operation, request_sha256=request_sha,
                                    project_id=project.project_id, response=result)
            projects = {**state.projects, project.project_id: project}
            if parent is not None:
                projects[parent.project_id] = parent.model_copy(update={"revision": parent.revision + 1,
                                                                        "updated_at_unix_ms": now})
            self._record_mutation(key, record, projects=projects)
            return deepcopy(result)
        if operation in {"session.create", "session.branch"}:
            if not self._feature(actor, "session.create") or not self._feature(actor, "session.read"):
                raise FrameworkError("session_denied")
            branch = isinstance(request, SessionBranch)
            conversation_id = uuid4().hex
            branch_data = None
            pending = {"mutation_id": request.mutation_id}
            if branch:
                origin = self._branch_source(actor, request.source, request.project_id)
                branch_data = self._branch_data(request.source, conversation_id)
                pending.update(branch_source=request.source.model_dump(mode="json"), branch_sha256=sha256(branch_data).hexdigest())
                suffix = "\uff08\u5206\u652f\uff09"
                title = origin.title[:128 - len(suffix)].rstrip() + suffix
                mode = "user_approval"
            else:
                title = request.title
                mode = (request.permission_mode if "permission_mode" in request.model_fields_set else
                        self.permission_defaults(actor)["default_mode"])
            if not self._permission_mode_allowed(actor, mode):
                raise FrameworkError("permission_mode_denied")
            if request.project_id is None:
                project = ProjectRecord(project_id=digest([key, "project"])[:32], title="", owner_id=actor.subject_id,
                                        workspace_id=actor.workspace_id, logical=True,
                                        created_at_unix_ms=now, updated_at_unix_ms=now)
                if self._create_internal_directory is not None:
                    grant = self._create_internal_directory(actor, project.project_id)
                    project = project.model_copy(update={"directory_grant_ref": grant.grant_ref,
                        "directory_display_path": grant.display_path})
            else:
                project = self._project(actor, request.project_id, "create_session")
                if project.logical:
                    raise FrameworkError("project_denied")
            session = SessionRecord(conversation_id=conversation_id, project_id=project.project_id, agent_uid=uuid4().hex,
                                    title=title, owner_id=actor.subject_id, permission_mode=mode,
                                    grants={} if session_grants is None else session_grants,
                                    created_at_unix_ms=now, updated_at_unix_ms=now)
            record = MutationRecord(operation=operation, request_sha256=request_sha, project_id=project.project_id,
                                    conversation_id=session.conversation_id, state="preparing",
                                    response=pending)
            self._record_mutation(key, record, projects={**state.projects, project.project_id: project},
                                  sessions={**state.sessions, session.conversation_id: session})
            return self._publish_session(actor, key, record, branch_data=branch_data)
        if operation.startswith("project."):
            if isinstance(request, ProjectDirectoryUpdate):
                return self._update_project_directories(actor, request, key, request_sha, now)
            project = self._project(actor, request.project_id, "manage")
            if project.logical or not self._project_allowed(actor, project, "read"):
                raise FrameworkError("project_denied")
            if request.expected_revision != project.revision:
                raise FrameworkError("revision_conflict")
            if operation == "project.delete":
                if project.project_plugin is not None or project.project_plugin_pending is not None:
                    raise FrameworkError("project_plugin_management_denied")
                return self._prepare_delete(actor, key, request, request_sha, project, None)
            changed = project.model_copy(update={"title": request.title, "revision": project.revision + 1,
                                                 "updated_at_unix_ms": now})
            result = {"mutation_id": request.mutation_id, "project": self._project_view(actor, changed)}
            self._record_mutation(key, MutationRecord(operation=operation, request_sha256=request_sha,
                                  project_id=project.project_id, response=result),
                                  projects={**state.projects, project.project_id: changed})
            return deepcopy(result)
        project, session = self._session(actor, request.project_id, request.conversation_id, "manage")
        if request.expected_revision != session.revision:
            raise FrameworkError("revision_conflict")
        if operation in ("session.delete", "session.policy.update") and request.expected_owner_epoch != session.owner_epoch:
            raise FrameworkError("revision_conflict")
        if operation == "session.delete":
            return self._prepare_delete(actor, key, request, request_sha, project, session)
        if operation == "session.policy.update" and not self._permission_mode_allowed(actor, request.permission_mode):
            raise FrameworkError("permission_mode_denied")
        change = ({"title": request.title} if operation == "session.rename"
                  else {"permission_mode": request.permission_mode})
        changed = session.model_copy(update={**change, "revision": session.revision + 1, "updated_at_unix_ms": now})
        result = {"mutation_id": request.mutation_id, "session": self._session_view(actor, project, changed)}
        self._record_mutation(key, MutationRecord(operation=operation, request_sha256=request_sha, project_id=project.project_id,
                              conversation_id=session.conversation_id, response=result),
                              sessions={**state.sessions, session.conversation_id: changed})
        return deepcopy(result)

    def _require_project_directory_editor(self, actor: FrameworkActor, project_id: str) -> ProjectRecord:
        project = self._project(actor, project_id, "manage")
        if not self._can_set_project_directories(actor, project):
            raise FrameworkError("project_directory_denied")
        return project

    def _native_project_plugin_coordinator_available(self):
        return False

    def _project_plugin_actor(self, action: str, request_sha: str) -> FrameworkActor:
        # A registered admin or project ACL is not evidence of this local native management request.
        actor = self._actor()
        authorize = self._authorize_project_plugin_management
        if (not actor.core_admin or authorize is None or authorize(actor, action, request_sha) is not True
                or self._actor() is not actor):
            raise FrameworkError("project_plugin_management_denied")
        self._open()
        return actor

    def _project_plugin_project(self, actor, project_id, *, allow_deleting=False) -> ProjectRecord:
        project = self._project(actor, project_id, "manage", allow_deleting=allow_deleting)
        if project.logical or project.parent_project_id is not None or not self._project_allowed(actor, project, "read"):
            raise FrameworkError("project_plugin_management_denied")
        return project

    def dispatch_project_plugin(self, operation: str, payload: dict) -> dict:
        """Private native management, never a conversation, Task, tool, or Beichen control dispatch."""
        return self._project_plugin_lifecycle.dispatch(operation, payload)

    def project_plugin_view(self, project_id: str) -> dict:
        """Private management view. A persisted publication is not proof of current Skill access."""
        return self.dispatch_project_plugin(PREFIX + "project.plugin.view", {"project_id": project_id})

    def prepare_project_plugin(self, payload: dict) -> dict:
        """Stage identity and directory choices only. This does not publish or register a Skill."""
        return self._prepare_project_plugin(payload, receipt_only=False)

    def release_project_plugin(self, payload: dict) -> dict:
        """Release the exact binding/owned Skill, never the project, grants, or physical files."""
        return self.dispatch_project_plugin(PREFIX + "project.plugin.release", payload)

    def project_plugin_receipt(self, action: str, payload: dict) -> dict:
        """Resolve an uncertain catalog write without rerunning the Task or withdrawing a Skill."""
        if action == "prepare":
            return self._prepare_project_plugin(payload, receipt_only=True)
        return self.dispatch_project_plugin(PREFIX + "project.plugin.receipt", {"operation": action, "request": payload})

    def _prepare_project_plugin(self, payload: dict, *, receipt_only: bool) -> dict:
        if type(payload) is not dict:
            raise FrameworkError("request_invalid")
        operation = "project.plugin.prepare"
        try:
            request = ProjectPluginPrepare.model_validate(payload)
        except ValueError as error:
            raise FrameworkError("request_invalid") from error
        request_sha = self._mutation_request_sha(operation, request, None)
        with self._guard:
            actor = self._project_plugin_actor(operation + (".receipt" if receipt_only else ""), request_sha)
            project = self._project_plugin_project(actor, request.project_id)
            key = self._mutation_key(actor, request.mutation_id)
            state = self._catalog.state
            prior = state.mutations.get(key)
            if prior is not None:
                if prior.operation != operation or prior.project_id != project.project_id or prior.request_sha256 != request_sha:
                    raise FrameworkError("mutation_conflict")
                if prior.state != "done" or prior.response is None:
                    raise FrameworkError("mutation_result_unknown")
                return deepcopy(prior.response)
            if receipt_only:
                return {"status": "unknown"}
            if request.expected_revision != project.revision:
                raise FrameworkError("revision_conflict")
            previous = project.project_plugin
            if project.project_plugin_pending is not None:
                raise FrameworkError("project_plugin_operation_pending")
            if ((previous is not None and previous.registration is not None)
                    or request.expected_plugin_id != (None if previous is None else previous.plugin_id)):
                raise FrameworkError("project_plugin_binding_conflict")
            # Use only this root's own live catalog grants, never child roots, session extras or a path.
            if not request.directory_access or request.directory_access.keys() != {row.grant_ref for row in project.directory_grants()}:
                raise FrameworkError("project_plugin_directory_mismatch")
            plugin_id = previous.plugin_id if previous is not None else digest([operation, key, project.project_id])[:32]
            binding = ProjectPluginBinding(state="prepared", plugin_id=plugin_id, directory_access=request.directory_access)
            changed = project.model_copy(update={"project_plugin": binding, "revision": project.revision + 1,
                                                "updated_at_unix_ms": _now()})
            receipt = {"status": "committed", "mutation_id": request.mutation_id, "project_id": project.project_id,
                       "plugin_id": plugin_id, "committed_revision": changed.revision}
            self._record_mutation(key, MutationRecord(operation=operation, request_sha256=request_sha,
                                  project_id=project.project_id, response=receipt),
                                  projects={**state.projects, project.project_id: changed})
            return deepcopy(receipt)

    def _update_project_directories(self, actor: FrameworkActor, request: ProjectDirectoryUpdate,
                                    key: str, request_sha: str, now: int) -> dict:
        project = self._require_project_directory_editor(actor, request.project_id)
        if request.expected_revision != project.revision:
            raise FrameworkError("project_directory_revision_conflict")
        existing = project.directory_grants()
        keep = set(request.retain_grant_refs)
        selections = request.directory_selection_refs
        if (len(keep) != len(request.retain_grant_refs) or len(set(selections)) != len(selections)
                or not keep <= {item.grant_ref for item in existing}
                or len(keep) + len(selections) > MAX_PROJECT_DIRECTORIES):
            raise FrameworkError("project_directory_request_invalid")
        removed = {item.grant_ref for item in existing if item.grant_ref not in keep}
        if not removed and not selections:
            raise FrameworkError("project_directory_request_invalid")
        reservations = tuple((selection, digest([key, "project-directory", selection])[:32]) for selection in selections)
        reserved = {ref for _, ref in reservations}
        staged = False

        def prepare() -> None:
            nonlocal staged
            self._prepare_project_directory_revocation(removed)
            if self._actor() != actor:
                raise FrameworkError("project_directory_denied")
            if reserved:
                # Until the catalog publishes the grants, recovery owns their exact metadata names.
                self._catalog.commit(directory_cleanup_refs=sorted(set(self._catalog.state.directory_cleanup_refs) | reserved))
                staged = True

        added = ()
        try:
            if reservations:
                if reserved.intersection(self._catalog.state.directory_cleanup_refs):
                    self._finish_project_directory_revocations()
                    if reserved.intersection(self._catalog.state.directory_cleanup_refs):
                        raise FrameworkError("project_directory_cleanup_busy")
                assert self._resolve_project_selections is not None
                added = self._resolve_project_selections(actor, project.project_id, reservations,
                    tuple(DirectoryGrant(item.grant_ref, item.display_path) for item in existing if item.grant_ref in keep), prepare)
            else:
                prepare()
            retained_legacy = project.directory_grant_ref in keep
            binding = project.project_plugin
            if binding is not None and removed.intersection(binding.directory_access):
                # Revoke exact draft choices in the same write; new directories never inherit them.
                binding = binding.model_copy(update={"directory_access": {
                    ref: access for ref, access in binding.directory_access.items() if ref not in removed}})
            changed = project.model_copy(update={
                "directory_grant_ref": project.directory_grant_ref if retained_legacy else None,
                "directory_display_path": project.directory_display_path if retained_legacy else None,
                "selected_directories": [item for item in project.selected_directories if item.grant_ref in keep]
                    + [ProjectDirectoryRecord(grant_ref=grant.grant_ref, display_path=grant.display_path) for grant in added],
                "project_plugin": binding, "revision": project.revision + 1, "updated_at_unix_ms": now,
            })
            state = self._catalog.state
            receipt = {"mutation_id": request.mutation_id}
            self._record_mutation(key, MutationRecord(operation="project.directory.update", request_sha256=request_sha,
                project_id=project.project_id, response=receipt),
                projects={**state.projects, project.project_id: changed},
                directory_cleanup_refs=sorted((set(state.directory_cleanup_refs) - reserved) | removed))
        except (FrameworkError, *STORAGE_FAILURES) as error:
            if staged:
                try:
                    self._catalog.ensure_open()
                    self._finish_project_directory_revocations()
                except (FrameworkError, *STORAGE_FAILURES):
                    # A write with an unknown result must be resolved from disk after reopen.
                    pass
            if isinstance(error, FrameworkError):
                raise
            # CatalogStore separately reports an uncertain publication as storage_result_unknown.
            raise FrameworkError("project_directory_write_failed") from error
        self._finish_project_directory_revocations()
        return {**receipt, "project": self._project_view(actor, changed)}

    def _prepare_project_directory_revocation(self, refs: set[str]) -> None:
        """The native host withdraws already-published file previews before committing removal."""

    def _finish_project_directory_revocations(self) -> None:
        # The catalog excludes these grants, whether removed or never published.
        pending = self._catalog.state.directory_cleanup_refs
        if not pending or self._forget_directory_grant is None:
            return
        remaining = []
        for ref in pending:
            try:
                self._forget_directory_grant(ref)
            except (FrameworkError, *STORAGE_FAILURES):
                remaining.append(ref)
        if len(remaining) != len(pending):
            self._catalog.commit(directory_cleanup_refs=remaining)

    def _branch_source(self, actor: FrameworkActor, source: BranchSource, destination_project_id: str | None) -> SessionRecord:
        if not actor.core_admin or self._actor() != actor:
            raise FrameworkError("branch_denied")
        project, session = self._session(actor, source.project_id, source.conversation_id, "read")
        if session.owner_epoch != source.owner_epoch or destination_project_id != (None if project.logical else project.project_id):
            raise FrameworkError("branch_denied")
        return session

    def _branch_data(self, source: BranchSource, destination_id: str) -> bytes:
        try:
            return self._history.encode_seed(branch_seed(self._history, source, destination_id))
        except HistoryError as error:
            code = "branch_history_too_large" if str(error) == "conversation.seed_too_large" else "branch_history_unavailable"
            raise FrameworkError(code) from error
        except STORAGE_FAILURES as error:
            raise FrameworkError("branch_history_unavailable") from error

    def _publish_session(self, actor: FrameworkActor, key: str, mutation: MutationRecord, *, branch_data: bytes | None = None) -> dict:
        state = self._catalog.state
        session = state.sessions[mutation.conversation_id]
        project = state.projects[session.project_id]
        branch = mutation.operation == "session.branch"
        unknown_code = "branch_result_unknown" if branch else "session_create_unknown"
        if (session.state != "preparing" or session.owner_id != actor.subject_id or project.deleting
                or actor.workspace_id != project.workspace_id or not self._feature(actor, "session.create")
                or not self._feature(actor, "session.read")
                or not (project.logical or self._project_allowed(actor, project, "create_session"))):
            raise FrameworkError("session_denied")
        try:
            if branch:
                if branch_data is None:
                    source = BranchSource.model_validate(mutation.response["branch_source"])
                    try:
                        self._branch_source(actor, source, None if project.logical else project.project_id)
                        branch_data = self._branch_data(source, session.conversation_id)
                    except FrameworkError as error:
                        raise FrameworkError(unknown_code) from error
                if sha256(branch_data).hexdigest() != mutation.response["branch_sha256"]:
                    raise FrameworkError(unknown_code)
                self._history.ensure_seeded(session.conversation_id, branch_data)
            else:
                self._history.ensure_empty(session.conversation_id)
            agent = self._agents.owner_record(session.agent_uid)
            if agent is None:
                with self._agent_actor(actor) as acting:
                    self._agents.register_root(actor=acting, uid=session.agent_uid, project_id=project.project_id)
            elif (agent.project_id != project.project_id or agent.subject_id != session.owner_id
                  or agent.manager_uid is not None or agent.owner_epoch != session.owner_epoch):
                raise FrameworkError(unknown_code)
        except (*STORAGE_FAILURES, AgentConflict, AgentDenied) as error:
            raise FrameworkError(unknown_code) from error
        published = session.model_copy(update={"state": "open"})
        result = {"mutation_id": mutation.response["mutation_id"], "session": self._session_view(actor, project, published)}
        self._record_mutation(key, mutation.model_copy(update={"state": "done", "response": result}),
                              sessions={**state.sessions, session.conversation_id: published})
        self._recovered.add(session.conversation_id)
        return deepcopy(result)

    def _check_deletion_actor(self, actor: FrameworkActor, prior: MutationRecord) -> None:
        state = self._catalog.state
        project = state.projects.get(prior.project_id)
        if project is None or actor.workspace_id != project.workspace_id:
            raise FrameworkError("mutation_denied")
        if prior.conversation_id is None:
            if not self._project_allowed(actor, project, "manage"):
                raise FrameworkError("project_denied")
        else:
            session = state.sessions.get(prior.conversation_id)
            if session is None or not self._session_allowed(actor, project, session, "manage"):
                raise FrameworkError("session_denied")

    def _prepare_delete(self, actor: FrameworkActor, key: str, request, request_sha: str,
                        project: ProjectRecord, session: SessionRecord | None, *, plugin_intent=None) -> str:
        state = self._catalog.state
        project_ids = {project.project_id}
        if session is None:
            for child in state.projects.values():
                if child.parent_project_id == project.project_id:
                    self._project(actor, child.project_id, "manage")
                    if not self._project_allowed(actor, child, "read"):
                        raise FrameworkError("project_denied")
                    project_ids.add(child.project_id)
        targets = ([session] if session is not None else
                   [item for item in state.sessions.values() if item.project_id in project_ids])
        now = _now()
        sessions = dict(state.sessions)
        for item in targets:
            if item.state != "open":
                raise FrameworkError("session_busy")
            self._session(actor, item.project_id, item.conversation_id, "manage")
            self._recover_history(item)
            try:
                if (self._history.unresolved_turns(item.conversation_id)
                        or self._history.pending_effects(item.conversation_id)):
                    raise FrameworkError("session_busy")
                with self._agent_actor(actor) as acting:
                    members = self._agents.plan_root_retirement(actor=acting, uid=item.agent_uid,
                                                                expected_epoch=item.owner_epoch)
                for uid in members:
                    if uid != item.agent_uid:
                        self._safe_owned_history(uid, empty_if_missing=self._agents.owner_record(uid).last_turn_id is None)
            except AgentConflict as error:
                raise FrameworkError("session_busy") from error
            except (*STORAGE_FAILURES, AgentDenied) as error:
                raise FrameworkError("session_denied") from error
            sessions[item.conversation_id] = item.model_copy(update={"state": "deleting", "revision": item.revision + 1,
                "updated_at_unix_ms": now, "retiring_agents": list(members)})
        projects = dict(state.projects)
        if session is None:
            for project_id in project_ids:
                item = projects[project_id]
                projects[project_id] = item.model_copy(update={"deleting": True, "revision": item.revision + 1,
                                                             "updated_at_unix_ms": now})
            project = projects[project.project_id]
            result = {"mutation_id": request.mutation_id, "project": self._project_view(actor, project, deleted=True)}
        else:
            result = {"mutation_id": request.mutation_id,
                      "session": self._session_view(actor, project, sessions[session.conversation_id], deleted=True)}
        record = MutationRecord(operation="project.delete" if session is None else "session.delete",
                                request_sha256=request_sha, project_id=project.project_id, state="deleting",
                                conversation_id=None if session is None else session.conversation_id, response=result)
        if plugin_intent is not None:
            projects[project.project_id] = project.model_copy(update={"project_plugin_pending": key})
            record = plugin_intent
        self._record_mutation(key, record, sessions=sessions, projects=projects)
        return key

    def _finish_deletion(self, key: str) -> dict:
        with self._cleanup_guard:
            with self._guard:
                self._open()
                mutation = self._catalog.state.mutations[key]
                if mutation.state == "done":
                    return deepcopy(mutation.response)
                if mutation.state != "deleting":
                    raise FrameworkError("mutation_result_unknown")
                project_ids = {mutation.project_id}
                if mutation.conversation_id is None:
                    project_ids.update(item.project_id for item in self._catalog.state.projects.values()
                                       if item.parent_project_id == mutation.project_id and item.deleting)
                targets = tuple(item for item in self._catalog.state.sessions.values()
                    if item.project_id in project_ids and item.state == "deleting"
                    and (mutation.conversation_id is None or item.conversation_id == mutation.conversation_id))
                removing_project = mutation.conversation_id is None or self._catalog.state.projects[mutation.project_id].logical
                try:
                    for item in targets:
                        self._agents.retire_committed_root(project_id=item.project_id, uid=item.agent_uid,
                            expected_epoch=item.owner_epoch, members=tuple(item.retiring_agents))
                except (*STORAGE_FAILURES, AgentConflict, AgentDenied) as error:
                    raise FrameworkError("deletion_result_unknown") from error
            try:
                if self._delete_owned_attachments is not None:
                    for item in targets:
                        for uid in item.retiring_agents:
                            self._delete_owned_attachments(item.conversation_id if uid == item.agent_uid else uid)
                with self._guard:
                    self._open()
                    for item in targets:
                        for uid in item.retiring_agents:
                            history_id = item.conversation_id if uid == item.agent_uid else uid
                            self._scope_grant_steers.pop(uid, None)
                            if not removing_project:
                                project = self._catalog.state.projects[item.project_id]
                                source = self._usage_source(project, item, history_id)
                                try:
                                    self._project_usage.retain(source, self._history)
                                except ValueError as error:
                                    # The private archive can fail to decode before it is validated.
                                    raise ProjectUsageError("project_usage.archive_invalid") from error
                            self._history.delete_records(history_id)
                            self._provider_protocol.delete(history_id)
                            self._agents.confirm_cleanup(project_id=item.project_id, uid=uid)
                            self._recovered.discard(history_id)
                            self._unknown_history.discard(history_id)
                            self._live_items.pop(history_id, None)
                        for binding, context in tuple(self._issued.items()):
                            if context.scope.conversation_id == item.conversation_id:
                                self._issued.pop(binding, None)
                    state = self._catalog.state
                    for item in targets:
                        self.control_drafts.retire(item)
                    removed = {item.conversation_id for item in targets}
                    project = state.projects[mutation.project_id]
                    remove_project = mutation.conversation_id is None or project.logical
                    removed_projects = project_ids if remove_project else set()
                    for project_id in removed_projects:
                        self._project_usage.delete(project_id)
                    if self._forget_directory_grant is not None:
                        for project_id in removed_projects:
                            for directory in state.projects[project_id].directory_grants():
                                self._forget_directory_grant(directory.grant_ref)
                    projects = {uid: item for uid, item in state.projects.items()
                                if uid not in removed_projects}
                    if remove_project and project.parent_project_id in projects:
                        parent = projects[project.parent_project_id]
                        projects[parent.project_id] = parent.model_copy(update={"revision": parent.revision + 1,
                                                                                "updated_at_unix_ms": _now()})
                    sessions = {uid: item for uid, item in state.sessions.items() if uid not in removed}
                    mutations = {uid: (item.model_copy(update={"state": "retired", "response": None})
                                      if item.conversation_id in removed or item.project_id in removed_projects
                                      else item) for uid, item in state.mutations.items()}
                    mutations[key] = mutation.model_copy(update={"state": "done"})
                    self._catalog.commit(projects=projects, sessions=sessions, mutations=mutations)
                    self._reconcile_plugin_selections(project.workspace_id, removed)
            except (RuntimeError, OSError) as error:
                raise FrameworkError("deletion_result_unknown") from error
        return deepcopy(mutation.response)

    def _reconcile_plugin_selections(self, workspace_id: str, removed: set[str]) -> None:
        if self._plugins is not None and removed:
            try:
                self._plugins.forget_deleted_conversations(workspace_id, removed)
            except PluginPackageError:
                # The core catalog already denies these IDs. Do not retry an
                # unknown write; the next healthy open can compare the owners.
                pass

    def recover_cleanup(self) -> None:
        """Continue accepted owned-file cleanup, never rerun a turn or effect."""
        with self._cleanup_guard:
            with self._guard:
                self._open()
                self._finish_project_directory_revocations()
                keys = tuple(key for key, item in self._catalog.state.mutations.items() if item.state == "deleting")
            for key in keys:
                try:
                    self._finish_deletion(key)
                except FrameworkError as error:
                    if error.code != PREFIX + "deletion_result_unknown":
                        raise
                    # Local cleanup leaves its intent retryable; a lost catalog
                    # publication still fences the owner and the triggering request.
                    with self._guard:
                        try:
                            self._open()
                        except FrameworkError:
                            pass
                        else:
                            continue
                    raise
            with self._guard:
                state = self._catalog.state
                projects = set(state.projects) | {item.project_id for item in state.mutations.values()}
                # Root-owned tombstones must be completed by their catalog intent,
                # not independently by the child-only cleanup path.
                skipped = {uid for item in state.sessions.values() if item.state == "deleting" for uid in item.retiring_agents}
            for project_id in sorted(projects):
                while True:
                    try:
                        pending = self._agents.pending_cleanup(project_id=project_id)
                    except AgentConflict:
                        # This project's agent directory may require a reopen.
                        break
                    members = tuple(uid for uid in pending if uid not in skipped)
                    if not members:
                        break
                    skipped.update(members)
                    for uid in members:
                        try:
                            self._finish_child_cleanup(project_id, (uid,))
                        except FrameworkError as error:
                            if error.code != PREFIX + "agent_deletion_result_unknown":
                                raise
            with self._guard:
                self._open()
                actor = self._resolve_actor()
                if self._plugins is not None and type(actor) is FrameworkActor:
                    state = self._catalog.state
                    # A retired creation record, not an absent lookup alone,
                    # proves this was one of this framework's owned conversations.
                    retired = {item.conversation_id for item in state.mutations.values()
                        if item.operation in {"session.create", "session.branch"} and item.state == "retired"
                        and item.conversation_id is not None and item.conversation_id not in state.sessions}
                    self._reconcile_plugin_selections(actor.workspace_id, retired)

    def _safe_owned_history(self, uid: str, *, empty_if_missing: bool = False) -> None:
        if self._agent_effects.launch_pending(uid):
            raise FrameworkError("agent_safe_boundary_required")
        if empty_if_missing:
            try:
                (self._history.root / uid).lstat()
            except FileNotFoundError:
                return
        self._recover_history_id(uid)
        if (uid in self._unknown_history or self._history.unresolved_turns(uid)
                or self._history.pending_effects(uid)):
            raise FrameworkError("agent_safe_boundary_required")

    def _finish_child_cleanup(self, project_id: str, members: tuple[str, ...]) -> None:
        """Only called with durable child tombstones from the directory owner."""
        with self._cleanup_guard:
            try:
                if self._delete_owned_attachments is not None:
                    for uid in members:
                        self._delete_owned_attachments(uid)
                with self._guard:
                    self._open()
                    for uid in members:
                        if project_id in self._catalog.state.projects and not self._catalog.state.projects[project_id].deleting:
                            try:
                                self._project_usage.retain_child(project_id, uid, self._history)
                            except ValueError as error:
                                raise ProjectUsageError("project_usage.archive_invalid") from error
                        self._history.delete_records(uid)
                        self._provider_protocol.delete(uid)
                        self._agents.confirm_cleanup(project_id=project_id, uid=uid)
                        self._recovered.discard(uid)
                        self._unknown_history.discard(uid)
                    for binding, context in tuple(self._issued.items()):
                        if context.child is not None and context.agent_uid in members:
                            self._issued.pop(binding, None)
            except (RuntimeError, OSError) as error:
                raise FrameworkError("agent_deletion_result_unknown") from error

    @staticmethod
    def _usage_source(project: ProjectRecord, session: SessionRecord, history_id: str, *,
                      missing_ok: bool = False) -> UsageSource:
        return UsageSource(project.project_id, session.conversation_id, history_id,
            owner_scope(project.workspace_id, project.project_id, session.conversation_id, session.owner_id), missing_ok)

    def _stage_child_usage(self, context: _BindingContext, members: tuple[str, ...]) -> None:
        # Called under the owner lock before the directory discards ownership.
        project, session = self._bound_scope(context, "send")
        try:
            sources = []
            for uid in members:
                child = self._agents.owner_record(uid)
                if (child is None or child.project_id != project.project_id or child.manager_uid is None
                        or self._agents.owner_root(uid).uid != session.agent_uid):
                    raise FrameworkError("agent_denied")
                sources.append(self._usage_source(project, session, uid, missing_ok=child.last_turn_id is None))
            for source in sources:
                self._project_usage.stage(source, self._history)
        except (*STORAGE_FAILURES, ProjectUsageError) as error:
            raise FrameworkError("project_usage_unavailable") from error

    def project_usage(self, project_id: str) -> dict:
        actor = self._actor()
        with self._guard:
            self._open()
            project = self._project(actor, project_id, "read")
            sessions = {item.agent_uid: item for item in self._catalog.state.sessions.values()
                        if item.project_id == project_id and item.state != "preparing"}
            readable = {item.conversation_id: item for item in sessions.values()
                        if self._session_allowed(actor, project, item, "read")}
            can_read_agents = self._feature(actor, "agent.read")
            sources = [self._usage_source(project, item, item.conversation_id) for item in readable.values()
                       if item.state == "open"]
            incomplete = 0
            for item in readable.values():
                if item.state == "deleting":
                    incomplete += 1  # A committed deletion can temporarily have missing live sources.
            try:
                records = {item.uid: item for item in self._agents.owner_project_records(project_id)}
                for item in records.values():
                    if item.manager_uid is None or not can_read_agents:
                        continue
                    root = item
                    while root.manager_uid is not None:
                        root = records[root.manager_uid]
                    session = sessions.get(root.uid)
                    if session is not None and session.state == "open" and session.conversation_id in readable:
                        sources.append(self._usage_source(project, session, item.uid, missing_ok=item.last_turn_id is None))

                def allow_retired(history_id, conversation_id, owner_digest):
                    if actor.core_admin:
                        return True
                    if conversation_id is None or not self._feature(actor, "session.read"):
                        return False
                    if history_id != conversation_id and not can_read_agents:
                        return False
                    session = self._catalog.state.sessions.get(conversation_id)
                    if session is not None:
                        return session.project_id == project_id and session.conversation_id in readable
                    return owner_scope(project.workspace_id, project_id, conversation_id, actor.subject_id) == owner_digest

                result = self._project_usage.read(project_id, sources, self._history,
                                                  allow_retired=allow_retired, incomplete_sources=incomplete)
                if self._actor() != actor:
                    raise FrameworkError("actor_denied")
                return result
            except (*STORAGE_FAILURES, ProjectUsageError, AgentConflict, AgentDenied, KeyError) as error:
                raise FrameworkError("project_usage_unavailable") from error

    def _project_children(self, project_id: str) -> tuple[ProjectRecord, ...]:
        state = self._catalog.state
        if self._children_generation != state.generation:
            children: dict[str, list[str]] = {}
            for item in state.projects.values():
                if item.parent_project_id is not None:
                    children.setdefault(item.parent_project_id, []).append(item.project_id)
            self._children = {key: tuple(sorted(value)) for key, value in children.items()}
            self._children_generation = state.generation
        return tuple(state.projects[key] for key in self._children.get(project_id, ()))

    def _directory_refs(self, actor: FrameworkActor, project: ProjectRecord) -> tuple[str, ...]:
        refs = [item.grant_ref for item in self._project_directory_grants(actor, project)]
        if not project.logical and project.parent_project_id is None:
            for child in self._project_children(project.project_id):
                if not child.deleting:
                    refs.extend(item.grant_ref for item in self._project_directory_grants(actor, child))
        return tuple(dict.fromkeys(refs))

    def _approval_selection(self, actor: FrameworkActor, session: SessionRecord) -> _ApprovalSelection:
        return _ApprovalSelection(session.permission_mode,
            self._workspace_permission_policy(actor.workspace_id).custom_revision
            if session.permission_mode == "custom" else None)

    def _approval_selection_current(self, actor: FrameworkActor, selection: _ApprovalSelection) -> bool:
        return (selection.custom_revision is None or selection.custom_revision ==
                self._workspace_permission_policy(actor.workspace_id).custom_revision)

    def _permission_stamp(self, actor: FrameworkActor, project: ProjectRecord, session: SessionRecord,
                          selection: _ApprovalSelection | None = None) -> str:
        selection = selection or self._approval_selection(actor, session)
        return digest([actor.subject_id, actor.workspace_id, actor.permission_revision, actor.core_admin,
                       sorted(actor.features), sorted(actor.model_refs), sorted(actor.tool_refs),
                       actor.registration_revision, sorted(actor.allowed_permission_modes),
                       project.permission_revision, self._directory_refs(actor, project),
                       session.permission_revision, session.owner_epoch, selection.mode, selection.custom_revision])

    def _scope(self, actor: FrameworkActor, project: ProjectRecord, session: SessionRecord) -> ConversationScope:
        mode = session.permission_mode if self._permission_mode_allowed(actor, session.permission_mode) else "user_approval"
        directories = self._project_directory_grants(actor, project)
        return ConversationScope(project.project_id, session.conversation_id, session.owner_epoch,
                                 directories[0].grant_ref if directories else None, mode,
                                 self._history.root / session.conversation_id, self._directory_refs(actor, project))

    def _visible_refs(self, actor: FrameworkActor, *, tool: bool = False) -> tuple[str, ...]:
        if tool and not self._feature(actor, "tool.execute"):
            return ()
        published = self._tool_options() if tool else self._model_options()
        ceiling = actor.tool_refs if tool else actor.model_refs
        if type(published) is not tuple:
            raise FrameworkError("capability_source_unavailable")
        return tuple(dict.fromkeys(ref for ref in published if type(ref) is str and bool(ref)
                                   and (actor.core_admin or ref in ceiling)))

    def issue_binding(self, project_id: str, conversation_id: str, *,
                      _effect_current=None, _append_start=None, _control_subject=None,
                      _control_current=None) -> InteractiveBinding:
        if not valid_object_id(project_id) or not valid_object_id(conversation_id):
            raise FrameworkError("request_invalid")
        actor = self._actor()
        with self._guard:
            self._open()
            project, session = self._session(actor, project_id, conversation_id, "read")
            if _control_subject is not None and "read" not in session.grants.get(_control_subject, ()):
                raise FrameworkError("session_denied")
            self._recover_history(session)
            if conversation_id in self._unknown_history:
                raise FrameworkError("history_result_unknown")
            agent = self._agents.owner_record(session.agent_uid)
            if (agent is None or agent.owner_epoch != session.owner_epoch or agent.manager_uid is not None
                    or agent.project_id != project_id or agent.subject_id != session.owner_id):
                raise FrameworkError("agent_source_unavailable")
            send = self._session_allowed(actor, project, session, "send")
            selection = self._approval_selection(actor, session)
            return self._new_binding(_BindingContext(
                actor, self._scope(actor, project, session), session.agent_uid,
                self._permission_stamp(actor, project, session, selection), self._visible_refs(actor) if send else (),
                self._visible_refs(actor, tool=True) if send else (), session.agent_uid, agent.owner_epoch,
                effect_current=_effect_current, append_start=_append_start, control_subject=_control_subject,
                control_current=_control_current, issued_selection=selection))

    @staticmethod
    def _direct_user_context(context: _BindingContext) -> bool:
        return (context.child is None and context.control_subject is None and context.control_current is None
                and context.effect_current is None and context.append_start is None)

    @staticmethod
    def _continuation_owner(context: _BindingContext) -> str:
        return ConversationFramework._continuation_stamp(context.actor, context.scope.project_id,
            context.history_id, context.agent_uid, context.agent_owner_epoch)

    @staticmethod
    def _continuation_stamp(actor, project_id, history_id, agent_uid, owner_epoch) -> str:
        return digest([actor.workspace_id, actor.subject_id, project_id, history_id, agent_uid, owner_epoch])

    def _new_binding(self, context: _BindingContext, *, read_child_model_notes=None,
                     read_compaction_retain_percent=None, read_interactive_limits=None) -> InteractiveBinding:
        def read_continuation():
            with self._guard:
                self._bound_scope(context, "send")
                return self._history.continuation_candidate(context.history_id, self._continuation_owner(context))

        def capture_compaction_owner():
            with self._guard:
                if self._issued.get(binding) is not context or not self._direct_user_context(context):
                    return False
                try:
                    _, session = self._bound_scope(context, "send")
                except (FrameworkError, *STORAGE_FAILURES, AgentConflict):
                    return False
                return session.owner_id == context.actor.subject_id

        def append(event_id, kind, payload):
            if context.child is None and context.append_start is not None:
                admission = (payload if kind == "turn.command" and payload.get("action") == "start"
                             else payload.get("_receipt") if kind == "queue.state" else None)
                if admission is not None and admission.get("action") in {"start", "queue"}:
                    return context.append_start(admission, lambda: self._runtime_event(context, event_id, kind, payload))
            if (kind == "turn.command" and type(payload) is dict and payload.get("action") == "steer"
                    and payload.get("disposition") == "queued"
                    and self._direct_user_context(context)):
                with self._guard:
                    sequence = self._runtime_event(context, event_id, kind, payload)
                    request_id, turn_id, turn_epoch = (payload.get(key) for key in ("request_id", "turn_id", "turn_epoch"))
                    if all(valid_object_id(value) for value in (request_id, turn_id, turn_epoch)):
                        session = self._catalog.state.sessions[context.scope.conversation_id]
                        self._steer_submissions.setdefault(binding, {})[request_id] = _SteerSubmission(
                            turn_id, turn_epoch, request_id, self._approval_selection(context.actor, session))
                    return sequence
            return self._runtime_event(context, event_id, kind, payload)

        def apply_steer_policy(submitter, turn_id, turn_epoch, request_id):
            nonlocal context
            if type(submitter) is not InteractiveBinding:
                return False
            invalidated = []
            with self._guard:
                try:
                    sender = self._issued.get(submitter)
                    if (self._issued.get(binding) is not context or sender is None or sender.actor != context.actor
                            or sender.history_id != context.history_id or sender.agent_uid != context.agent_uid
                            or sender.agent_owner_epoch != context.agent_owner_epoch):
                        return False
                    self._bound_scope(context, "send")
                    self._bound_scope(sender, "send")
                    if not self._direct_user_context(sender):
                        return True  # Delegation carries text, not a new user policy choice.
                    submissions = self._steer_submissions.get(submitter, {})
                    steer = submissions.pop(request_id, None)
                    agent = self._agents.owner_record(context.agent_uid)
                    if (steer is None or (steer.turn_id, steer.turn_epoch) != (turn_id, turn_epoch)
                            or agent is None or agent.turn_id != turn_id or agent.state not in ACTIVE
                            or agent.state is AgentState.CANCELLING
                            or self._history.unsettled_turn_epoch(context.history_id, turn_id) != turn_epoch
                            or not self._approval_selection_current(context.actor, steer.selection)):
                        return False
                except (FrameworkError, *STORAGE_FAILURES, AgentConflict):
                    return False
                if context.approval_selection == steer.selection:
                    return True
                mode = (steer.selection.mode if self._permission_mode_allowed(context.actor, steer.selection.mode)
                        else "user_approval")
                # Keep the existing binding identity, provider loan and ceilings.
                # Only the next sampling segment gets the accepted user policy.
                previous = context
                context = replace(context, scope=replace(context.scope, permission_mode=mode), steered_selection=steer)
                self._issued[binding] = context
                for pending in tuple(self._approvals.values()):
                    if pending.context == previous:
                        reason = "expired" if monotonic() >= pending.deadline else "invalidated"
                        if self._finish_approval_locked(pending, reason):
                            invalidated.append(pending)
            for pending in invalidated:
                self._signal_decision(pending, False)
            return True

        binding = InteractiveBinding(
            subject_id=context.actor.subject_id, project_id=context.scope.project_id, conversation_id=context.history_id,
            agent_uid=context.agent_uid, owner_epoch=context.agent_owner_epoch,
            authorize=lambda action, ref, arguments: self._authorize(context, action, ref, arguments),
            authorize_admitted_model=lambda ref: self._authorize(context, "admitted-model", ref, None),
            model_refs=context.model_refs, tool_refs=context.tool_refs,
            read_context=lambda max_bytes: self._context(context, max_bytes),
            lookup_receipt=lambda request_id: self._receipt(context, request_id),
            append_event=append,
            transition=lambda turn_id, state: self._transition(context, turn_id, state),
            resolve_attachment=(None if self._resolve_attachment_input is None else
                                lambda attachment_id: self._attachment_input(context, attachment_id)),
            child=None if context.child is None else context.child.execution,
            take_agent_mail=lambda turn_id, seal: self._agent_effects.take_mail(context, turn_id, seal),
            watch_agent_mail=lambda turn_id, signal: self._agent_effects.watch_mail(context, turn_id, signal),
            read_plugin_material=(None if not self._plugin_catalog_configured else
                                  lambda role: self._plugin_turn_material(context, role)),
            capture_plugin_material=(None if self._plugins is None else
                lambda role, uid, sponsor: self._plugin_turn_material(context, role, turn_id=uid, sponsor=sponsor)),
            current_plugin_material=(None if self._plugins is None else
                lambda loan: self._current_plugin_turn_material(context, loan)),
            read_plugin_mcp=(None if self._plugins is None or self._plugins.mcp is None else
                             lambda: self._plugins.mcp_bundle(context)),
            check_plugin_mcp=(None if self._plugins is None or self._plugins.mcp is None else
                              lambda ref, arguments: (context.effect_current is None or context.effect_current())
                              and self._plugin_mcp_policy(context, ref, arguments).disposition != "denied"),
            read_queue=None if context.child is not None else lambda: self._read_queue(context),
            read_continuation=read_continuation if self._direct_user_context(context) else None,
            read_rollout=lambda: self._rollout(context),
            publish_live_items=lambda turn_id, epoch, snapshot: self._publish_live(context, turn_id, epoch, snapshot),
            authority_revision=context.permission_revision,
            lookup_queue_receipt=None if context.child is not None else lambda request_id: self._queue_receipt(context, request_id),
            lookup_context_receipt=None if context.child is not None else lambda request_id: self._context_receipt(context, request_id),
            read_provider_protocol=lambda model_ref, route, ids: self._read_provider_protocol(context, model_ref, route, ids),
            write_provider_protocol=lambda model_ref, route, uid, material: self._write_provider_protocol(context, model_ref, route, uid, material),
            read_agent_context=lambda turn_id, previous: self._read_agent_context(context, turn_id, previous),
            verify_agent_context=lambda turn_id, previous: self._verify_agent_context(context, turn_id, previous),
            discover_sequence_skills=self._sequence_skill_discovery(binding_lookup=lambda: binding),
            check_sequence_skill_offers=self._sequence_skill_check(binding_lookup=lambda: binding),
            open_sequence_skill=self._sequence_skill_input(context, binding_lookup=lambda: binding),
            tool_review_revision=lambda: (self._workspace_permission_policy(context.actor.workspace_id).review_risk_revision
                if context.scope.permission_mode in {"auto_review", "custom"} else None),
            read_child_model_notes=read_child_model_notes,
            read_compaction_retain_percent=read_compaction_retain_percent,
            read_interactive_limits=read_interactive_limits,
            _apply_steer_policy=apply_steer_policy if context.child is None else None,
            _capture_compaction_owner=capture_compaction_owner if self._direct_user_context(context) else None,
        )
        self._issued[binding] = context
        return binding

    def _sequence_skill_discovery(self, *, binding_lookup):
        return None

    def _sequence_skill_check(self, *, binding_lookup):
        return None

    def _sequence_skill_input(self, context, *, binding_lookup):
        return None

    def _select_agent_skill(self, context, skill_ref):
        raise FrameworkError("agent_skill_unavailable")

    def _bound_scope(self, context: _BindingContext, right: str) -> tuple[ProjectRecord, SessionRecord]:
        self._open()
        if self._resolve_bound_actor is None:
            actor = self._resolve_actor()
        else:
            actor = self._resolve_bound_actor(context.actor.subject_id, context.actor.workspace_id)
        if type(actor) is not FrameworkActor or actor != context.actor:
            raise FrameworkError("actor_denied")
        project, session = self._session(actor, context.scope.project_id, context.scope.conversation_id, right)
        if context.control_subject is not None:
            grants = session.grants.get(context.control_subject, ())
            if "read" not in grants or right not in grants:
                raise FrameworkError("session_denied")
        selection = context.approval_selection
        if (self._permission_stamp(actor, project, session, context.issued_selection) != context.permission_revision
                or (selection is not None and not self._approval_selection_current(actor, selection))
                or session.agent_uid != context.root_agent_uid or session.owner_epoch != context.scope.owner_epoch
                or session.conversation_id in self._unknown_history or context.history_id in self._unknown_history):
            raise FrameworkError("binding_denied")
        self._bound_agent(context, session)
        return project, session

    def _bound_agent(self, context: _BindingContext, session: SessionRecord) -> AgentRecord:
        record = self._agents.owner_record(context.agent_uid)
        if (record is None or record.owner_epoch != context.agent_owner_epoch
                or record.project_id != session.project_id or record.subject_id != session.owner_id):
            raise FrameworkError("binding_denied")
        if context.child is None:
            if record.manager_uid is not None or record.uid != session.agent_uid:
                raise FrameworkError("binding_denied")
        else:
            sponsor = context.child.execution.ancestors[-1]
            manager = self._agents.owner_record(sponsor.agent_uid)
            if (record.manager_uid != sponsor.agent_uid or manager is None
                    or manager.owner_epoch != sponsor.owner_epoch
                    or self._agents.owner_root(record.uid).uid != session.agent_uid
                    or record.last_turn_id not in (context.child.expected_last_turn_id, context.child.turn_id)):
                raise FrameworkError("binding_denied")
        return record

    def validate_binding(self, binding: InteractiveBinding) -> bool:
        if type(binding) is not InteractiveBinding:
            return False
        with self._guard:
            context = self._issued.get(binding)
            if context is None:
                return False
            if context.effect_current is None:
                return self._binding_scope_current(context)
        if context.effect_current() is not True:
            return False
        with self._guard:
            return self._issued.get(binding) is context and self._binding_scope_current(context)

    def _binding_scope_current(self, context: _BindingContext) -> bool:
        try:
            self._bound_scope(context, "read")
        except (FrameworkError, *STORAGE_FAILURES, AgentConflict):
            return False
        return True

    def _sibling_target(self, context: _BindingContext) -> tuple[ProjectRecord, SessionRecord]:
        project, session = self._bound_scope(context, "send")
        actor = context.actor
        if (not self._feature(actor, "session.create") or not self._feature(actor, "session.read")
                or (not project.logical and (not self._project_allowed(actor, project, "read")
                    or not self._project_allowed(actor, project, "create_session")))):
            raise FrameworkError("sibling_create_denied")
        return project, session

    def create_sibling(self, binding: InteractiveBinding, *, mutation_id: str, title: str) -> dict:
        """Host tool effect only, after the gateway consumes the exact approval.

        No renderer route exposes this method. The tool backend binds the live
        execution to this issued object, never to a model-supplied identity.
        """
        from .tools import SIBLING_CREATE_DESCRIPTOR_REF, sibling_title
        title = sibling_title({"title": title})
        if not valid_object_id(mutation_id):
            raise FrameworkError("request_invalid")
        with self._guard:
            context = self._issued.get(binding) if type(binding) is InteractiveBinding else None
            if context is None:
                raise FrameworkError("sibling_create_denied")
            if (SIBLING_CREATE_DESCRIPTOR_REF not in context.tool_refs
                    or SIBLING_CREATE_DESCRIPTOR_REF not in self._visible_refs(context.actor, tool=True)):
                raise FrameworkError("sibling_create_denied")
            project, session = self._sibling_target(context)
            request = SessionCreate(mutation_id=mutation_id, title=title,
                project_id=None if project.logical else project.project_id, permission_mode=context.scope.permission_mode)
            key = self._mutation_key(context.actor, mutation_id)
            request_sha = digest(["agent.session.create", context.scope.conversation_id, session.owner_epoch,
                                  request.model_dump(mode="json")])
            prior = self._catalog.state.mutations.get(key)
            if prior is not None:
                if prior.operation != "session.create" or prior.request_sha256 != request_sha:
                    raise FrameworkError("mutation_conflict")
                if prior.state != "done":
                    raise FrameworkError("session_create_unknown" if prior.state == "preparing" else "session_closed")
                self._session(context.actor, prior.project_id, prior.conversation_id, "read")
                return deepcopy(prior.response)
            return self._mutate(context.actor, "session.create", request, key, request_sha)

    def execute_agent_effect(self, binding: InteractiveBinding, turn_id: str, effect_id: str, arguments, *, launch):
        """Tool backend entry; no renderer operation can supply a binding or a launcher."""
        return self._agent_effects.execute(binding, turn_id, effect_id, arguments, launch=launch)

    def _plugin_turn_material(self, context: _BindingContext, role: str, *, turn_id=None, sponsor=None):
        if self._plugins is None:
            with self._guard:
                self._bound_scope(context, "send")
                if not self._feature(context.actor, "plugin.use"):
                    return None, ()
                raise FrameworkError("plugin_catalog_unavailable")
        if turn_id is not None:
            return self._plugins.admit_turn_material(context, AgentRole(role), turn_id, sponsor)
        return self._plugins.turn_material(context, AgentRole(role))

    def _current_plugin_turn_material(self, context, loan):
        if self._plugins is None or getattr(loan, "context", None) is not context:
            return None
        return self._plugins.current_admitted_material(loan)

    def execute_plugin_skill(self, binding: InteractiveBinding, skill_ref: str, offset: int) -> dict:
        from .tools import PLUGIN_SKILL_DESCRIPTOR_REF
        with self._guard:
            context = self._issued.get(binding) if type(binding) is InteractiveBinding else None
            if (context is None or self._plugins is None or PLUGIN_SKILL_DESCRIPTOR_REF not in context.tool_refs
                    or PLUGIN_SKILL_DESCRIPTOR_REF not in self._visible_refs(context.actor, tool=True)):
                raise FrameworkError("plugin_skill_unavailable")
            return self._plugins.read_skill(context, skill_ref, offset)

    def _authorize(self, context: _BindingContext, action: str, ref: str | None, arguments: dict | None):
        from core.yichen_llm_workbench.v2.plugins.mcp_host import is_plugin_mcp_ref
        from core.yichen_llm_workbench.v2.task_runtime_web_body import WEB_BODY_AUTHORITY_ACTION, WEB_BODY_DESCRIPTOR_REF
        from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF
        if action in {"start", "queue", "steer", "interrupt", "queue.start"} and context.control_current is not None:
            if context.control_current() is not True:
                return False

        with self._guard:
            try:
                self._bound_scope(context, "read" if action in {"model_options", "queue.list", "queue.receipt", "context.receipt"} else "send")
            except (FrameworkError, *STORAGE_FAILURES, AgentConflict):
                return False
            if action == "model_options" and ref is None:
                return True
            if action in {"queue.list", "queue.receipt", "queue.update", "queue.remove", "queue.reorder", "queue.start", "context.receipt"}:
                return context.child is None
            if action == "context.compact":
                return context.child is None and (ref is None or (ref in context.model_refs and ref in self._visible_refs(context.actor)))
            if context.child is not None and action in {"start", "queue", "steer", "interrupt"}:
                if action != "start" or not self._agent_effects.may_admit(context):
                    return False
            if action in {"start", "queue", "steer", "interrupt"} and ref is None:
                return True
            if action == "admitted-model" or (action == "start" and context.child is not None):
                # Live actor/scope/permission-stamp checks ran above. A
                # publication is not revocation of a previously admitted route.
                return ref in context.model_refs and (context.actor.core_admin or ref in context.actor.model_refs)
            if action in {"start", "queue", "model_options", "model"}:
                return ref in context.model_refs and ref in self._visible_refs(context.actor)
            if action == WEB_BODY_AUTHORITY_ACTION:
                if (ref != WEB_OPEN_DESCRIPTOR_REF or ref not in context.tool_refs
                        or not self._tool_ref_current(context, WEB_BODY_DESCRIPTOR_REF)
                        or type(arguments) is not dict or arguments.keys() != {"turn_id"}):
                    return False
                agent = self._agents.owner_record(context.agent_uid)
                return (agent is not None and agent.turn_id == arguments["turn_id"]
                        and agent.state in ACTIVE and agent.state is not AgentState.CANCELLING)
            ceiling_ref = WEB_OPEN_DESCRIPTOR_REF if ref == WEB_BODY_DESCRIPTOR_REF else ref
            if action != "tool" or (not is_plugin_mcp_ref(ref)
                    and (ceiling_ref not in context.tool_refs or not self._tool_ref_current(context, ref))):
                return False
        from .tools import AGENT_DESCRIPTOR_REF, PLUGIN_SKILL_DESCRIPTOR_REF, SIBLING_CREATE_DESCRIPTOR_REF
        if (self._policy_capability is None and ref not in {
                AGENT_DESCRIPTOR_REF, PLUGIN_SKILL_DESCRIPTOR_REF, SIBLING_CREATE_DESCRIPTOR_REF, WEB_BODY_DESCRIPTOR_REF}
                and not is_plugin_mcp_ref(ref)) or type(arguments) is not dict:
            return False
        return self._authorize_tool(context, ref, arguments)

    def _plugin_mcp_policy(self, context, ref, arguments):
        from core.yichen_llm_workbench.v2.plugins.mcp_transport import MAX_MCP_ARGUMENT_BYTES
        from jsonschema import Draft202012Validator

        selected = None if self._plugins is None else self._plugins.mcp_tool(context, ref)
        if selected is None:
            return ToolCapability("denied")
        route, tool = selected
        try:
            encoded = self._checked_arguments(arguments)
            if len(encoded) > MAX_MCP_ARGUMENT_BYTES or not Draft202012Validator(tool.input_schema).is_valid(arguments):
                return ToolCapability("denied")
        except (FrameworkError, ValueError, RecursionError):
            return ToolCapability("denied")
        # Only an exact remote schema registered for ordinary conversation
        # policy is eligible for Full's preapproval. Other MCP calls retain
        # their owner-mandated human gate even in Full.
        ordinary = context.actor.core_admin and route.endpoint is not None and tool.name in route.conversation_policy_tools
        preview = {"operation": "external_mcp_call", "tool": tool.name,
                   "transport": "streamable_http" if route.endpoint else "stdio",
                   "target": route.endpoint or Path(route.executable).name,
                   **({"argument_fields": sorted(arguments), "argument_bytes": len(encoded)} if ordinary else {"arguments": arguments})}
        return ToolCapability("approvable", preview=preview, custom="user_approval",
            effect_revision=route.configuration_sha256,
            requires_human_approval=not ordinary or context.scope.permission_mode != "full",
            review_risk="high", review_risk_reason="external_mcp_call")

    def _tool_ref_current(self, context, ref):
        from core.yichen_llm_workbench.v2.plugins.mcp_host import is_plugin_mcp_ref
        from core.yichen_llm_workbench.v2.task_runtime_web_body import WEB_BODY_DESCRIPTOR_REF
        from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF

        if is_plugin_mcp_ref(ref):
            return self._plugins is not None and self._plugins.mcp_tool(context, ref) is not None
        if ref == WEB_BODY_DESCRIPTOR_REF:
            if (context.scope.permission_mode == "custom"
                    and self._workspace_permission_policy(context.actor.workspace_id).custom_rules.get(WEB_OPEN_DESCRIPTOR_REF) == "deny"):
                return False
            ref = WEB_OPEN_DESCRIPTOR_REF
        return ref in self._visible_refs(context.actor, tool=True)

    def _attachment_input(self, context: _BindingContext, attachment_id: str):
        if not valid_object_id(attachment_id) or self._resolve_attachment_input is None:
            raise FrameworkError("attachment_denied")
        with self._guard:
            self._bound_scope(context, "send")
            if not self._feature(context.actor, "attachment.read"):
                raise FrameworkError("attachment_denied")
        value = self._resolve_attachment_input(context.actor, context.scope, attachment_id)
        with self._guard:
            self._bound_scope(context, "send")
        return value

    def _context(self, context: _BindingContext, max_bytes: int) -> tuple[tuple[str, str], ...]:
        with self._guard:
            self._bound_scope(context, "send")
            try:
                return self._history.context_messages(context.history_id, max_bytes)
            except STORAGE_FAILURES as error:
                raise FrameworkError("history_unavailable") from error

    def _read_queue(self, context: _BindingContext) -> dict:
        with self._guard:
            self._bound_scope(context, "read")
            return self._history.queue_snapshot(context.history_id, preview=False)

    def _rollout(self, context: _BindingContext):
        with self._guard:
            self._bound_scope(context, "send")
            try:
                return self._history.rollout_context(context.history_id, authority_revision=context.permission_revision)
            except HistoryError as error:
                if str(error) == "conversation.rollout_too_large":
                    raise FrameworkError("context_history_too_large") from error
                raise FrameworkError("history_unavailable") from error
            except STORAGE_FAILURES as error:
                raise FrameworkError("history_unavailable") from error

    def _publish_live(self, context: _BindingContext, turn_id: str, epoch: str, snapshot: dict | None) -> None:
        with self._changes:
            if snapshot is None:
                previous = self._live_items.get(context.history_id)
                if previous is None or not previous[1] or previous[1][0]["turn_id"] != turn_id or previous[1][0]["turn_epoch"] != epoch:
                    return
                items = ()
            else:
                self._bound_scope(context, "read")
                items = tuple({"turn_id": turn_id, "turn_epoch": epoch, **item} for item in snapshot.values())
                if len(items) > 32 or not all(valid_ledger_event("item.completed", item) for item in items):
                    raise FrameworkError("event_invalid")
            self._live_revision += 1
            self._live_items[context.history_id] = (self._live_revision, items, context if items else None)
            self._live_items.move_to_end(context.history_id)
            while len(self._live_items) > 256:
                expired = next((uid for uid, (_, active, _) in self._live_items.items() if not active), None)
                if expired is None:
                    break
                self._live_items.pop(expired)
            self._changes.notify_all()

    def _receipt(self, context: _BindingContext, request_id: str) -> dict | None:
        with self._guard:
            self._bound_scope(context, "send")
            try:
                _, incomplete, record = self._history.locate(context.history_id, request_id=request_id)
            except STORAGE_FAILURES as error:
                raise FrameworkError("history_unavailable") from error
            if incomplete:
                raise FrameworkError("history_result_unknown")
            if record is None:
                return None
            if record["kind"] == "queue.state":
                if record["payload"]["_receipt_subject"] != context.actor.subject_id:
                    raise FrameworkError("queue_conflict")
                return record["payload"]["_receipt"]
            if record["payload"].get("action") == "context.compact":
                if record["payload"].get("_receipt_subject") != context.actor.subject_id:
                    raise FrameworkError("mutation_conflict")
                return {key: value for key, value in record["payload"].items() if key != "_receipt_subject"}
            if "_continuation_owner" in record["payload"]:
                if record["payload"]["_continuation_owner"] != self._continuation_owner(context):
                    raise FrameworkError("mutation_conflict")
                return {key: value for key, value in record["payload"].items() if key != "_continuation_owner"}
            return record["payload"]

    def _queue_receipt(self, context: _BindingContext, request_id: str) -> dict | None:
        return self._bound_operation_receipt(context, QUEUE_RECEIPT, request_id)

    def _context_receipt(self, context: _BindingContext, request_id: str) -> dict | None:
        return self._bound_operation_receipt(context, CONTEXT_RECEIPT, request_id)

    def _bound_operation_receipt(self, context: _BindingContext, operation: str, request_id: str) -> dict | None:
        with self._guard:
            self._bound_scope(context, "read")
            incomplete, record = self._locate_operation_receipt(context.history_id, request_id)
            if incomplete:
                raise FrameworkError("history_result_unknown")
            return self._project_operation_receipt(operation, context.actor, request_id, record)

    def read_operation_receipt(self, operation: str, request: TurnRequest) -> dict | None:
        """Reconcile the original command without issuing an execution binding or recovering history."""
        if operation not in INTERACTIVE_RECEIPT_OPERATIONS or type(request) is not TurnRequest:
            raise FrameworkError("request_invalid")
        actor = self._actor()
        with self._guard:
            session = self._operation_receipt_scope(actor, request)
            if session.conversation_id in self._unknown_history:
                return None
        # A cold index may scan the conversation. Do not hold the workspace
        # owner lock over that read, and recheck authority before disclosure.
        incomplete, record = self._locate_operation_receipt(request.conversation_id, request.request_id)
        with self._guard:
            current = self._operation_receipt_scope(actor, request)
            if (current.agent_uid, current.owner_id, current.owner_epoch, current.permission_revision) != (
                session.agent_uid, session.owner_id, session.owner_epoch, session.permission_revision,
            ):
                raise FrameworkError("binding_denied")
            if incomplete or current.conversation_id in self._unknown_history:
                return None
            return self._project_operation_receipt(operation, actor, request.request_id, record)

    def _operation_receipt_scope(self, actor: FrameworkActor, request: TurnRequest) -> SessionRecord:
        self._open()
        if (self._actor() != actor or (self._resolve_bound_actor is not None
                and self._resolve_bound_actor(actor.subject_id, actor.workspace_id) != actor)):
            raise FrameworkError("actor_denied")
        _, session = self._session(actor, request.project_id, request.conversation_id, "read")
        return session

    def _locate_operation_receipt(self, conversation_id: str, request_id: str) -> tuple[bool, dict | None]:
        try:
            _, incomplete, record = self._history.locate(conversation_id, request_id=request_id)
        except STORAGE_FAILURES as error:
            raise FrameworkError("history_unavailable") from error
        return incomplete, record

    @staticmethod
    def _project_operation_receipt(operation: str, actor: FrameworkActor, request_id: str, record: dict | None) -> dict | None:
        if record is None or record["payload"].get("_receipt_subject") != actor.subject_id:
            return None
        payload = record["payload"]
        if operation == QUEUE_RECEIPT and record["kind"] == "queue.state":
            receipt = payload.get("_receipt")
        elif operation == CONTEXT_RECEIPT and record["kind"] == "turn.command" and payload.get("action") == "context.compact":
            receipt = {key: value for key, value in payload.items() if key != "_receipt_subject"}
        else:
            return None
        if (type(receipt) is not dict or receipt.get("request_id") != request_id
                or type(receipt.get("request_sha256")) is not str
                or re.fullmatch(r"[a-f0-9]{64}", receipt["request_sha256"]) is None):
            return None
        return receipt

    def _read_provider_protocol(self, context: _BindingContext, model_ref, route, ids):
        with self._guard:
            if self._authorize(context, "model", model_ref, None) is not True:
                raise FrameworkError("binding_denied")
            try:
                return self._provider_protocol.read(context.history_id, route=route, authority=context.permission_revision, item_ids=ids)
            except STORAGE_FAILURES as error:
                raise FrameworkError("provider_protocol_unavailable") from error

    def _write_provider_protocol(self, context: _BindingContext, model_ref, route, uid, material):
        with self._guard:
            if self._authorize(context, "model", model_ref, None) is not True:
                raise FrameworkError("binding_denied")
            try:
                self._provider_protocol.put(context.history_id, route=route, authority=context.permission_revision,
                                            uid=uid, material=material)
            except STORAGE_FAILURES as error:
                raise FrameworkError("provider_protocol_unavailable") from error

    def _append(self, conversation_id: str, event_id: str, kind: str, payload: dict, *, allow_replay=True) -> int:
        if conversation_id in self._unknown_history:
            raise FrameworkError("history_result_unknown")
        try:
            sequence, incomplete, existing = self._history.locate(conversation_id, event_id=event_id)
            if incomplete:
                self._unknown_history.add(conversation_id)
                raise FrameworkError("history_result_unknown")
            if existing is not None:
                if existing["kind"] != kind or canonical(existing["payload"]) != canonical(payload):
                    raise FrameworkError("event_conflict")
                if not allow_replay:
                    raise FrameworkError("agent_effect_repeated")
                return existing["sequence"]
            result = self._history.append(conversation_id, event_id=event_id, kind=kind,
                                          payload=payload, expected_sequence=sequence)
        except HistoryWriteUnknown as error:
            self._unknown_history.add(conversation_id)
            raise FrameworkError("history_result_unknown") from error
        except STORAGE_FAILURES as error:
            raise FrameworkError("history_unavailable") from error
        self._changes.notify_all()
        return result["sequence"]

    def _runtime_session(self, context: _BindingContext) -> SessionRecord:
        """Fence the record owner even when an admitted effect is settling after revoke."""
        self._open()
        session = self._catalog.state.sessions.get(context.scope.conversation_id)
        if (session is None or session.state != "open" or session.project_id != context.scope.project_id
                or session.agent_uid != context.root_agent_uid or session.owner_epoch != context.scope.owner_epoch):
            raise FrameworkError("binding_denied")
        self._bound_agent(context, session)
        return session

    def _runtime_event(self, context: _BindingContext, event_id: str, kind: str, payload: dict) -> int:
        if kind not in _RUNTIME_EVENTS or type(payload) is not dict:
            raise FrameworkError("event_invalid")
        if kind == "sequence.state" and (payload.keys() != {"turn_id", "turn_epoch", "state"}
                or not valid_object_id(payload["turn_id"]) or not valid_object_id(payload["turn_epoch"])
                or payload["state"] not in ("available", "disabled", "unavailable")):
            raise FrameworkError("event_invalid")
        if MCP_HISTORY_FIELD in payload and (kind != "effect.state" or payload.get("state") != "dispatching"
                or not valid_object_id(payload.get("turn_id")) or not valid_object_id(payload.get("turn_epoch"))
                or re.fullmatch(r"attempt-[a-f0-9]{32}", str(payload.get("effect_id"))) is None
                or not _interactive_history_binding_valid(payload[MCP_HISTORY_FIELD])):
            raise FrameworkError("event_invalid")
        if EDIT_HISTORY_FIELD in payload and (context.child is not None or context.control_subject is not None
                or MCP_HISTORY_FIELD in payload or kind != "effect.state" or payload.get("state") != "dispatching"
                or not valid_object_id(payload.get("turn_id")) or not valid_object_id(payload.get("turn_epoch"))
                or re.fullmatch(r"attempt-[a-f0-9]{32}", str(payload.get("effect_id"))) is None
                or not valid_edit_history(payload[EDIT_HISTORY_FIELD])):
            raise FrameworkError("event_invalid")
        if kind in _LEDGER_EVENTS and not valid_ledger_event(kind, payload):
            raise FrameworkError("event_invalid")
        if kind in _ROLLOUT_EVENTS and (not valid_rollout_event(kind, payload)
                or payload["authority_revision"] != context.permission_revision):
            raise FrameworkError("event_invalid")
        if kind == "queue.state" and (context.child is not None or "timing" in payload or not validate_queue_event(payload)):
            raise FrameworkError("event_invalid")
        if "timing" in payload:
            lane = ({} if context.child is None else {"lane_agent_uid": context.agent_uid,
                "parent_turn_id": context.child.execution.ancestors[-1].turn_id})
            if kind != "effect.state" or not valid_effect_timing(event_id, payload, lane):
                raise FrameworkError("event_invalid")
        with self._guard:
            self._runtime_session(context)
            if context.control_current is not None and (kind == "turn.command" or (
                    kind == "queue.state" and ("_receipt" in payload or "_entry" in payload))):
                if context.control_current() is not True:
                    raise FrameworkError("beichen_control_denied")
            if "plugin_notices" in payload or "_plugin_notice_subject" in payload:
                notices = payload.get("plugin_notices")
                payload = {key: value for key, value in payload.items() if key not in {"plugin_notices", "_plugin_notice_subject"}}
                if self._plugins is not None:
                    try:
                        checked = self._plugins.current_notice_metadata(context, kind, payload, notices)
                        if checked:
                            payload.update(plugin_notices=checked, _plugin_notice_subject=context.actor.subject_id)
                    except Exception:
                        pass  # Optional plugin metadata never prevents the core append.
            if kind in {"turn.command", "queue.state"} or (kind == "effect.state" and payload.get("state") == "dispatching"):
                self._bound_scope(context, "send")
            if kind == "turn.command" and "continuation_of" in payload:
                candidate = (self._history.continuation_candidate(context.history_id, self._continuation_owner(context))
                             if self._direct_user_context(context) and payload.get("action") == "start" else None)
                if candidate is None or payload["continuation_of"] != {key: candidate[key] for key in ("turn_id", "turn_epoch")}:
                    raise FrameworkError("binding_denied")
                payload = {**payload, "_continuation_owner": self._continuation_owner(context)}
            if kind == "turn.state" and payload.get("continuable") is True:
                if payload.get("state") != "failed" or not self._direct_user_context(context):
                    raise FrameworkError("binding_denied")
                payload = {**payload, "_continuation_owner": self._continuation_owner(context)}
            if kind == "rollout.compacted":
                self._bound_scope(context, "send")
            if kind == "queue.state":
                queue = self._history.queue_snapshot(context.history_id, preview=True)
                if payload["revision"] != queue["revision"] + 1:
                    raise FrameworkError("queue_conflict")
                if "_entry" in payload and payload["_entry"]["_owner"] != {
                    "subject_id": context.actor.subject_id, "owner_epoch": context.agent_owner_epoch,
                    "revision": context.permission_revision,
                }:
                    raise FrameworkError("binding_denied")
                if "_receipt" in payload and payload["_receipt_subject"] != context.actor.subject_id:
                    raise FrameworkError("binding_denied")
                if payload["paused"] and not payload["entries"]:
                    # A late interrupt settlement must not pause a just-drained queue again.
                    payload = {**payload, "paused": False}
                segments = queue_wait_facts(queue, payload, lambda uid: self._history.timing_segment(context.history_id, uid))
                if segments:
                    payload = {**payload, "timing": segments}
            if kind == "turn.command" and payload.get("action") == "context.compact" and (
                    context.child is not None or payload.get("_receipt_subject") != context.actor.subject_id):
                raise FrameworkError("binding_denied")
            if context.child is not None:
                child = context.child
                if kind == "turn.command":
                    if (not self._agent_effects.may_admit(context) or payload.get("action") != "start"
                            or payload.get("request_id") != child.request_id
                            or not valid_object_id(payload.get("turn_id"))):
                        raise FrameworkError("binding_denied")
                    sequence = self._append(context.history_id, event_id, kind, payload)
                    child.turn_id = payload["turn_id"]
                    return sequence
                if child.turn_id is None or payload.get("turn_id") != child.turn_id:
                    raise FrameworkError("binding_denied")
            sequence = self._append(context.history_id, event_id, kind, payload)
            if (kind == "turn.command" and payload.get("action") == "steer" and payload.get("disposition") == "queued"
                    and not self._direct_user_context(context)):
                # Do not let a delegated steer borrow a local turn's remembered directory access.
                agent = self._agents.owner_record(context.agent_uid)
                if agent is not None and agent.turn_id is not None and agent.turn_id == payload.get("turn_id"):
                    self._scope_grant_steers[context.agent_uid] = agent.turn_id
            return sequence

    def _recover_history(self, session: SessionRecord) -> None:
        self._recover_history_id(session.conversation_id, direct=True)

    def _recover_direct_effects(self, uid: str) -> None:
        # The history index exposes a pending flag, not the effect identities.
        cursor = 0
        pending: dict[str, tuple[str, dict]] = {}
        while True:
            page = self._history.read(uid, after_sequence=cursor)
            if page.tail_incomplete:
                self._unknown_history.add(uid)
                raise FrameworkError("history_result_unknown")
            for event in page.events:
                if event["kind"] != "effect.state":
                    continue
                payload = event["payload"]
                effect_id, state = payload.get("effect_id"), payload.get("state")
                if type(effect_id) is not str:
                    continue
                if state in ("dispatching", "unknown"):
                    turn = {key: payload[key] for key in ("turn_id", "turn_epoch") if valid_object_id(payload.get(key))}
                    pending[effect_id] = (event["event_id"], turn)
                elif state in ("observed", "resolved"):
                    pending.pop(effect_id, None)
            if not page.has_more:
                break
            cursor = page.next_sequence
        for effect_id, (event_id, turn) in pending.items():
            self._append(uid, digest(["conversation.framework.recovered_effect", event_id])[:32], "effect.state", {
                **turn, "effect_id": effect_id, "state": "resolved", "physical_outcome": "unknown",
                "result_delivery": "unconfirmed", "code": "conversation.framework.reopened_without_execution"})

    def _recover_history_id(self, uid: str, *, direct: bool = False) -> None:
        if uid in self._recovered or uid in self._unknown_history:
            return
        try:
            _, incomplete, _ = self._history.locate(uid)
            if incomplete:
                self._unknown_history.add(uid)
                return
            for segment in self._history.open_timing(uid):
                fact = recover_timing(segment)
                self._append(uid, segment_event_id(fact), TIMING_EVENT, fact)
            if direct:
                if self._history.pending_effects(uid):
                    self._recover_direct_effects(uid)
                queue = self._history.queue_snapshot(uid, preview=True)
                if queue["entries"] or queue["paused"]:
                    self._append(uid, digest(["conversation.framework.recovered_queue", queue["revision"]])[:32],
                                 "queue.state", queue_event(queue, [], paused=False))
            for pending in self._history.pending_approval_events(uid):
                self._append(uid, digest(["expired", pending["approval_id"]])[:32], "approval.resolved", {
                    **{key: pending[key] for key in ("approval_id", "action_sha256", "permission_revision", "turn_id", "turn_epoch")
                       if key in pending}, "status": "expired"})
            for turn_id, epoch, state in self._history.unresolved_turns(uid):
                terminal = "interrupted" if state in ("queued", "waiting_approval") else "unknown"
                self._append(uid, digest(["recovered", turn_id, epoch])[:32], "turn.state", {
                    "turn_id": turn_id, "turn_epoch": epoch, "state": terminal,
                    "code": "conversation.framework.reopened_without_execution"})
            self._recovered.add(uid)
        except STORAGE_FAILURES as error:
            raise FrameworkError("history_unavailable") from error

    def read_events(self, project_id: str, conversation_id: str, *, after_sequence: int = 0, limit: int = 50,
                    wait_ms: int = 0, cancelled=None, after_live_revision: int | None = None) -> dict:
        if type(wait_ms) is not int or not 0 <= wait_ms <= 1000:
            raise FrameworkError("request_invalid")
        actor = self._actor()
        deadline = monotonic() + wait_ms / 1000
        with self._changes:
            while True:
                self._open()
                if self._actor() != actor or (cancelled is not None and cancelled.is_set()):
                    raise FrameworkError("read_cancelled")
                project, session = self._session(actor, project_id, conversation_id, "read")
                self._recover_history(session)
                try:
                    page = self._history.read(conversation_id, after_sequence=after_sequence, limit=limit)
                    projected_events = page.events
                    if not project.logical and page.events:
                        from .project_archive_chats import project_legacy_singletons
                        projected_events = project_legacy_singletons(self._history, conversation_id, page)
                except HistoryError as error:
                    if str(error) == "conversation.cursor_ahead":
                        raise FrameworkError("cursor_invalid") from error
                    raise FrameworkError("history_unavailable") from error
                except STORAGE_FAILURES as error:
                    raise FrameworkError("history_unavailable") from error
                remaining = deadline - monotonic()
                live_revision, live_items, live_context = self._live_items.get(conversation_id, (0, (), None))
                if live_context is not None:
                    try:
                        self._bound_scope(live_context, "send")
                    except (FrameworkError, *STORAGE_FAILURES, AgentConflict):
                        # Clear the stale projection even before the physical worker
                        # observes revocation and returns its terminal signal.
                        self._live_revision += 1
                        live_revision, live_items = self._live_revision, ()
                        self._live_items[conversation_id] = (live_revision, live_items, None)
                if (page.events or page.has_more or page.tail_incomplete or remaining <= 0
                        or (after_live_revision is not None and after_live_revision != live_revision)):
                    can_approve = self._session_allowed(actor, project, session, "approve")
                    events = []
                    for event in projected_events:
                        private_receipts = {MCP_HISTORY_FIELD, EDIT_HISTORY_FIELD, "_sequence_mcp_receipt_sha256",
                                            "_sequence_edit_receipt_sha256", WINDOW_NOTE_FENCE_FIELD,
                                            WINDOW_NOTE_RECEIPT_FIELD, "_continuation_owner",
                                            "_continuation_reply_errors", "_continuation_prompt"}
                        if private_receipts.intersection(event["payload"]):
                            event = {**event, "payload": {key: value for key, value in event["payload"].items()
                                if key not in private_receipts}}
                        if "_plugin_notice_subject" in event["payload"]:
                            source = event["payload"]["_plugin_notice_subject"]
                            keep = source == actor.subject_id and self._feature(actor, "plugin.read")
                            event = {**event, "payload": {key: value for key, value in event["payload"].items()
                                if key != "_plugin_notice_subject" and (key != "plugin_notices" or keep)}}
                        if event["kind"] in _ROLLOUT_EVENTS:
                            event = {**event, "payload": {}}  # Keep the public cursor contiguous.
                        if event["kind"] == "queue.state":
                            event = {**event, "payload": queue_notification(event["payload"])}
                        if event["kind"] == "turn.command" and event["payload"].get("action") == "context.compact":
                            event = {**event, "payload": {key: value for key, value in event["payload"].items()
                                                         if key != "_receipt_subject"}}
                        if event["kind"] == "approval.requested":
                            pending = self._approvals.get(event["payload"].get("approval_id"))
                            if not can_approve or (pending is not None and pending.context.actor.subject_id != actor.subject_id
                                                   and not actor.core_admin):
                                event = {**event, "payload": {**event["payload"], "preview": {}}}
                        events.append(self._project_timing(actor, session, event))
                    can_continue = (not page.has_more and self._session_allowed(actor, project, session, "send")
                        and self._history.continuation_candidate(conversation_id, self._continuation_stamp(
                            actor, project_id, conversation_id, session.agent_uid, session.owner_epoch)) is not None)
                    return {"events": events, "next_sequence": page.next_sequence,
                            "has_more": page.has_more, "tail_incomplete": page.tail_incomplete,
                            "queue": self._history.queue_snapshot(conversation_id, preview=True),
                            "live_revision": live_revision, "live_items": list(live_items), "can_continue": can_continue}
                self._changes.wait(timeout=remaining)

    def _project_timing(self, actor, session, event):
        payload = event["payload"]
        if event["kind"] != TIMING_EVENT and "timing" not in payload:
            return event
        facts = timing_facts(event["kind"], payload)
        for fact in facts:
            child_uid = fact.get("lane_agent_uid")
            if child_uid is None:
                continue
            allowed = False
            if self._feature(actor, "agent.read"):
                try:
                    caller = self._agents.owner_record(session.agent_uid)
                    if caller is not None and self._agents.owner_root(child_uid).uid == caller.uid:
                        with self._agent_actor(actor, caller) as acting:
                            self._agents.authorize_read(actor=acting, target_uid=child_uid)
                        allowed = True
                except (AgentConflict, AgentDenied):
                    pass
            if not allowed:
                safe = {} if event["kind"] == TIMING_EVENT else {key: value for key, value in payload.items() if key != "timing"}
                return {**event, "payload": safe}
        return event

    @contextmanager
    def _agent_actor(self, actor: FrameworkActor, record: AgentRecord | None = None):
        acting = AgentActor(actor.subject_id, self._agents.runtime_epoch,
                           record.uid if record else None, record.owner_epoch if record else None,
                           record.turn_id if record else None)
        self._agent_actors[id(acting)] = actor
        try:
            yield acting
        finally:
            self._agent_actors.pop(id(acting), None)

    def _agent_access(self, acting: AgentActor, target: AgentRecord, operation: str) -> bool:
        actor = self._agent_actors.get(id(acting))
        if actor is None or acting.subject_id != actor.subject_id:
            return False
        project = self._catalog.state.projects.get(target.project_id)
        if project is None or project.deleting or actor.workspace_id != project.workspace_id:
            return False
        try:
            root = self._agents.owner_root(target.uid) if target.manager_uid is not None else target
        except AgentDenied:
            # A proposed child is not published yet. Its parent supplies the scope.
            if operation != "spawn" or target.manager_uid is None:
                return False
            root = self._agents.owner_root(target.manager_uid)
        session = next((record for record in self._catalog.state.sessions.values() if record.agent_uid == root.uid), None)
        if session is None or session.project_id != project.project_id:
            return False
        if operation == "create":
            return session.state == "preparing" and session.owner_id == actor.subject_id and self._feature(actor, "session.create")
        if session.state != "open" or not self._session_allowed(actor, project, session, "read"):
            return False
        right = {"read": "read", "message": "send", "spawn": "send", "begin_turn": "send",
                 "manage": "manage", "accept_transfer": "manage"}.get(operation)
        return right is not None and self._session_allowed(actor, project, session, right)

    def _transition(self, context: _BindingContext, turn_id: str, state: str) -> None:
        finished = []
        with self._guard:
            self._runtime_session(context)
            agent = self._agents.owner_record(context.agent_uid)
            if agent is None:
                raise FrameworkError("agent_source_unavailable")
            mapped = _ACTIVE_STATES.get(state) or _SETTLED_STATES.get(state)
            if mapped is None:
                raise FrameworkError("event_invalid")
            try:
                if mapped is AgentState.QUEUED and agent.turn_id is None:
                    self._bound_scope(context, "send")
                    manager = agent if context.child is None else self._agent_effects.sponsor(context, turn_id)
                    with self._agent_actor(context.actor, manager) as acting:
                        self._agents.begin_turn(actor=acting, target_uid=agent.uid, turn_id=turn_id,
                            expected_epoch=agent.owner_epoch, expected_last_turn_id=agent.last_turn_id)
                elif agent.turn_id == turn_id and agent.state in ACTIVE:
                    self._agents.advance_turn(uid=agent.uid, turn_id=turn_id, state=mapped,
                        runtime_epoch=self._agents.runtime_epoch, expected_epoch=agent.owner_epoch)
                else:
                    raise FrameworkError("turn_stale")
            except (AgentConflict, AgentDenied, *STORAGE_FAILURES) as error:
                raise FrameworkError("turn_result_unknown") from error
            if state in _SETTLED_STATES and self._scope_grant_steers.get(context.agent_uid) == turn_id:
                self._scope_grant_steers.pop(context.agent_uid)
            if state in _SETTLED_STATES or state == "cancelling":
                self._agent_effects.finish_turn(context.agent_uid, turn_id, preserve_sent_offers=state == "completed")
                for approval in tuple(self._approvals.values()):
                    if approval.context.agent_uid == context.agent_uid and approval.turn_id == turn_id:
                        reason = "expired" if monotonic() >= approval.deadline else "stopped"
                        if self._finish_approval_locked(approval, reason):
                            finished.append(approval)
        for approval in finished:
            self._signal_decision(approval, False)

    def set_grant(self, *, project_id: str, subject_id: str, rights: frozenset[str],
                  expected_revision: int, conversation_id: str | None = None,
                  registered_actor: FrameworkActor | None = None, invalidate: bool = True) -> None:
        """Host-only explicit grant update, not a public identity or administration command."""
        actor = self._actor()
        with self._guard:
            self._open()
            if not actor.core_admin or type(rights) is not frozenset:
                raise FrameworkError("grant_denied")
            if rights:
                target = registered_actor
                if target is None and self._resolve_bound_actor is not None:
                    target = self._resolve_bound_actor(subject_id, actor.workspace_id)
                if type(target) is not FrameworkActor or target.subject_id != subject_id or target.workspace_id != actor.workspace_id:
                    raise FrameworkError("grant_denied")
            if conversation_id is None:
                project = self._project(actor, project_id, "manage")
                if project.logical or not rights <= {"read", "create_session", "manage"}:
                    raise FrameworkError("grant_denied")
                collection, record = "projects", project
            else:
                _, session = self._session(actor, project_id, conversation_id, "manage")
                if not rights <= {"read", "send", "manage", "approve"}:
                    raise FrameworkError("grant_denied")
                collection, record = "sessions", session
            if type(expected_revision) is not int or record.revision != expected_revision:
                raise FrameworkError("revision_conflict")
            grants = dict(record.grants)
            if rights:
                grants[subject_id] = sorted(rights)
            else:
                grants.pop(subject_id, None)
            changed = record.model_copy(update={"grants": grants, "revision": record.revision + 1,
                        "permission_revision": record.permission_revision + 1, "updated_at_unix_ms": _now()})
            self._catalog.commit(**{collection: {**getattr(self._catalog.state, collection),
                                                 conversation_id or project_id: changed}})
            self._changes.notify_all()
        if invalidate:
            self._invalidate_stale_approvals(project_id, conversation_id)

    def attachment_scope(self, conversation_id: str, operation: str = "read") -> tuple[FrameworkActor, ConversationScope]:
        actor = self._actor()
        with self._guard:
            self._open()
            record = self._catalog.state.sessions.get(conversation_id)
            if record is None or operation not in {"read", "attach"} or not self._feature(actor, "attachment." + operation):
                raise FrameworkError("attachment_denied")
            project, session = self._session(actor, record.project_id, conversation_id, "read" if operation == "read" else "send")
            return actor, self._scope(actor, project, session)

    def authorize_attachment(self, conversation_id: str, operation: str) -> bool:
        try:
            self.attachment_scope(conversation_id, operation)
        except FrameworkError:
            return False
        return True

    def _agent_history_sources(self, actor: FrameworkActor, records: tuple[AgentRecord, ...]) -> tuple[AgentHistorySource, ...]:
        """Capture exact read scopes under the owner guard, after directory filtering."""
        sources = []
        sessions = {}
        for record in records:
            if record.state in ACTIVE or record.last_turn_id is None:
                continue
            root = self._agents.owner_root(record.uid)
            if root.uid not in sessions:
                sessions[root.uid] = next((item for item in self._catalog.state.sessions.values()
                                           if item.agent_uid == root.uid), None)
            session = sessions[root.uid]
            if session is None or session.project_id != record.project_id:
                continue
            self._session(actor, record.project_id, session.conversation_id, "read")
            history_id = session.conversation_id if record.uid == root.uid else record.uid
            sources.append(AgentHistorySource(record, history_id, root.uid, session.owner_epoch))
        return tuple(sources)

    def _agent_page(self, actor: FrameworkActor, project_id: str, conversation_id: str, *,
                    cursor: str | None, limit: int, issue_cursor: bool):
        self._open()
        if self._actor() != actor:
            raise FrameworkError("actor_denied")
        _, session = self._session(actor, project_id, conversation_id, "read")
        if not self._feature(actor, "agent.read"):
            raise FrameworkError("agent_denied")
        record = self._agents.owner_record(session.agent_uid)
        if record is None:
            raise FrameworkError("agent_source_unavailable")
        with self._agent_actor(actor, record) as acting:
            return self._agents.view(actor=acting, limit=limit, cursor=cursor, issue_cursor=issue_cursor)

    def agent_view(self, project_id: str, conversation_id: str, *, cursor: str | None = None,
                   limit: int = 50) -> dict:
        actor = self._actor()
        try:
            with self._guard:
                page = self._agent_page(actor, project_id, conversation_id, cursor=cursor,
                                        limit=limit, issue_cursor=False)
                sources = self._agent_history_sources(actor, page.records)
            observed = read_agent_outcomes(self._history, sources)
            with self._guard:
                page = self._agent_page(actor, project_id, conversation_id, cursor=cursor,
                                        limit=limit, issue_cursor=True)
                current = current_agent_outcomes(observed, self._agent_history_sources(actor, page.records))
                return page.model_data(state_for=lambda record: projected_agent_state(record, current))
        except (AgentConflict, AgentDenied) as error:
            raise FrameworkError("agent_view_unavailable") from error

    def _agent_context_source(self, context, turn_id):
        from .tools import AGENT_DESCRIPTOR_REF
        self._bound_scope(context, "send")
        if (not self._feature(context.actor, "agent.read") or AGENT_DESCRIPTOR_REF not in context.tool_refs
                or not self._tool_ref_current(context, AGENT_DESCRIPTOR_REF)):
            return None
        record = self._agents.owner_record(context.agent_uid)
        if record is None or record.turn_id != turn_id or record.state not in ACTIVE:
            return None
        policy, _ = self._tool_policy(context, AGENT_DESCRIPTOR_REF, {"action": "view"})
        return record if self._tool_approval_mode(context.scope.permission_mode, policy, context=context) == "allow" else None

    def _read_agent_context(self, context, turn_id, previous):
        from core.yichen_llm_workbench.v2.agent_runtime.agent_context import agent_context_page, render_agent_context

        def visible():
            record = self._agent_context_source(context, turn_id)
            if record is None:
                return None
            with self._agent_actor(context.actor, record) as acting:
                page, manager = agent_context_page(self._agents, acting)
            records = page.records if manager is None else (*page.records, manager)
            return acting, page, manager, self._agent_history_sources(context.actor, records)

        try:
            with self._guard:
                snapshot = visible()
                if snapshot is None:
                    return None
            observed = read_agent_outcomes(self._history, snapshot[3])
            with self._guard:
                latest = visible()
                if latest is None or latest[0] != snapshot[0]:
                    return None
                acting, page, manager, sources = latest
                current = current_agent_outcomes(observed, sources)
                return render_agent_context(acting, page, manager, previous=previous,
                    state_for=lambda record: projected_agent_state(record, current))
        except (FrameworkError, AgentConflict, AgentDenied, *STORAGE_FAILURES):
            return None  # A stale relationship projection cannot be sent.

    def _verify_agent_context(self, context, turn_id, previous):
        from .tools import AGENT_DESCRIPTOR_REF
        with self._guard:
            try:
                self._bound_scope(context, "send")
                if (not self._feature(context.actor, "agent.read") or AGENT_DESCRIPTOR_REF not in context.tool_refs
                        or not self._tool_ref_current(context, AGENT_DESCRIPTOR_REF)):
                    return False
                source = self._agents.owner_record(context.agent_uid)
                if source is None or source.turn_id != turn_id or source.state not in ACTIVE:
                    return False
                policy, _ = self._tool_policy(context, AGENT_DESCRIPTOR_REF, {"action": "view"})
                if self._tool_approval_mode(context.scope.permission_mode, policy, context=context) != "allow":
                    return False
                from core.yichen_llm_workbench.v2.agent_runtime.agent_context import validate_agent_context
                with self._agent_actor(context.actor, source) as acting:
                    return validate_agent_context(self._agents, acting, previous)
            except (FrameworkError, AgentConflict, AgentDenied, *STORAGE_FAILURES):
                return False

    @staticmethod
    def _checked_arguments(value: dict) -> bytes:
        stack = [(value, 0)]
        count = 0
        while stack:
            item, depth = stack.pop()
            count += 1
            if depth > 24 or count > 4096:
                raise FrameworkError("approval_action_invalid")
            if type(item) is dict:
                if any(type(key) is not str for key in item):
                    raise FrameworkError("approval_action_invalid")
                stack.extend((child, depth + 1) for child in item.values())
            elif type(item) is list:
                stack.extend((child, depth + 1) for child in item)
            elif type(item) not in (str, bool, int, float, type(None)):
                raise FrameworkError("approval_action_invalid")
        try:
            value_bytes = canonical(value)
        except (TypeError, ValueError, RecursionError) as error:
            raise FrameworkError("approval_action_invalid") from error
        if len(value_bytes) > _APPROVAL_MAX_BYTES:
            raise FrameworkError("approval_action_invalid")
        return value_bytes

    def _tool_policy(self, context: _BindingContext, ref: str, arguments: dict) -> tuple[ToolCapability, str]:
        policy, action_sha = self._owner_tool_policy(context, ref, arguments)
        if context.scope.permission_mode == "custom" and policy.disposition != "denied":
            with self._guard:
                chosen = self._workspace_permission_policy(context.actor.workspace_id).custom_rules.get(ref)
            if chosen is not None:
                # Keep the exact owner's hard denials and mandatory human gate.
                policy = replace(policy, custom=chosen)
        return self._review_risk_policy(context, policy, action_sha)

    def _review_risk_policy(self, context, policy, action_sha):
        if (policy.disposition == "denied" or (context.scope.permission_mode != "auto_review"
                and not (context.scope.permission_mode == "custom" and policy.custom == "auto_review"))):
            return policy, action_sha
        settings = self._workspace_permission_policy(context.actor.workspace_id)
        level = policy.review_risk or "unknown"
        reason = policy.review_risk_reason or "effect_scope_not_classified"
        preview = dict(policy.preview or {"operation": "tool"})
        preview["review_risk"] = {"level": level, "reason": reason}
        return replace(policy, preview=preview, review_risk=level, review_risk_reason=reason,
            review_risk_revision=settings.review_risk_revision), action_sha

    def _owner_tool_policy(self, context: _BindingContext, ref: str, arguments: dict) -> tuple[ToolCapability, str]:
        self._checked_arguments(arguments)
        action_sha = digest(["tool", ref, arguments, context.actor.subject_id,
                             context.scope.project_id, context.scope.conversation_id, context.agent_uid,
                             context.agent_owner_epoch])
        from .tools import AGENT_DESCRIPTOR_REF, PLUGIN_SKILL_DESCRIPTOR_REF, SIBLING_CREATE_DESCRIPTOR_REF, plugin_skill_args, sibling_title
        from core.yichen_llm_workbench.v2.plugins.mcp_host import is_plugin_mcp_ref
        from core.yichen_llm_workbench.v2.task_runtime_web_body import WEB_BODY_DESCRIPTOR_REF, valid_web_body_arguments
        if is_plugin_mcp_ref(ref):
            return self._plugin_mcp_policy(context, ref, arguments), action_sha
        if ref == AGENT_DESCRIPTOR_REF:
            return self._agent_effects.policy(context, arguments), action_sha
        if ref == WEB_BODY_DESCRIPTOR_REF:
            # Opening the public URL still has its own network approval. This
            # local operation is confined to the already disclosed live turn.
            if valid_web_body_arguments(arguments):
                return ToolCapability("covered", preview={"operation": "web_body"}, custom="allow",
                    effect_revision=WEB_BODY_DESCRIPTOR_REF, review_risk="low",
                    review_risk_reason="authorized_web_content"), action_sha
            return ToolCapability("denied"), action_sha
        if ref == PLUGIN_SKILL_DESCRIPTOR_REF:
            skill_ref, _ = plugin_skill_args(arguments)
            if self._plugins is not None and self._plugins.has_skill(context, skill_ref):
                return ToolCapability("covered", preview={"operation": "plugin_skill_resource"},
                    custom="allow", effect_revision="conversation.plugin.skill.v1", review_risk="low",
                    review_risk_reason="installed_content_read"), action_sha
            return ToolCapability("denied"), action_sha
        if ref == SIBLING_CREATE_DESCRIPTOR_REF:
            title = sibling_title(arguments)
            try:
                with self._guard:
                    project, session = self._sibling_target(context)
            except FrameworkError as error:
                if error.code in {"conversation.framework." + reason for reason in
                                  ("actor_denied", "session_denied", "binding_denied", "sibling_create_denied")}:
                    return ToolCapability("denied"), action_sha
                raise
            custom = "deny"
            owner_revision = ""
            requires_human = False
            if context.scope.permission_mode == "custom" and self._policy_capability is not None:
                owner_policy = self._policy_capability(context.actor, context.scope, ref, deepcopy(arguments))
                self._validate_tool_policy(owner_policy)
                owner_revision = owner_policy.effect_revision
                requires_human = owner_policy.requires_human_approval
                if owner_policy.disposition != "denied":
                    custom = owner_policy.custom
            return ToolCapability("covered" if context.scope.permission_mode == "auto_review" else "approvable",
                preview={"title": title, "target": "new_logical_project" if project.logical else "same_project",
                         "permission_mode": context.scope.permission_mode}, custom=custom,
                effect_revision=digest(["conversation.create-sibling.v1", owner_revision]),
                review_risk="medium", review_risk_reason="create_conversation",
                requires_human_approval=requires_human), action_sha
        policy = self._policy_capability(context.actor, context.scope, ref, deepcopy(arguments))
        self._validate_tool_policy(policy)
        return policy, action_sha

    @staticmethod
    def _validate_tool_policy(policy: ToolCapability) -> None:
        if (type(policy) is not ToolCapability or policy.disposition not in {"denied", "covered", "approvable"}
                or type(policy.effect_revision) is not str or len(policy.effect_revision) > 256
                or type(policy.requires_human_approval) is not bool
                or (policy.hard_deny_reason is not None and (policy.disposition != "denied"
                    or type(policy.hard_deny_reason) is not str or policy.hard_deny_reason not in HARD_DENIAL_REASONS))
                or (policy.review_risk is not None and (type(policy.review_risk) is not str
                    or policy.review_risk not in {"low", "medium", "high", "unknown"}))
                or (policy.review_risk_reason is not None and (
                    type(policy.review_risk_reason) is not str or not policy.review_risk_reason.isidentifier()
                    or len(policy.review_risk_reason) > 80))
                or policy.review_risk_revision is not None
                or policy.custom not in {"deny", "allow", "user_approval", "auto_review"}):
            raise FrameworkError("effect_policy_unavailable")

    def _tool_approval_mode(self, permission_mode: str, policy: ToolCapability, *, context=None) -> str:
        if policy.disposition == "denied" or (permission_mode == "custom" and policy.custom == "deny"):
            return "deny"
        if policy.requires_human_approval:
            return "user_approval"
        if policy.review_risk_revision is not None:
            if context is None:
                return "deny"
            settings = self._workspace_permission_policy(context.actor.workspace_id)
            if settings.review_risk_revision != policy.review_risk_revision:
                return "deny"
            return getattr(settings.review_risk_rules, policy.review_risk)
        if permission_mode == "custom":
            return policy.custom
        if policy.disposition == "covered" or permission_mode == "full":
            return "allow"
        return permission_mode

    @staticmethod
    def _effect_approval_revision(policy):
        if policy.review_risk_revision is None:
            return policy.effect_revision
        return digest([policy.effect_revision, policy.review_risk_revision, policy.review_risk, policy.review_risk_reason])

    def _approval_model(self, context: _BindingContext) -> str:
        model = (self._approval_model_ref(context.actor, context.scope)
                 if self._approval_model_ref is not None and (
                     self._review_action is not None or self._review_observed_action is not None) else None)
        if type(model) is not str or not model or len(model) > 256:
            raise FrameworkError("approval_model_unavailable")
        return model

    @contextmanager
    def _approval_admission(self):
        finished = []
        try:
            with self._guard:
                yield finished
        finally:
            for pending in finished:
                self._signal_decision(pending, False)

    def _authorize_tool(self, context: _BindingContext, ref: str, arguments: dict):
        # Resource owners may take their own locks and consult our scope. Never
        # hold the directory lock while asking them for an effect projection.
        policy, action_sha = self._tool_policy(context, ref, arguments)
        if policy.disposition == "denied":
            return (False if policy.hard_deny_reason is None else
                    self._hard_deny_tool(context, ref, action_sha, policy))
        mode = self._tool_approval_mode(context.scope.permission_mode, policy, context=context)
        review_model = None
        if mode == "auto_review":
            try:
                review_model = self._approval_model(context)
            except Exception:
                # An unavailable reviewer cannot veto an otherwise approvable action.
                pass
        with self._approval_admission() as finished:
            project, session = self._bound_scope(context, "send")
            if (not self._tool_ref_current(context, ref) or mode == "deny"
                    or mode != self._tool_approval_mode(context.scope.permission_mode, policy, context=context)):
                return False
            if mode == "allow":
                from .sequence_effect_lease import _capture_owner_allow
                _capture_owner_allow(self, context, ref, arguments, policy, action_sha)
                return True
            human_required = mode == "user_approval" or (mode == "auto_review" and review_model is None)
            if human_required and not self._session_allowed(context.actor, project, session, "approve"):
                return False
            if type(policy.preview) is not dict or not policy.preview:
                raise FrameworkError("approval_action_unavailable")
            self._checked_arguments(policy.preview)
            agent = self._agents.owner_record(context.agent_uid)
            if agent is None or agent.turn_id is None or agent.state not in ACTIVE or agent.state is AgentState.CANCELLING:
                return False
            pending_turns = self._history.unresolved_turns(context.history_id)
            turn_epoch = next((epoch for turn, epoch, _ in pending_turns if turn == agent.turn_id), None)
            if turn_epoch is None:
                return False
            # A reviewer route change is not a new effect. Keep the execution
            # receipt below pinned to its original reviewer as before.
            policy_revision = self._effect_approval_revision(policy)
            denial_id = digest(["conversation.user-approval-denial.v1", action_sha, context.approval_revision,
                                policy_revision, policy.requires_human_approval, mode, agent.turn_id, turn_epoch])[:32]
            if self._human_denial_recorded(session.conversation_id, denial_id, action_sha, agent.turn_id, turn_epoch):
                return InteractiveHardDenial("approval_denied")
            stamp = digest([context.approval_revision, policy_revision, policy.requires_human_approval,
                            mode, review_model, agent.turn_id, turn_epoch])
            for existing in self._approvals.values():
                same_effect = existing.review.permission_revision == stamp or (
                    existing.review_escalation is not None and existing.review.permission_revision == digest([
                        context.approval_revision, policy_revision, policy.requires_human_approval,
                        mode, existing.model_ref, agent.turn_id, turn_epoch,
                    ]))
                if (existing.review.action_sha256 == action_sha and same_effect and existing.context == context
                        and existing.status in {"pending", "approved"}
                        and monotonic() < existing.deadline):
                    return self._approval_capability(existing, arguments)
            if len(self._approvals) >= _APPROVAL_LIMIT:
                self._reclaim_approval_capacity_locked(finished)
                if len(self._approvals) >= _APPROVAL_LIMIT:
                    raise FrameworkError("approval_capacity")
            review = ApprovalReview(uuid4().hex, context.actor.subject_id, context.scope.project_id,
                                    context.scope.conversation_id, "tool", ref, action_sha, stamp,
                                    deepcopy(policy.preview),
                                    "covered" if policy.disposition == "covered" else "within_owner_ceiling")
            approval_seconds = _HUMAN_APPROVAL_SECONDS if human_required else _APPROVAL_SECONDS
            pending = _PendingApproval(context, review, mode, review_model, _now() + approval_seconds * 1000,
                                       monotonic() + approval_seconds, agent.turn_id, turn_epoch, denial_id,
                                       risk_revision=policy.review_risk_revision)
            if mode == "auto_review" and review_model is None:
                pending.review_escalation = "review_unavailable"
                pending.reviewer_failure_reason = "model_unavailable"
            self._publish_approval_request(pending)
            pending.timer = timer = self._approval_timeout_timer(pending)
            self._approvals[review.approval_id] = pending
        timer.start()
        if review_model is not None:
            self._start_review(pending, review_model)
        return self._approval_capability(pending, arguments)

    def _human_denial_recorded(self, conversation_id, event_id, action_sha, turn_id, turn_epoch):
        try:
            _, incomplete, event = self._history.locate(conversation_id, event_id=event_id)
        except STORAGE_FAILURES as error:
            raise FrameworkError("history_unavailable") from error
        if incomplete:
            self._unknown_history.add(conversation_id)
            raise FrameworkError("history_result_unknown")
        if event is None:
            return False
        payload = event["payload"]
        if (event["kind"] != "approval.resolved" or payload.get("status") != "denied"
                or payload.get("reason_code") != "approval_denied"
                or not valid_object_id(payload.get("approval_id")) or payload.get("action_sha256") != action_sha
                or payload.get("turn_id") != turn_id or payload.get("turn_epoch") != turn_epoch):
            raise FrameworkError("event_conflict")
        return True

    def _hard_deny_tool(self, context, ref, action_sha, policy):
        with self._guard:
            _, session = self._bound_scope(context, "send")
            if not self._tool_ref_current(context, ref):
                return False
            agent = self._agents.owner_record(context.agent_uid)
            if agent is None or agent.turn_id is None or agent.state not in ACTIVE or agent.state is AgentState.CANCELLING:
                return InteractiveHardDenial(policy.hard_deny_reason)
            epoch = next((epoch for turn, epoch, _ in self._history.unresolved_turns(context.history_id)
                          if turn == agent.turn_id), None)
            if epoch is None:
                return InteractiveHardDenial(policy.hard_deny_reason)
            denial = InteractiveHardDenial(policy.hard_deny_reason)
            stamp = digest([context.permission_revision, policy.effect_revision, denial.reason_code, agent.turn_id, epoch])
            approval_id = digest(["hard-denial", ref, action_sha, stamp])[:32]
            self._append(session.conversation_id, approval_id, "approval.resolved", {
                "approval_id": approval_id, "action_sha256": action_sha, "permission_revision": stamp,
                "turn_id": agent.turn_id, "turn_epoch": epoch, "status": "denied", "reason_code": denial.reason_code,
            })
            return denial

    def _approval_timeout_timer(self, pending: _PendingApproval) -> Timer:
        deadline = pending.deadline
        timer = Timer(max(0, deadline - monotonic()), self._expire_approval, args=(pending, deadline))
        timer.daemon = True
        return timer

    def _reschedule_approval_timeout_locked(self, pending: _PendingApproval) -> None:
        pending.timer.cancel()
        pending.timer = self._approval_timeout_timer(pending)
        pending.timer.start()

    def _publish_approval_request(self, pending):
        review = pending.review
        escalation = pending.review_escalation
        segments = []
        if pending.timing is not None:
            segments.append(finish_wait(pending.timing, "escalated"))
        timing = wait_segment("approval", review.approval_id, pending.turn_id, pending.turn_epoch,
            phase="human" if pending.mode == "user_approval" or escalation is not None else "review",
            lane=self._approval_timing_lane(pending))
        self._append(review.conversation_id, uuid4().hex, "approval.requested", {
            **self._approval_projection(pending), "action": review.action, "ref": review.ref,
            "mode": "user_approval" if escalation is not None else pending.mode,
            "expires_at_unix_ms": pending.expires_at_unix_ms, "preview": review.preview,
            **({"reason_code": escalation} if escalation is not None else {}),
            **({"review_decoder_reason": pending.reviewer_decoder_reason}
               if pending.reviewer_decoder_reason is not None else {}),
            **({"review_failure_reason": pending.reviewer_failure_reason}
               if pending.reviewer_failure_reason is not None else {}),
            **({"review_http_status": pending.reviewer_http_status} if pending.reviewer_http_status is not None else {}),
            **({"review_provider_code": pending.reviewer_provider_code} if pending.reviewer_provider_code else {}),
            "timing": [*segments, timing],
        })
        pending.timing = timing

    @staticmethod
    def _approval_timing_lane(pending):
        context = pending.context
        return {} if context.child is None else {"lane_agent_uid": context.agent_uid,
            "parent_turn_id": context.child.execution.ancestors[-1].turn_id}

    @staticmethod
    def _approval_projection(pending: _PendingApproval) -> dict:
        return {"approval_id": pending.review.approval_id, "action_sha256": pending.review.action_sha256,
                "permission_revision": pending.review.permission_revision, "status": pending.status,
                "turn_id": pending.turn_id, "turn_epoch": pending.turn_epoch}

    def _approval_capability(self, pending: _PendingApproval, arguments: dict) -> InteractiveApprovalRequired:
        def denial_reason():
            with self._guard:
                return _APPROVAL_DENIAL_BY_STATUS.get(pending.status)

        return InteractiveApprovalRequired(pending.decision, lambda: self._consume_approval(pending, arguments), denial_reason)

    def _pending_current(self, pending: _PendingApproval) -> bool:
        return self._pending_inactive_status(pending) is None

    def _approval_turn_stopped(self, pending: _PendingApproval) -> bool:
        context = pending.context
        record = self._agents.owner_record(context.agent_uid)
        if (record is None or record.owner_epoch != context.agent_owner_epoch or record.turn_id != pending.turn_id
                or record.state not in ACTIVE or record.state is AgentState.CANCELLING):
            return True
        return not any((turn_id, epoch) == (pending.turn_id, pending.turn_epoch)
                       for turn_id, epoch, _ in self._history.unresolved_turns(context.history_id))

    def _reclaim_approval_capacity_locked(self, finished: list[_PendingApproval]) -> None:
        for pending in tuple(self._approvals.values()):
            if len(self._approvals) < _APPROVAL_LIMIT:
                break
            if monotonic() >= pending.deadline:
                status = "expired"
            else:
                try:
                    if not self._approval_turn_stopped(pending):
                        continue
                except (AgentConflict, *STORAGE_FAILURES):
                    # An unavailable directory or incomplete journal is not proof of terminality.
                    continue
                status = "stopped"
            if self._finish_approval_locked(pending, status):
                finished.append(pending)

    def _pending_inactive_status(self, pending: _PendingApproval) -> str | None:
        if (self._approvals.get(pending.review.approval_id) is not pending
                or pending.status not in {"pending", "approved"}):
            return "invalidated"
        if monotonic() >= pending.deadline:
            return "expired"
        try:
            self._bound_scope(pending.context, "send")
            if (pending.risk_revision is not None and self._workspace_permission_policy(
                    pending.context.actor.workspace_id).review_risk_revision != pending.risk_revision):
                return "invalidated"
            if self._approval_turn_stopped(pending):
                return "stopped"
        except (FrameworkError, AgentConflict, *STORAGE_FAILURES):
            return "invalidated"
        return "expired" if monotonic() >= pending.deadline else None

    def _finish_approval_locked(self, pending: _PendingApproval, status: str) -> bool:
        approval_id = pending.review.approval_id
        if self._approvals.get(approval_id) is not pending or pending.status not in {"pending", "approved"}:
            return False
        if status in {"approved", "denied", "consumed"} and monotonic() >= pending.deadline:
            status = "expired"
        signal = pending.status == "pending"
        # Stop is an owner-side reason, not a new Workbench approval/timing state.
        pending.status = "invalidated" if status == "stopped" else status
        rejection = _APPROVAL_LIFECYCLE_REJECTIONS.get(status)
        reason = rejection or _APPROVAL_DENIAL_BY_STATUS.get(status)
        try:
            # Only approval.resolve can settle an explicit human denial.
            event_id = pending.human_denial_event_id if status == "denied" else uuid4().hex
            self._append(pending.context.scope.conversation_id, event_id, "approval.resolved",
                         {**self._approval_projection(pending),
                           **({"reason_code": reason} if reason is not None else {}),
                           **({"timing": [finish_wait(pending.timing, pending.status)]}
                          if signal and pending.timing is not None else {})})
        except FrameworkError:
            pending.status = "invalidated"
        else:
            if rejection is not None and pending.human_decision:
                # Keep only an exact rejection proof, never the actionable approval or its Future.
                self._approval_rejections[approval_id] = (_ApprovalResolveProof.issued(pending), rejection)
                if len(self._approval_rejections) > _APPROVAL_REJECTION_LIMIT:
                    self._approval_rejections.popitem(last=False)
        if pending.status != "approved":
            self._approvals.pop(approval_id, None)
            if pending.timer is not None:
                pending.timer.cancel()
                pending.timer = None
        return signal

    @staticmethod
    def _signal_decision(pending: _PendingApproval, value: bool) -> None:
        try:
            pending.decision.set_result(value)
        except InvalidStateError:
            pass

    def _expire_approval(self, pending: _PendingApproval, deadline: float | None = None) -> None:
        with self._guard:
            if deadline is not None and (pending.deadline != deadline or monotonic() < deadline):
                return
            signal = self._finish_approval_locked(pending, "expired")
        if signal:
            self._signal_decision(pending, False)

    def _invalidate_stale_approvals(self, project_id: str | None, conversation_id: str | None) -> None:
        signal = []
        with self._guard:
            for pending in tuple(self._approvals.values()):
                scope = pending.context.scope
                if ((project_id is None or scope.project_id == project_id)
                        and (conversation_id is None or scope.conversation_id == conversation_id)):
                    status = self._pending_inactive_status(pending)
                    if status is not None and self._finish_approval_locked(pending, status):
                        signal.append(pending)
        for pending in signal:
            self._signal_decision(pending, False)

    def _start_review(self, pending: _PendingApproval, model_ref: str) -> None:
        with self._guard:
            if pending.review_escalation is not None:
                return
            status = self._pending_inactive_status(pending)
            signal = status is not None and self._finish_approval_locked(pending, status)
        if status is not None:
            if signal:
                self._signal_decision(pending, False)
            return
        try:
            review = deepcopy(pending.review)
            if self._review_observed_action is not None:
                review_result = self._review_observed_action(model_ref, review, self._review_observer(pending),
                                                            deadline=pending.deadline)
            else:
                review_result = self._review_action(model_ref, review)
            if not isinstance(review_result, Future):
                raise TypeError("review must return a Future")
        except Exception:
            self._complete_review(pending, None)
        else:
            review_result.add_done_callback(lambda future: self._complete_review(pending, future))

    def _review_observer(self, pending):
        context = pending.context
        common = {"turn_id": pending.turn_id, "turn_epoch": pending.turn_epoch}
        timings = {}

        def record(phase, step_id, payload):
            with self._guard:
                self._runtime_session(context)
                timing = timings.get(step_id)
                if phase == "start":
                    if timing is not None or not valid_object_id(step_id) or not self._pending_current(pending):
                        raise FrameworkError("approval_denied")
                    timing = PhysicalTiming.model("model", step_id, pending.turn_id, pending.turn_epoch,
                        approval_id=pending.review.approval_id, lane=self._approval_timing_lane(pending))
                    timings[step_id] = timing
                    fact = timing.marker
                elif timing is None or step_id != timing.marker["model_step_id"]:
                    raise FrameworkError("approval_denied")
                elif phase == "finish":
                    fact = timing.observation(payload)
                elif phase == "usage":
                    fact = {**common, **payload, "approval_id": pending.review.approval_id}
                    if not valid_ledger_event("model.usage", fact):
                        raise FrameworkError("event_invalid")
                    self._append(context.history_id, digest(["review-usage", step_id, fact])[:32], "model.usage", fact)
                    return
                else:
                    raise FrameworkError("event_invalid")
                self._append(context.history_id, segment_event_id(fact), TIMING_EVENT, fact)

        return record

    def validate_pending_model_review(self, model_ref: str, review: ApprovalReview) -> bool:
        """Recheck the exact owner's pending review before provider dispatch."""
        if type(review) is not ApprovalReview:
            return False
        def matches(pending):
            return (pending is not None and pending.status == "pending" and pending.mode == "auto_review"
                    and pending.review_escalation is None and pending.model_ref == model_ref
                    and pending.review == review and self._pending_current(pending))

        with self._guard:
            pending = self._approvals.get(review.approval_id)
            if not matches(pending):
                return False
            effect_current = pending.context.effect_current
            if effect_current is None:
                return True
        if effect_current() is not True:
            return False
        with self._guard:
            return self._approvals.get(review.approval_id) is pending and matches(pending)

    def _complete_review(self, pending: _PendingApproval, result: Future | None) -> None:
        decoder_reason = None
        failure_reason = None
        http_status = provider_code = None
        try:
            decision = None if result is None else result.result()
        except Exception as error:
            decision = None
            from core.yichen_llm_workbench.v2.approval_review import (
                ApprovalReviewUnavailable, REVIEW_DECODER_REASONS, REVIEW_FAILURE_REASONS,
            )

            if type(error) is ApprovalReviewUnavailable:
                if type(error.reason) is str and error.reason in REVIEW_DECODER_REASONS:
                    decoder_reason = error.reason
                if type(error.failure_reason) is str and error.failure_reason in REVIEW_FAILURE_REASONS:
                    failure_reason = error.failure_reason
                    if failure_reason == "provider_failed":
                        http_status, provider_code = error.http_status, error.provider_code
        approved = decision is True or (type(decision) is ApprovalReviewDecision and decision.outcome == "approve")
        escalation = ("review_escalated" if decision is False or
                      (type(decision) is ApprovalReviewDecision and decision.outcome == "escalate_user") else "review_unavailable")
        with self._guard:
            if pending.status != "pending" or pending.review_escalation is not None:
                return
            if (status := self._pending_inactive_status(pending)) is None:
                status = "invalidated"
                if approved:
                    status = "approved"
                else:
                    try:
                        self._bound_scope(pending.context, "approve")
                        human_started = monotonic()
                        if human_started < pending.deadline:
                            pending.review_escalation = escalation
                            pending.reviewer_decoder_reason = decoder_reason
                            pending.reviewer_failure_reason = failure_reason
                            pending.reviewer_http_status, pending.reviewer_provider_code = http_status, provider_code
                            pending.expires_at_unix_ms = _now() + _HUMAN_APPROVAL_SECONDS * 1000
                            pending.deadline = human_started + _HUMAN_APPROVAL_SECONDS
                            self._publish_approval_request(pending)
                            self._reschedule_approval_timeout_locked(pending)
                            return  # Keep the original Future and action proof.
                        status = "expired"
                    except FrameworkError:
                        pass
            signal = self._finish_approval_locked(pending, status)
        if signal:
            self._signal_decision(pending, pending.status == "approved")

    def _resolve_user_approval(self, request: ApprovalResolve) -> dict:
        actor = self._actor()
        with self._guard:
            self._open()
            _, session = self._session(actor, request.project_id, request.conversation_id, "approve")
            proof = _ApprovalResolveProof(actor, session.owner_epoch, request.project_id,
                request.conversation_id, request.action_sha256, request.permission_revision)
            pending = self._approvals.get(request.approval_id)
            if pending is None:
                closed = self._approval_rejections.get(request.approval_id)
                raise FrameworkError(closed[1] if closed is not None and closed[0] == proof else "approval_denied")
            if not pending.human_decision or _ApprovalResolveProof.issued(pending) != proof:
                raise FrameworkError("approval_denied")
            status = self._pending_inactive_status(pending)
            if status is None:
                if pending.status != "pending":
                    raise FrameworkError("approval_denied")
                status = "approved" if request.decision == "approve" else "denied"
            if status == "approved":
                execution_deadline = monotonic() + _APPROVAL_SECONDS
                execution_expiry = _now() + _APPROVAL_SECONDS * 1000
            signal = self._finish_approval_locked(pending, status)
            if status == "approved" and pending.status == "approved":
                # Lengthen the wait for the human decision, not the resulting execution privilege.
                pending.expires_at_unix_ms = min(pending.expires_at_unix_ms, execution_expiry)
                if execution_deadline < pending.deadline:
                    pending.deadline = execution_deadline
                    self._reschedule_approval_timeout_locked(pending)
            receipt = self._approval_projection(pending)
            closed = self._approval_rejections.get(request.approval_id)
        if signal:
            self._signal_decision(pending, pending.status == "approved")
        if closed is not None and closed[0] == proof:
            raise FrameworkError(closed[1])
        if receipt["status"] == "invalidated":
            raise FrameworkError("approval_result_unknown")
        return receipt

    def _consume_approval(self, pending: _PendingApproval, arguments: dict) -> bool:
        with self._guard:
            if pending.status != "approved":
                return False
            if (status := self._pending_inactive_status(pending)) is not None:
                self._finish_approval_locked(pending, status)
                return False
        try:
            policy, action_sha = self._tool_policy(pending.context, pending.review.ref, arguments)
            # A human decision does not depend on a still-configured reviewer.
            model = (self._approval_model(pending.context) if pending.mode == "auto_review" and pending.review_escalation is None
                     else pending.model_ref)
            stamp = digest([pending.context.approval_revision, self._effect_approval_revision(policy),
                            policy.requires_human_approval, pending.mode,
                            model, pending.turn_id, pending.turn_epoch])
        except FrameworkError:
            with self._guard:
                if pending.status == "approved":
                    self._finish_approval_locked(pending, self._pending_inactive_status(pending) or "invalidated")
            return False
        with self._guard:
            status = self._pending_inactive_status(pending)
            if (pending.status != "approved" or status is not None
                    or action_sha != pending.review.action_sha256 or stamp != pending.review.permission_revision
                    or policy.disposition == "denied"
                    or self._tool_approval_mode(pending.context.scope.permission_mode, policy,
                                                context=pending.context) != pending.mode
                    or not self._tool_ref_current(pending.context, pending.review.ref)):
                if pending.status == "approved":
                    self._finish_approval_locked(pending, status or "invalidated")
                return False
            self._finish_approval_locked(pending, "consumed")
            if pending.status == "consumed":
                from .sequence_effect_lease import _capture_owner_consumed
                _capture_owner_consumed(self, pending, arguments, policy, action_sha, stamp)
            return pending.status == "consumed"

    def _sequence_effect_lease_current(self, binding, positive) -> bool:
        # Local, bounded revalidation of an ORIGINAL captured success. This
        # predicate alone cannot create or reactivate a lease. Never modify an
        # approval's historical status here, including an already-consumed one.
        from json import loads
        from .sequence_effect_lease import _OwnerPositive, _policy_material

        if (type(positive) is not _OwnerPositive or positive.owner is not self
                or positive.binding is not binding or type(binding) is not InteractiveBinding
                or type(positive.context) is not _BindingContext):
            return False
        context = positive.context

        def current():
            if (self._issued.get(binding) is not context
                    or context.permission_revision != positive.permission_revision
                    or context.scope.permission_mode != positive.permission_mode):
                return False
            self._bound_scope(context, 'send')
            if not self._tool_ref_current(context, positive.ref):
                return False
            record = self._agents.owner_record(context.agent_uid)
            if (record is None or record.turn_id != positive.turn_id or record.state not in ACTIVE
                    or record.state is AgentState.CANCELLING):
                return False
            epochs = [epoch for turn, epoch, _ in self._history.unresolved_turns(context.history_id)
                      if turn == positive.turn_id]
            if epochs != [positive.turn_epoch]:
                return False
            pending = positive.pending
            if pending is None:
                return (positive.mode == 'allow' and positive.review is None
                        and positive.deadline is None and positive.model_ref is None)
            return (type(pending) is _PendingApproval and pending.context is context
                    and pending.review is positive.review and pending.status == 'consumed'
                    and pending.mode == positive.mode and pending.model_ref == positive.model_ref
                    and pending.review_escalation == positive.review_escalation
                    and pending.turn_id == positive.turn_id and pending.turn_epoch == positive.turn_epoch
                    and pending.deadline == positive.deadline and monotonic() < pending.deadline
                    and pending.expires_at_unix_ms == positive.expires_at_unix_ms
                    and pending.review.ref == positive.ref
                    and pending.review.action_sha256 == positive.action_sha256
                    and pending.review.permission_revision == positive.policy_stamp)

        try:
            if context.effect_current is not None and context.effect_current() is not True:
                return False
            with self._guard:
                if not current():
                    return False
            # Preserve the existing lock boundary: another resource owner's
            # policy projection must not run under our directory mutex.
            policy, action_sha = self._tool_policy(context, positive.ref, loads(positive.arguments))
            mode = self._tool_approval_mode(context.scope.permission_mode, policy, context=context)
            model = None
            if positive.pending is not None:
                model = (self._approval_model(context)
                         if positive.mode == 'auto_review' and positive.review_escalation is None
                         else positive.model_ref)
            stamp = digest([context.approval_revision, self._effect_approval_revision(policy),
                            policy.requires_human_approval, mode, model,
                            positive.turn_id, positive.turn_epoch])
            if (policy.disposition == 'denied' or mode != positive.mode
                    or action_sha != positive.action_sha256 or stamp != positive.policy_stamp
                    or _policy_material(policy) != positive.policy_material
                    or _policy_material(positive.policy) != positive.policy_material):
                return False
            if context.effect_current is not None and context.effect_current() is not True:
                return False
            with self._guard:
                return current()
        except Exception:
            return False

    def close(self) -> None:
        with self._cleanup_guard, self._guard:
            if self._closed:
                return
            self._closed = True
            self._changes.notify_all()
            pending = tuple(self._approvals.values())
            self._approvals.clear()
            self._approval_rejections.clear()
            self._agent_effects.clear()
            self._issued.clear()
            self._steer_submissions.clear()
            self._cursors.clear()
            self._live_items.clear()
            for item in pending:
                item.status = "invalidated"
                if item.timer is not None:
                    item.timer.cancel()
                    item.timer = None
            try:
                self._agents.close()
            finally:
                try:
                    if self._plugins is not None:
                        self._plugins.close()
                finally:
                    try:
                        try:
                            self._provider_protocol.close()
                        finally:
                            self._history.close()
                    finally:
                        self._catalog.close()
        for item in pending:
            self._signal_decision(item, False)
