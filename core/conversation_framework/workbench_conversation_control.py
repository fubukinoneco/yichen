"""Interactive control rooted in an issued, direct local Workbench binding."""

from __future__ import annotations

from pydantic import ValidationError

from core.shared.workbench_control_wire import action_schema
from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    InteractiveError, StartTurnRequest, check_text, valid_object_id,
)
from core.yichen_llm_workbench.v2.conversations.agents import AgentDenied

from .beichen_control import (
    CONVERSATION_ACTIONS, _PRE_EFFECT_DENIALS, _project_receipt, workbench_agents,
    workbench_history, workbench_project_row, workbench_status, workbench_target_row,
)
from .contracts import FrameworkError, ToolCapability
from .session_links import short_session_link
from .storage import digest
from .wire import SessionCreate


READ_ACTIONS = frozenset({"targets", "projects", "status", "history", "agents", "receipt",
                          "presentation_receipt", "draft_read"})
WRITE_ACTIONS = frozenset({"create", "send", "sidebar_show", "sidebar_hide", "sidebar_preview",
                           "draft_edit", "draft_patch", "draft_clear", "draft_send"})
ACTION_REFS = {f"workbench.common.conversation-control-{action.replace('_', '-')}.v1": action
               for action in sorted(READ_ACTIONS | WRITE_ACTIONS)}
_SEND_ACTIONS = frozenset({"send", "draft_send"})
_PRESENTATION_ACTIONS = frozenset({"sidebar_show", "sidebar_hide", "sidebar_preview", "presentation_receipt"})
_DRAFT_ACTIONS = frozenset({"draft_read", "draft_edit", "draft_patch", "draft_clear"})
SELECT_REF = "workbench.common.conversation-control-select.v1"
CONTROL_REFS = {SELECT_REF: "select", **ACTION_REFS}
DEFAULT_ACTIONS = frozenset({"targets", "status", "history", "agents", "create", "draft_edit", "send"})
_EXTRA_ACTIONS = frozenset(ACTION_REFS.values()) - DEFAULT_ACTIONS
_MAX_SELECTED = 3
_DESCRIPTIONS = {
    "select": ("Disclose up to three additional Workbench conversation tools (projects, tracking, receipts, draft and "
               "sidebar operations). Selection does not execute an action. Use the already visible tools directly."),
    "targets": ("List available same-level conversation targets in this project, including project-plugin conversations. "
                "Match a user-pasted short link to short_link, then copy exact IDs and owner_epoch from that row. "
                "Listing other conversations uses your current read approval mode."),
    "projects": "List the current Workbench project. Set all_projects only for an approved read across projects.",
    "status": ("Read the exact Workbench conversation's active turn, last observed outcome and queue state. "
               "For a writable same-project target, this also reports the draft revision and length, not text."),
    "history": "Read a bounded page of user and assistant messages from the exact Workbench conversation.",
    "agents": "Read the exact conversation's root agent and its direct child agents, with paging.",
    "create": ("Create an ordinary sibling in the current project, or a new separate conversation from an independent "
               "conversation. No message is submitted yet."),
    "send": ("Submit a new turn in another idle same-project conversation. An accepted receipt is not a reply. "
             "If uncertain, observe the original send receipt; do not repeat it."),
    "receipt": "Observe the original send or draft_send receipt by its operation ID, without submitting again.",
    "sidebar_show": "Request that the view be shown in the target conversation sidebar. Pending is not rendered.",
    "sidebar_hide": "Request that the target conversation sidebar be hidden. Pending is not rendered.",
    "sidebar_preview": ("Request preview of an attachment already owned by this conversation, by exact attachment_id. "
                        "This is not a path, URL or file access grant."),
    "presentation_receipt": "Observe the target sidebar request. Only applied confirms that the view has rendered it.",
    "draft_read": "Read the unsent draft revision and length. Include text only as needed, in bounded code point slices.",
    "draft_edit": "Replace the unsent draft at its exact revision. This does not submit a turn.",
    "draft_patch": "Replace one exact, uniquely occurring draft fragment at its current revision; use empty replace to remove it.",
    "draft_clear": "Clear the unsent draft at its exact revision without submitting it.",
    "draft_send": "Submit the existing draft in another idle same-project conversation at its exact revision.",
}
KNOWN_CONTROL_REJECTIONS = _PRE_EFFECT_DENIALS | frozenset("conversation.framework." + code for code in (
    "workbench_control_source_denied", "workbench_control_target_denied", "workbench_control_request_invalid",
    "workbench_control_runtime_unavailable", "sibling_create_denied", "permission_mode_denied",
    "binding_denied", "agent_turn_changed", "draft_revision_conflict", "draft_empty", "draft_invalid",
))


def selection_actions(value):
    if (type(value) is not list or not 1 <= len(value) <= _MAX_SELECTED
            or any(type(action) is not str or action not in _EXTRA_ACTIONS for action in value)
            or len(value) != len(set(value))):
        raise FrameworkError("workbench_control_request_invalid")
    return frozenset(value)


def descriptor_material(action):
    if action == "select":
        schema = {"type": "object", "additionalProperties": False, "required": ["actions"], "properties": {
            "actions": {"type": "array", "minItems": 1, "maxItems": _MAX_SELECTED, "uniqueItems": True,
                        "items": {"type": "string", "enum": sorted(_EXTRA_ACTIONS)}}}}
    else:
        schema = action_schema(action)
        if action == "receipt":
            schema["properties"]["action"]["enum"] = sorted(_SEND_ACTIONS)
    return _DESCRIPTIONS[action], schema


def split_disclosure(tools):
    visible, extra = {}, {}
    for name, descriptor in tools.items():
        action = ACTION_REFS.get(descriptor.descriptor_ref)
        (extra if action in _EXTRA_ACTIONS else visible)[name] = descriptor
    return visible, extra


def disclosed_extras(tools, result):
    if type(result) is not dict or type(result.get("result")) is not dict:
        return None
    try:
        selected = result["result"].get("selected")
        actions = frozenset() if selected == [] else selection_actions(selected)
    except FrameworkError:
        return None
    return {name: descriptor for name, descriptor in tools.items()
            if ACTION_REFS.get(descriptor.descriptor_ref) in actions}


def history_read_policy(scope, *, project_id, conversation_id, owner_epoch, revision, preview):
    current = ((project_id, conversation_id, owner_epoch) ==
               (scope.project_id, scope.conversation_id, scope.owner_epoch))
    boundary = ("current_conversation" if current else
                "cross_project" if project_id != scope.project_id else "cross_conversation")
    return ToolCapability("covered" if current else "approvable",
        preview={**preview, "scope": boundary}, custom="allow" if current else "user_approval",
        effect_revision=digest(["workbench.history.read.v2", scope.project_id, scope.conversation_id,
            scope.owner_epoch, project_id, conversation_id, owner_epoch, revision]),
        review_risk="low" if current else "high", review_risk_reason="workbench_" + boundary + "_read")


def _text_preview(field, value, limit):
    return {f"{field}_excerpt": value[:limit], f"{field}_characters": len(value),
            f"{field}_truncated": len(value) > limit}


def is_foreign_control_read(source, action, arguments):
    if action == "targets":
        return True  # The directory contains conversations other than this one.
    if action == "projects":
        return arguments.get("all_projects") is True
    return action in READ_ACTIONS and (arguments.get("project_id"), arguments.get("conversation_id"),
        arguments.get("owner_epoch")) != (source.project_id, source.conversation_id, source.owner_epoch)


class WorkbenchConversationControl:
    def __init__(self, host):
        self._host = host

    def _arguments(self, action, arguments):
        if action == "select" and type(arguments) is dict and arguments.keys() == {"actions"}:
            return selection_actions(arguments["actions"])
        if action not in READ_ACTIONS | WRITE_ACTIONS or type(arguments) is not dict:
            raise FrameworkError("workbench_control_request_invalid")
        try:
            request = CONVERSATION_ACTIONS[action].model_validate(arguments)
            if action in {"send", "draft_edit"}:
                check_text(request.text)
            if action == "receipt" and request.action not in _SEND_ACTIONS:
                raise FrameworkError("workbench_control_request_invalid")
            return request
        except ValidationError:
            raise FrameworkError("workbench_control_request_invalid") from None

    @staticmethod
    def _crosses_project(source, action, request):
        if action == "projects":
            return request.all_projects
        return getattr(request, "project_id", None) not in (None, source.project_id)

    @staticmethod
    def _same_lane(source, action, request):
        if action in _SEND_ACTIONS and request.conversation_id == source.conversation_id:
            raise FrameworkError("workbench_control_target_denied")

    def _project(self, actor, project_id):
        project = self._host._project(actor, project_id, "read")
        if project.owner_id != actor.subject_id:
            raise FrameworkError("workbench_control_target_denied")
        return project

    def _eligible(self, actor, project, session):
        if (session.owner_id != actor.subject_id or session.state != "open"
                or session.project_id != project.project_id
                or not self._host._session_allowed(actor, project, session, "read")):
            return False
        agent = self._host._agents.owner_record(session.agent_uid)
        return (agent is not None and agent.manager_uid is None and agent.project_id == project.project_id
                and agent.subject_id == actor.subject_id and agent.owner_epoch == session.owner_epoch)

    def _target(self, actor, action, request, *, source=None):
        # Unsent drafts and original turn receipts are not covered by a history-only grant.
        right = "read" if action in READ_ACTIONS - {"draft_read", "receipt"} else "send"
        project = self._project(actor, request.project_id)
        _, session = self._host._session(actor, project.project_id, request.conversation_id, right)
        if (session.owner_epoch != request.owner_epoch or not self._eligible(actor, project, session)
                or (session.conversation_id != source and self._host.is_private_design(project.project_id, session.conversation_id))):
            raise FrameworkError("workbench_control_target_denied")
        return project, session

    def policy(self, actor, scope, action, arguments):
        host = self._host
        try:
            request = self._arguments(action, arguments)
            with host._guard:
                if not host.sequence_preference()["enabled"] or host._bound_actor(actor.subject_id, actor.workspace_id) is not actor:
                    return ToolCapability("denied")
                project, source = host._session(actor, scope.project_id, scope.conversation_id, "send")
                self._project(actor, project.project_id)
                if source.owner_epoch != scope.owner_epoch or not self._eligible(actor, project, source):
                    return ToolCapability("denied")
                if action == "select":
                    return ToolCapability("covered", preview={"operation": "select_conversation_tools", "actions": sorted(request)},
                        custom="allow", effect_revision=SELECT_REF, review_risk="low",
                        review_risk_reason="workbench_tool_selection")
                external = self._crosses_project(source, action, request)
                if external and action in WRITE_ACTIONS:
                    return ToolCapability("denied")
                self._same_lane(source, action, request)
                # Cross-project existence, names and ACL results are themselves data. Defer target
                # resolution until the original approval of these exact arguments is consumed.
                target_id = getattr(request, "conversation_id", None)
                if (not external and action not in {"targets", "projects", "create"}
                        and (action in WRITE_ACTIONS or target_id == scope.conversation_id)):
                    self._target(actor, action, request, source=source.conversation_id)
                if action == "create" and (not host._feature(actor, "session.create") or
                        not host._feature(actor, "session.read") or not host._project_allowed(actor, project, "create_session")):
                    return ToolCapability("denied")
        except InteractiveError:
            return ToolCapability("denied")

        preview = {"operation": action, "source_project_id": scope.project_id,
                   "scope": "cross_project" if external else "same_project",
                   **request.model_dump(exclude={"text", "find", "replace"}, exclude_none=True)}
        if action == "create" and project.logical:
            preview.update(scope="cross_project", creation_target="new_logical_project")
        elif action in {"send", "draft_edit"}:
            preview.update(_text_preview("text", request.text, 256))
        elif action == "draft_patch":
            preview.update(_text_preview("find", request.find, 128), **_text_preview("replace", request.replace, 128))
        elif action == "draft_send":
            preview["draft_text_visibility"] = "not_shown"
        revision = digest(["workbench.conversation.control.v1", source.owner_epoch, action, arguments])
        if action in READ_ACTIONS:
            local_project_row = action == "projects" and not external
            return history_read_policy(scope,
                project_id=(None if action == "projects" and external else
                            getattr(request, "project_id", None) or scope.project_id),
                conversation_id=scope.conversation_id if local_project_row else target_id,
                owner_epoch=scope.owner_epoch if local_project_row else getattr(request, "owner_epoch", None),
                revision=revision, preview=preview)
        return ToolCapability("approvable", preview=preview, custom="user_approval", effect_revision=revision,
            review_risk="medium", review_risk_reason="workbench_conversation_write")

    def _source(self, binding, ref, turn_id):
        host = self._host
        context = host._issued.get(binding)
        if (context is None or not host._local_host_command_context(context) or ref not in context.tool_refs
                or not host._tool_ref_current(context, ref)):
            raise FrameworkError("workbench_control_source_denied")
        host._agent_effects._active(context, turn_id)
        project, session = host._bound_scope(context, "send")
        if project.owner_id != context.actor.subject_id or not self._eligible(context.actor, project, session):
            raise FrameworkError("workbench_control_source_denied")
        return context, project, session

    @staticmethod
    def _page(rows, key, limit):
        selected = []
        for row in rows:
            if len(selected) == limit:
                return selected, selected[-1][key]
            selected.append(row)
        return selected, None

    @staticmethod
    def _model_row(row):
        # A project's own row does not grant a look at its parent project.
        return {key: value for key, value in row.items() if key != "parent_project_id"}

    def _projects(self, actor, source, request):
        host = self._host
        if not request.all_projects:
            projects = (source,)
        else:
            projects = (project for _, project in sorted(host._catalog.state.projects.items()) if not project.logical
                        and not project.deleting and project.owner_id == actor.subject_id
                        and host._project_allowed(actor, project, "read"))
        rows, after = self._page((self._model_row(workbench_project_row(project)) for project in projects
                                  if project.project_id > (request.after or "")), "project_id", request.limit)
        return {"projects": rows, "next_after": after}

    def _targets(self, actor, source, request):
        host = self._host
        project = self._project(actor, request.project_id or source.project_id)
        agent_uid = request.agent_uid
        if agent_uid is not None:
            agent = host._agents.owner_record(agent_uid)
            if agent is None or agent.project_id != project.project_id or agent.subject_id != actor.subject_id:
                return {"targets": [], "next_after": None}
            try:
                agent_uid = host._agents.owner_root(agent_uid).uid
            except AgentDenied:
                return {"targets": [], "next_after": None}

        def row(session):
            view = self._model_row(workbench_target_row(project, session))
            if project.project_id == source.project_id:
                view["short_link"] = short_session_link(project, session)
            return view

        rows, after = self._page((row(session)
            for uid, session in sorted(host._catalog.state.sessions.items())
            if uid > (request.after or "") and (agent_uid is None or session.agent_uid == agent_uid)
            and self._eligible(actor, project, session)
            and not host.is_private_design(project.project_id, session.conversation_id)), "conversation_id", request.limit)
        return {"targets": rows, "next_after": after}

    @staticmethod
    def _operation(context, operation_id):
        return digest(["workbench.conversation.control.v1", context.actor.workspace_id, context.actor.subject_id,
                       context.scope.conversation_id, context.scope.owner_epoch, operation_id])[:32]

    def _create(self, binding, context, project, request, operation_id, turn_id):
        host, actor = self._host, context.actor
        if not host._project_allowed(actor, project, "create_session"):
            raise FrameworkError("sibling_create_denied")
        wire = SessionCreate(project_id=None if project.logical else project.project_id, title=request.title,
                             mutation_id=operation_id)
        key = host._mutation_key(actor, operation_id)
        fingerprint = digest(["workbench.conversation.control.create.v1", context.scope.conversation_id,
                              context.scope.owner_epoch, wire.model_dump(mode="json")])
        prior = host._catalog.state.mutations.get(key)
        if prior is not None:
            if prior.operation != "session.create" or prior.request_sha256 != fingerprint:
                raise FrameworkError("mutation_conflict")
            if prior.state != "done":
                raise FrameworkError("mutation_result_unknown")
        else:
            host._mutate(actor, "session.create", wire, key, fingerprint)
        record = host._catalog.state.mutations[key]
        created_project, created_session = host._session(actor, record.project_id, record.conversation_id, "read")
        if prior is None:
            host._review_target_effects.remember_creation(host, binding, context, record, turn_id=turn_id)
        return {"target": self._model_row(workbench_target_row(created_project, created_session))}

    def execute(self, binding, ref, action, arguments, *, turn_id, operation_id, fresh, on_admitted, launch=None,
                on_disclosure=None):
        host = self._host
        request = self._arguments(action, arguments)
        if CONTROL_REFS.get(ref) != action or not valid_object_id(turn_id) or not valid_object_id(operation_id) or not fresh():
            raise FrameworkError("workbench_control_source_denied")
        with host._guard:
            context, source_project, source = self._source(binding, ref, turn_id)
            if action == "select":
                selected = {selected for descriptor, selected in ACTION_REFS.items()
                            if selected in request and descriptor in context.tool_refs and host._tool_ref_current(context, descriptor)}
                on_admitted()
                return {"selected": sorted(selected)}
            if self._crosses_project(source, action, request) and action in WRITE_ACTIONS:
                raise FrameworkError("workbench_control_target_denied")
            self._same_lane(source, action, request)
            actor = context.actor
            mutation = self._operation(context, operation_id)
            foreign_read = is_foreign_control_read(context.scope, action, arguments)
            if foreign_read and not callable(on_disclosure):
                raise FrameworkError("workbench_control_source_denied")

            def disclose(project=None, session=None):
                if not foreign_read:
                    return
                stamp = (host._catalog.state.generation if session is None else host._permission_stamp(actor, project, session))

                def current():
                    try:
                        with host._guard:
                            active, _, _ = self._source(binding, ref, turn_id)
                            if active is not context:
                                return False
                            if session is None:
                                return host._catalog.state.generation == stamp
                            return host._permission_stamp(actor, *self._target(actor, action, request)) == stamp
                    except (InteractiveError, OSError, ValueError):
                        return False

                on_disclosure(current)

            # Re-enter the exact already issued local actor for native read APIs, never from tool arguments.
            with host._live_plugin_requirements(actor):
                if action == "projects":
                    disclose()
                    on_admitted()
                    return self._projects(actor, source_project, request)
                if action == "targets":
                    disclose()
                    on_admitted()
                    return self._targets(actor, source, request)
                if action == "create":
                    on_admitted()
                    return {"operation_id": operation_id,
                            **self._create(binding, context, source_project, request, mutation, turn_id)}
                project, session = self._target(actor, action, request, source=source.conversation_id)
                if action in _SEND_ACTIONS and not callable(launch):
                    raise FrameworkError("workbench_control_runtime_unavailable")
                disclose(project, session)
                on_admitted()
                if action == "status":
                    value = workbench_status(host, project, session)
                    value["target"] = self._model_row(value["target"])
                    if project.project_id == source.project_id and host._session_allowed(actor, project, session, "send"):
                        try:
                            value["draft"] = host.control_drafts.apply(session, "draft_read", mutation)
                        except FrameworkError as error:
                            if error.code not in {"conversation.framework.storage_unavailable",
                                                  "conversation.framework.storage_result_unknown"}:
                                raise
                            value["draft_unavailable"] = True
                    return value
                if action == "history":
                    return workbench_history(host, request)
                if action == "agents":
                    return workbench_agents(host, request)
                if action in _PRESENTATION_ACTIONS:
                    if action == "presentation_receipt":
                        exact = self._operation(context, request.operation_id)
                        return {"operation_id": request.operation_id, "presentation": host.presentation.receipt(
                            actor, session, operation_id=exact)}
                    details = request.model_dump(exclude={"project_id", "conversation_id", "owner_epoch"})
                    return {"operation_id": operation_id, "presentation": host.presentation.offer(
                        actor, session, action=action, operation_id=mutation, arguments=details)}
                if action in _DRAFT_ACTIONS:
                    return {"operation_id": operation_id, "draft": host.control_drafts.apply(session, action, mutation,
                        **request.model_dump(exclude={"project_id", "conversation_id", "owner_epoch"}))}
                if action == "receipt":
                    return self._observe_send(context, session, request)
        # The runtime takes the target's lane before the durable start fence. Do not enter it under the host guard.
        return self._send(binding, ref, turn_id, action, request, operation_id, mutation, fresh, launch)

    def _observe_send(self, context, session, request):
        host = self._host
        exact = self._operation(context, request.operation_id)
        if request.action == "draft_send":
            found = host.control_drafts.observe_send(session, exact)
            if found is None:
                return {"operation_id": request.operation_id, "receipt": None}
            if found.get("receipt") is not None:
                return {"operation_id": request.operation_id, "receipt": _project_receipt(found["receipt"])}
            request_id = found["request_id"]
        else:
            request_id = exact
        target = host.issue_binding(session.project_id, session.conversation_id)
        receipt = target.lookup_receipt(request_id)
        if receipt is not None and receipt.get("action") == "start" and receipt.get("disposition") == "accepted":
            if request.action == "draft_send":
                host.control_drafts.finish_send(session, exact, receipt=receipt)
            return {"operation_id": request.operation_id, "receipt": _project_receipt(receipt)}
        return {"operation_id": request.operation_id, "receipt": None}

    def _send(self, binding, ref, turn_id, action, request, operation_id, mutation, fresh, launch):
        host = self._host
        request_id = mutation
        accepted = False
        attempted = False

        def fence():
            context, _, source = self._source(binding, ref, turn_id)
            self._same_lane(source, action, request)
            if self._crosses_project(source, action, request):
                raise FrameworkError("workbench_control_target_denied")
            return context, self._target(context.actor, action, request)[1]

        def current():
            with host._guard:
                if accepted:
                    return True  # Accepted work is independent of the submitting turn.
                try:
                    fence()
                    return True
                except FrameworkError:
                    return False

        def append_start(payload, append):
            nonlocal attempted, accepted
            if not fresh():
                raise FrameworkError("workbench_control_source_denied")
            with host._guard:
                fence()
                if attempted or payload.get("request_id") != request_id:
                    raise FrameworkError("workbench_control_source_denied")
                attempted = True
                sequence = append()
                accepted = True
                return sequence

        if not fresh():
            raise FrameworkError("workbench_control_source_denied")
        with host._guard:
            context, session = fence()
            with host._live_plugin_requirements(context.actor):
                target = host.issue_binding(session.project_id, session.conversation_id,
                    _control_current=current, _append_start=append_start)
            if action == "draft_send":
                prepared = host.control_drafts.prepare_send(session, mutation, request.expected_revision)
                if "receipt" in prepared:
                    return {"operation_id": operation_id, "receipt": _project_receipt(prepared["receipt"])}
                text, request_id = prepared["text"], prepared["request_id"]
            else:
                text = request.text
            wire = StartTurnRequest(project_id=session.project_id, conversation_id=session.conversation_id,
                                    request_id=request_id, text=text)
        try:
            receipt = launch(target, wire)
        except InteractiveError as error:
            if action == "draft_send" and not attempted and error.code in KNOWN_CONTROL_REJECTIONS:
                with host._guard:
                    host.control_drafts.finish_send(session, mutation, not_executed=True)
            raise
        if (type(receipt) is not dict or receipt.get("request_id") != request_id or receipt.get("action") != "start"
                or receipt.get("disposition") != "accepted" or not valid_object_id(receipt.get("turn_id"))
                or not valid_object_id(receipt.get("turn_epoch"))):
            raise FrameworkError("workbench_control_result_unknown")
        if action == "draft_send":
            with host._guard:
                host.control_drafts.finish_send(session, mutation, receipt=receipt)
        return {"operation_id": operation_id, "receipt": _project_receipt(receipt)}
