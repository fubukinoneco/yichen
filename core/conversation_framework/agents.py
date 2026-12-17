"""Private, ACL-bound effects over the existing persistent agent directory."""

from __future__ import annotations

from collections.abc import Callable, Mapping
from concurrent.futures import Future, InvalidStateError
from copy import deepcopy
from dataclasses import dataclass, replace
from time import monotonic
from typing import TYPE_CHECKING, Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, TypeAdapter, ValidationError

from core.shared.official_cli_wire import cli_model_id
from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    InteractiveAgentMail, InteractiveAgentTurn, InteractiveBinding, InteractiveChildExecution, InteractiveError,
    ModelRef, ObjectId, SendTurnRequest, check_text, valid_object_id,
)
from core.yichen_llm_workbench.v2.conversations.agents import (
    ACTIVE, AgentConflict, AgentDenied, AgentRecord, AgentState, TransferAcceptance,
)
from core.yichen_llm_workbench.v2.conversations.history import HistoryError
from core.yichen_llm_workbench.v2.prompting.materials import AgentRole

from .agent_projection import current_agent_outcomes, projected_agent_state, read_agent_outcomes
from .contracts import FrameworkError, ToolCapability
from .storage import STORAGE_FAILURES, digest

if TYPE_CHECKING:
    from .owner import ConversationFramework, _BindingContext

AGENT_DESCRIPTOR_REF = "workbench.common.conversation-agent.v1"
DEFAULT_INTERACTIVE_CHILD_DEPTH = 2
_PAGE_LIMIT = 8
_MAX_MAIL = 8
_MAX_OFFERS = 64
_OFFER_SECONDS = 120
_NOTE_BYTES = 2048
_KNOWN_LAUNCH_REJECTIONS = frozenset({
    "llm.interactive.scope_denied", "llm.interactive.model_denied", "llm.interactive.model_unavailable",
    "llm.interactive.turn_busy", "llm.interactive.turn_stale", "llm.interactive.runtime_unavailable",
    "llm.interactive.queue_full", "llm.interactive.child_capacity", "llm.interactive.child_budget_unavailable",
    "llm.interactive.attachment_unavailable", "llm.interactive.attachment_media_unsupported",
    "llm.interactive.attachment_model_unsupported", "llm.interactive.attachment_too_large",
    "llm.interactive.cli_child_inputs_unsupported",
})


class _Command(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


class _View(_Command):
    action: Literal["view"]
    agent_uid: ObjectId | None = None
    cursor: ObjectId | None = None


class _Launch(_Command):
    text: str = Field(max_length=24 * 1024)
    model_option_ref: ModelRef | None = None
    attachment_ids: list[ObjectId] = Field(default_factory=list, max_length=4)
    tool_refs: list[ModelRef] | None = Field(default=None, max_length=32)


class _Spawn(_Launch):
    action: Literal["spawn"]
    role: Literal["general", "research", "execution", "vision"] = AgentRole.GENERAL.value
    skill_ref: str | None = Field(default=None, pattern=r"^[a-f0-9]{64}$")


class _Managed(_Command):
    agent_uid: ObjectId
    expected_owner_epoch: int = Field(ge=0)


class _Continue(_Launch, _Managed):
    action: Literal["continue"]


class _Send(_Command):
    action: Literal["send"]
    agent_uid: ObjectId
    expected_turn_id: ObjectId
    text: str = Field(min_length=1, max_length=_NOTE_BYTES)


class _Close(_Managed):
    action: Literal["close"]


class _Offer(_Managed):
    action: Literal["offer_transfer"]
    receiver_uid: ObjectId
    expected_receiver_turn_id: ObjectId


class _Accept(_Command):
    action: Literal["accept_transfer"]
    offer_id: ObjectId


_COMMANDS = TypeAdapter(Annotated[
    _View | _Spawn | _Continue | _Send | _Close | _Offer | _Accept, Field(discriminator="action")
])


def agent_input_schema() -> dict:
    # Provider function dialects commonly accept flat object parameters but
    # not a discriminated root union. The owner still validates each action.
    fields = _Launch.model_json_schema()["properties"]
    for model, names in (
        (_View, ("agent_uid", "cursor")), (_Managed, ("expected_owner_epoch",)),
        (_Send, ("expected_turn_id",)), (_Spawn, ("role", "skill_ref")),
        (_Offer, ("receiver_uid", "expected_receiver_turn_id")), (_Accept, ("offer_id",)),
    ):
        properties = model.model_json_schema()["properties"]
        fields.update((name, properties[name]) for name in names)
    return {"type": "object", "properties": {"action": {"type": "string",
        "enum": ["view", "spawn", "continue", "send", "close", "offer_transfer", "accept_transfer"]},
        **fields}, "required": ["action"], "additionalProperties": False}


def parse_agent_command(arguments: Mapping) -> _Command:
    try:
        command = _COMMANDS.validate_python(dict(arguments))
        if isinstance(command, _View) and command.agent_uid and command.cursor:
            raise ValueError("detail has no cursor")
        if isinstance(command, _Launch):
            if command.text or not command.attachment_ids:
                check_text(command.text)
            if len(set(command.attachment_ids)) != len(command.attachment_ids):
                raise ValueError("duplicate attachments")
            if command.tool_refs is not None and len(set(command.tool_refs)) != len(command.tool_refs):
                raise ValueError("duplicate tool refs")
        if isinstance(command, _Send):
            check_text(command.text)
            if len(command.text.encode("utf-8")) > _NOTE_BYTES:
                raise ValueError("agent note is too long")
    except (ValidationError, InteractiveError, ValueError, TypeError) as error:
        raise FrameworkError("agent_arguments_invalid") from error
    return command


@dataclass(slots=True, eq=False)
class ChildAdmission:
    execution: InteractiveChildExecution
    request_id: str
    expected_last_turn_id: str | None
    turn_id: str | None = None
    attachment_ids: tuple[str, ...] = ()
    skill_offer: object | None = None


@dataclass(frozen=True, slots=True)
class AgentEffectResult:
    payload: dict
    effect_ref: str | None = None


@dataclass(frozen=True, slots=True)
class _OfferRecord:
    actor_context: _BindingContext
    sender: InteractiveAgentTurn
    receiver: InteractiveAgentTurn
    target_uid: str
    target_epoch: int
    sender_turn_epoch: str
    deadline: float


def _turn(record: AgentRecord) -> InteractiveAgentTurn:
    if not record.turn_id or record.state not in ACTIVE or record.state is AgentState.CANCELLING:
        raise FrameworkError("agent_turn_changed")
    return InteractiveAgentTurn(record.uid, record.owner_epoch, record.turn_id)


def _row(record: AgentRecord) -> dict:
    return {"agent_uid": record.uid, "display_name": record.display_name,
            "role": record.role, "state": record.state.value,
            "turn_id": record.turn_id, "last_turn_id": record.last_turn_id, "owner_epoch": record.owner_epoch}


class PersistentAgentEffects:
    """Reuses directory state; volatile mail/offers cannot restart execution."""

    def __init__(self, owner: ConversationFramework, *, maximum_child_depth: int = DEFAULT_INTERACTIVE_CHILD_DEPTH):
        if type(maximum_child_depth) is not int or not 1 <= maximum_child_depth <= 8:
            raise ValueError("interactive child depth must be in 1..8")
        self._owner = owner
        self._depth = maximum_child_depth
        self._mail: dict[tuple[str, str], list[InteractiveAgentMail]] = {}
        self._mail_waiters: dict[tuple[str, str], Future] = {}
        self._sealed: set[tuple[str, str]] = set()
        self._offers: dict[str, _OfferRecord] = {}
        self._launching: dict[str, ChildAdmission] = {}

    def _active(self, context: _BindingContext, turn_id: str | None = None) -> AgentRecord:
        self._owner._bound_scope(context, "send")
        record = self._record(context.agent_uid)
        current = _turn(record)
        if turn_id is not None and turn_id != current.turn_id:
            raise FrameworkError("agent_turn_changed")
        return record

    def _record(self, uid: str) -> AgentRecord:
        result = self._owner._agents.owner_record(uid)
        if result is None:
            raise FrameworkError("agent_target_unavailable")
        return result

    def _target_scope(self, context: _BindingContext, record: AgentRecord, right: str) -> tuple:
        owner = self._owner
        root = owner._agents.owner_root(record.uid)
        session = next((item for item in owner._catalog.state.sessions.values() if item.agent_uid == root.uid), None)
        if session is None or session.project_id != record.project_id:
            raise FrameworkError("agent_target_unavailable")
        project, session = owner._session(context.actor, record.project_id, session.conversation_id, right)
        if not owner._session_allowed(context.actor, project, session, "read"):
            raise FrameworkError("agent_denied")
        return project, session, root

    def _history_id(self, context: _BindingContext, record: AgentRecord) -> str:
        _, session, root = self._target_scope(context, record, "send")
        return session.conversation_id if record.uid == root.uid else record.uid

    def _depth_of(self, record: AgentRecord) -> int:
        depth = 0
        while record.manager_uid is not None:
            record = self._record(record.manager_uid)
            depth += 1
            if depth > self._depth:
                raise FrameworkError("agent_depth_limit")
        return depth

    def _managed(self, context: _BindingContext, source: AgentRecord, command: _Managed, right: str) -> AgentRecord:
        target = self._record(command.agent_uid)
        if (target.manager_uid != source.uid or target.owner_epoch != command.expected_owner_epoch
                or target.project_id != source.project_id):
            raise FrameworkError("agent_denied")
        self._target_scope(context, target, right)
        if target.state in ACTIVE or target.uid in self._launching:
            raise FrameworkError("agent_safe_boundary_required")
        return target

    def _subtree(self, context: _BindingContext, source: AgentRecord, target: AgentRecord) -> tuple[str, ...]:
        owner = self._owner
        with owner._agent_actor(context.actor, source) as actor:
            ids = owner._agents.plan_child_retirement(actor=actor, target_uid=target.uid, expected_epoch=target.owner_epoch)
        for uid in ids:
            owner._safe_owned_history(uid, empty_if_missing=self._record(uid).last_turn_id is None)
        return ids

    def _recipient(self, context: _BindingContext, source: AgentRecord, uid: str, expected: str, *,
                   related: bool) -> AgentRecord:
        target = self._record(uid)
        if (source.uid == uid or source.project_id != target.project_id
                or (related and not (target.manager_uid == source.uid or source.manager_uid == uid
                                     or source.manager_uid == target.manager_uid))):
            raise FrameworkError("agent_denied")
        self._target_scope(context, target, "send")
        current = _turn(target)
        if current.turn_id != expected or (uid, expected) in self._sealed:
            raise FrameworkError("agent_turn_changed")
        return target

    def _offer(self, context: _BindingContext, source: AgentRecord, offer_id: str) -> tuple[_OfferRecord, AgentRecord]:
        offer = self._offers.get(offer_id)
        if (offer is None or offer.receiver != _turn(source) or offer.actor_context.actor != context.actor
                or monotonic() >= offer.deadline):
            raise FrameworkError("agent_offer_unavailable")
        self._owner._bound_scope(offer.actor_context, "send")
        sender = self._record(offer.sender.agent_uid)
        if sender.owner_epoch != offer.sender.owner_epoch or sender.state is AgentState.CANCELLING:
            raise FrameworkError("agent_offer_unavailable")
        if sender.turn_id != offer.sender.turn_id:
            if sender.state is not AgentState.COMPLETED or sender.last_turn_id != offer.sender.turn_id:
                raise FrameworkError("agent_offer_unavailable")
            # The graph write can outlive a failed turn.state append. Only
            # the original, admitted terminal in the history can carry this
            # in-memory offer beyond its sender's live turn.
            try:
                confirmed = self._owner._history.confirms_completed_turn(
                    offer.actor_context.history_id, offer.sender.turn_id, offer.sender_turn_epoch,
                )
            except STORAGE_FAILURES as error:
                raise FrameworkError("agent_offer_unavailable") from error
            if not confirmed:
                raise FrameworkError("agent_offer_unavailable")
        return offer, sender

    def _transfer_plan(self, context, source, target, receiver):
        if receiver.subject_id != target.subject_id:
            raise FrameworkError("agent_denied")
        self._target_scope(context, receiver, "manage")
        ids = self._subtree(context, source, target)
        if receiver.uid in ids:
            raise FrameworkError("agent_denied")
        new_depth = self._depth_of(receiver) + 1
        existing_depth = self._depth_of(target)
        if any(new_depth + self._depth_of(self._record(uid)) - existing_depth > self._depth for uid in ids):
            raise FrameworkError("agent_depth_limit")

    def _plan(self, context: _BindingContext, source: AgentRecord, command: _Command):
        owner = self._owner
        if isinstance(command, _Launch) and command.tool_refs is not None:
            if not set(command.tool_refs) <= set(context.tool_refs) & set(owner._visible_refs(context.actor, tool=True)):
                raise FrameworkError("agent_denied")
        if isinstance(command, _View):
            if not owner._feature(context.actor, "agent.read"):
                raise FrameworkError("agent_denied")
            if command.agent_uid:
                self._target_scope(context, self._record(command.agent_uid), "read")
            return None, None
        if isinstance(command, _Spawn):
            if self._depth_of(source) >= self._depth:
                raise FrameworkError("agent_depth_limit")
            return None, None
        if isinstance(command, _Send):
            return self._recipient(context, source, command.agent_uid, command.expected_turn_id, related=True), None
        if isinstance(command, _Accept):
            offer, sender = self._offer(context, source, command.offer_id)
            target = self._record(offer.target_uid)
            if target.owner_epoch != offer.target_epoch or target.manager_uid != sender.uid:
                raise FrameworkError("agent_offer_unavailable")
            self._transfer_plan(offer.actor_context, sender, target, source)
            self._target_scope(context, target, "manage")
            return target, (offer, sender)
        target = self._managed(context, source, command, "send" if isinstance(command, _Continue) else "manage")
        if isinstance(command, _Continue):
            return target, None
        if isinstance(command, _Close):
            return target, self._subtree(context, source, target)
        receiver = self._recipient(context, source, command.receiver_uid, command.expected_receiver_turn_id, related=False)
        self._transfer_plan(context, source, target, receiver)
        return target, receiver

    def policy(self, context: _BindingContext, arguments: dict) -> ToolCapability:
        owner = self._owner
        try:
            command = parse_agent_command(arguments)
        except FrameworkError as error:
            if error.code != "conversation.framework.agent_arguments_invalid":
                raise
            with owner._guard:
                try:
                    self._active(context)
                except (FrameworkError, AgentConflict, AgentDenied, *STORAGE_FAILURES):
                    return ToolCapability("denied")
            # Exact malformed arguments can only reach the backend's rejection
            # receipt. The backend revalidates them before any agent effect.
            return ToolCapability("covered", preview={"operation": "validate_agent_request"}, custom="allow",
                effect_revision=digest(["agent-arguments-invalid.v1", arguments]),
                review_risk="low", review_risk_reason="validation_only")
        skill_offer = None
        if isinstance(command, _Spawn) and command.skill_ref is not None:
            try:
                skill_offer = owner._select_agent_skill(context, command.skill_ref)
            except (FrameworkError, *STORAGE_FAILURES, ValueError):
                return ToolCapability("denied")
        with owner._guard:
            try:
                source = self._active(context)
                target, _ = self._plan(context, source, command)
            except (FrameworkError, AgentConflict, AgentDenied, *STORAGE_FAILURES):
                return ToolCapability("denied")
            command_wire = command.model_dump(mode="json")
            if command_wire.get("skill_ref") is None:
                command_wire.pop("skill_ref", None)
            revision = digest(["agent-effect.v1", _turn(source).turn_id,
                               None if target is None else _row(target), command_wire])
            if skill_offer is not None:
                revision = digest([revision, skill_offer.revision, skill_offer.pin.model_dump(mode="json")])
        if isinstance(command, _View):
            return ToolCapability("covered", preview={"operation": "view_agents"}, custom="allow",
                effect_revision=revision, review_risk="low", review_risk_reason="owner_scoped_agent_metadata")
        custom, human = "deny", False
        if context.scope.permission_mode == "custom" and owner._policy_capability is not None:
            policy = owner._policy_capability(context.actor, context.scope, AGENT_DESCRIPTOR_REF, deepcopy(arguments))
            owner._validate_tool_policy(policy)
            if policy.disposition != "denied":
                custom, human = policy.custom, policy.requires_human_approval
            revision = digest([revision, policy.effect_revision])
        # Ordinary send is still an effect; approvals show the destination and
        # bounded intent, not the child's hidden transcript or file contents.
        preview = {"action": command.action}
        if target is not None:
            preview["agent_uid"] = target.uid
        if isinstance(command, _Offer):
            preview["receiver_uid"] = command.receiver_uid
        if isinstance(command, _Spawn):
            preview["role"] = command.role
        if skill_offer is not None:
            preview["skill"] = {"name": skill_offer.name, **skill_offer.pin.model_dump(mode="json")}
        if isinstance(command, (_Launch, _Send)):
            preview["text_excerpt"] = command.text[:256]
        if isinstance(command, _Launch) and cli_model_id(command.model_option_ref) is not None:
            preview["model_option_ref"] = command.model_option_ref
        if isinstance(command, _Launch) and command.tool_refs is not None:
            preview["tool_refs"] = command.tool_refs
        return ToolCapability("approvable", preview=preview, custom=custom, effect_revision=revision,
            requires_human_approval=human, review_risk="medium", review_risk_reason="agent_state_change")

    def execute(self, binding: InteractiveBinding, turn_id: str, effect_id: str, arguments: Mapping, *,
                launch: Callable[[InteractiveBinding, SendTurnRequest], dict]) -> AgentEffectResult:
        owner = self._owner
        command = parse_agent_command(arguments)
        if isinstance(command, _View):
            return self._view(binding, turn_id, effect_id, command)
        skill_offer = None
        if isinstance(command, _Spawn) and command.skill_ref is not None:
            with owner._guard:
                context = owner._issued.get(binding) if type(binding) is InteractiveBinding else None
                if context is None:
                    raise FrameworkError("agent_denied")
                self._active(context, turn_id)
            skill_offer = owner._select_agent_skill(context, command.skill_ref)
        with owner._guard:
            context = owner._issued.get(binding) if type(binding) is InteractiveBinding else None
            if (context is None or AGENT_DESCRIPTOR_REF not in context.tool_refs
                    or AGENT_DESCRIPTOR_REF not in owner._visible_refs(context.actor, tool=True)
                    or not valid_object_id(effect_id) or not valid_object_id(turn_id)):
                raise FrameworkError("agent_denied")
            try:
                source = self._active(context, turn_id)
                target, detail = self._plan(context, source, command)
                with owner._agent_actor(context.actor, source) as actor:
                    if isinstance(command, _Send):
                        return self._send(context, actor, source, target, command, effect_id)
                    if isinstance(command, _Offer):
                        return self._offer_transfer(context, source, target, detail, effect_id)
                    if isinstance(command, _Accept):
                        offer, sender = detail
                        with owner._agent_actor(offer.actor_context.actor, sender) as offering:
                            changed = owner._agents.transfer(actor=offering, target_uid=target.uid,
                                expected_epoch=offer.target_epoch,
                                acceptance=TransferAcceptance(actor, target.uid, offer.target_epoch))
                        del self._offers[command.offer_id]
                        return AgentEffectResult({"agent": _row(changed), "manager_uid": source.uid},
                                                 "conversation-agent:" + changed.uid)
                    if isinstance(command, _Close):
                        owner._stage_child_usage(context, detail)
                        retired = owner._agents.close_child(actor=actor, target_uid=target.uid, expected_epoch=target.owner_epoch)
                        if retired != detail:
                            raise FrameworkError("agent_result_unknown")
                    else:
                        if isinstance(command, _Spawn):
                            target = owner._agents.spawn(actor=actor, uid=effect_id, role=command.role)
                        child, request, admission = self._prepare_launch(
                            context, source, target, command, effect_id, skill_offer=skill_offer)
            except AgentDenied as error:
                raise FrameworkError("agent_denied") from error
            except AgentConflict as error:
                if str(error) == "agent.persistence_unknown":
                    raise FrameworkError("agent_result_unknown") from error
                if str(error) in {"agent.safe_boundary_required", "agent.turn_changed"}:
                    raise FrameworkError("agent_safe_boundary_required") from error
                raise
        if isinstance(command, _Close):
            owner._finish_child_cleanup(target.project_id, retired)
            return AgentEffectResult({"agent_uid": target.uid, "closed": True, "closed_count": len(retired)},
                                     "conversation-agent:" + target.uid)
        # No owner/directory lock across the same runtime's admission path.
        try:
            try:
                if cli_model_id(request.model_option_ref) is not None and (
                        command.tool_refs or getattr(command, "skill_ref", None) is not None):
                    raise InteractiveError("llm.interactive.cli_child_inputs_unsupported")
                receipt = launch(child, request)
            except InteractiveError as error:
                if error.code not in _KNOWN_LAUNCH_REJECTIONS:
                    raise
                if isinstance(command, _Continue):
                    raise FrameworkError("agent_launch_denied") from error
                return AgentEffectResult({"agent": _row(target), "start_status": "rejected", "code": error.code},
                                         "conversation-agent:" + target.uid)
            with owner._guard:
                if (receipt.get("request_id") != effect_id or receipt.get("turn_id") != admission.turn_id
                        or admission.turn_id is None or not valid_object_id(receipt.get("turn_epoch"))
                        or receipt.get("disposition") != "accepted"):
                    raise FrameworkError("agent_result_unknown")
                current = self._record(target.uid)
                return AgentEffectResult({"agent": _row(current),
                    "start_status": "accepted" if current.last_turn_id == admission.turn_id else "not_started",
                    "turn_id": admission.turn_id, "turn_epoch": receipt["turn_epoch"],
                    "model_option_ref": receipt["model_option_ref"]}, "conversation-agent:" + target.uid)
        finally:
            with owner._guard:
                if self._launching.get(target.uid) is admission:
                    self._launching.pop(target.uid, None)

    def _prepare_launch(self, context, source, target, command, effect_id, *, skill_offer=None):
        from core.yichen_llm_workbench.v2.local_document_transport import local_document_operation

        owner = self._owner
        if target.last_turn_id is None:
            try:
                owner._history.ensure_empty(target.uid)
            except HistoryError as error:
                if str(error) != "conversation.history_not_empty":
                    raise
        owner._recover_history_id(target.uid)
        if target.uid in owner._unknown_history or owner._history.pending_effects(target.uid):
            raise FrameworkError("effect_result_unknown")
        ancestors = () if context.child is None else context.child.execution.ancestors
        execution = InteractiveChildExecution((*ancestors, _turn(source)), target.role)
        admission = ChildAdmission(execution, effect_id, target.last_turn_id,
                                   attachment_ids=tuple(command.attachment_ids), skill_offer=skill_offer)
        # Inherit the sponsor's ceiling, not its approvals or focused desktop view.
        ceiling = context.tool_refs if command.tool_refs is None else command.tool_refs
        if cli_model_id(command.model_option_ref) is not None:
            ceiling = ()
        ceiling = tuple(ref for ref in ceiling if local_document_operation(ref) is None)
        child_context = replace(context, agent_uid=target.uid, agent_owner_epoch=target.owner_epoch, child=admission,
                                tool_refs=ceiling)
        request = SendTurnRequest(project_id=target.project_id, conversation_id=target.uid, request_id=effect_id,
            text=command.text, model_option_ref=command.model_option_ref, attachment_ids=command.attachment_ids)
        binding = owner._new_binding(child_context)
        self._launching[target.uid] = admission
        return binding, request, admission

    def may_admit(self, context: _BindingContext) -> bool:
        admission = context.child
        if admission is None or self._launching.get(context.agent_uid) is not admission or admission.turn_id is not None:
            return False
        try:
            self._sponsor_record(admission)
            target = self._record(context.agent_uid)
            return target.state not in ACTIVE and target.last_turn_id == admission.expected_last_turn_id
        except FrameworkError:
            return False

    def _sponsor_record(self, admission: ChildAdmission) -> AgentRecord:
        expected = admission.execution.ancestors[-1]
        record = self._record(expected.agent_uid)
        if _turn(record) != expected:
            raise FrameworkError("agent_turn_changed")
        return record

    def sponsor(self, context: _BindingContext, turn_id: str) -> AgentRecord:
        admission = context.child
        if (admission is None or self._launching.get(context.agent_uid) is not admission
                or admission.turn_id != turn_id or self._record(context.agent_uid).last_turn_id != admission.expected_last_turn_id):
            raise FrameworkError("agent_turn_changed")
        return self._sponsor_record(admission)

    def _view(self, binding, turn_id, effect_id, command: _View) -> AgentEffectResult:
        owner = self._owner

        def visible(*, issue_cursor):
            context = owner._issued.get(binding) if type(binding) is InteractiveBinding else None
            if (context is None or AGENT_DESCRIPTOR_REF not in context.tool_refs
                    or AGENT_DESCRIPTOR_REF not in owner._visible_refs(context.actor, tool=True)
                    or not valid_object_id(effect_id) or not valid_object_id(turn_id)):
                raise FrameworkError("agent_denied")
            source = self._active(context, turn_id)
            self._plan(context, source, command)
            with owner._agent_actor(context.actor, source) as actor:
                if command.agent_uid is None:
                    page = owner._agents.view(actor=actor, limit=_PAGE_LIMIT, cursor=command.cursor,
                                              issue_cursor=issue_cursor)
                    return page, None, owner._agent_history_sources(context.actor, page.records)
                target = owner._agents.authorize_read(actor=actor, target_uid=command.agent_uid)
                # A cross-branch metadata read never grants a transcript.
                reply_uid = target.uid if target.manager_uid == source.uid else None
                return target, reply_uid, owner._agent_history_sources(context.actor, (target,))

        try:
            with owner._guard:
                _, reply_uid, sources = visible(issue_cursor=False)
            observed = read_agent_outcomes(owner._history, sources, reply_uid=reply_uid, reply_bytes=_NOTE_BYTES)
            with owner._guard:
                latest, reply_uid, sources = visible(issue_cursor=True)
                current = current_agent_outcomes(observed, sources)
                if command.agent_uid is None:
                    return AgentEffectResult(latest.model_data(state_for=lambda record: projected_agent_state(record, current)))
                row = _row(latest)
                row["state"] = projected_agent_state(latest, current)
                value = {"agent": row, "manager_uid": latest.manager_uid}
                terminal = current.get(reply_uid) if reply_uid is not None else None
                if terminal is not None and terminal.reply_excerpt is not None:
                    value["last_reply_excerpt"] = terminal.reply_excerpt
                return AgentEffectResult(value)
        except AgentDenied as error:
            raise FrameworkError("agent_denied") from error
        except AgentConflict as error:
            if str(error) == "agent.persistence_unknown":
                raise FrameworkError("agent_result_unknown") from error
            raise

    def launch_pending(self, uid: str) -> bool:
        return uid in self._launching

    def _commit_mail(self, uid, turn_id, history_id, effect_id, mail):
        key = (uid, turn_id)
        if key in self._sealed:
            raise FrameworkError("agent_turn_changed")
        queue = self._mail.get(key, [])
        if len(queue) >= _MAX_MAIL:
            raise FrameworkError("agent_mailbox_full")
        self._owner._append(history_id, effect_id, "agent.message", {
            "turn_id": turn_id, "sender_uid": mail.sender_uid, "text": mail.text,
            **({"transfer_offer_id": mail.transfer_offer_id} if mail.transfer_offer_id is not None else {})},
            allow_replay=False)
        self._mail.setdefault(key, queue).append(mail)
        waiter = self._mail_waiters.pop(key, None)
        if waiter is not None:
            try:
                waiter.set_result(None)
            except InvalidStateError:
                pass

    def _send(self, context, actor, source, target, command, effect_id):
        history = self._history_id(context, target)
        self._owner._agents.enqueue_message(actor=actor, target_uid=target.uid, expected_turn_id=command.expected_turn_id,
            enqueue=lambda _: self._commit_mail(target.uid, command.expected_turn_id, history, effect_id,
                                                 InteractiveAgentMail(source.uid, command.text)))
        return AgentEffectResult({"agent_uid": target.uid, "turn_id": command.expected_turn_id, "delivery": "queued"},
                                 "conversation-agent-message:" + effect_id)

    def _offer_transfer(self, context, source, target, receiver, effect_id):
        self._offers = {key: value for key, value in self._offers.items() if value.deadline > monotonic()}
        if len(self._offers) >= _MAX_OFFERS:
            raise FrameworkError("agent_offer_capacity")
        sender = _turn(source)
        try:
            epoch = self._owner._history.unsettled_turn_epoch(context.history_id, sender.turn_id)
        except STORAGE_FAILURES as error:
            raise FrameworkError("agent_offer_unavailable") from error
        if epoch is None:
            raise FrameworkError("agent_offer_unavailable")
        offer = _OfferRecord(context, sender, _turn(receiver), target.uid, target.owner_epoch, epoch,
                             monotonic() + _OFFER_SECONDS)
        self._commit_mail(receiver.uid, offer.receiver.turn_id, self._history_id(context, receiver), effect_id,
            InteractiveAgentMail(source.uid, "Transfer offered for agent " + target.uid + ". Accept only if intended.",
                                 transfer_offer_id=effect_id))
        self._offers[effect_id] = offer
        return AgentEffectResult({"offer_id": effect_id, "agent_uid": target.uid, "receiver_uid": receiver.uid,
                                  "transfer": "offered"}, "conversation-agent-offer:" + effect_id)

    def take_mail(self, context: _BindingContext, turn_id: str, seal_if_empty: bool) -> tuple[InteractiveAgentMail, ...]:
        with self._owner._guard:
            self._active(context, turn_id)
            key = (context.agent_uid, turn_id)
            mail = tuple(self._mail.pop(key, ()))
            if seal_if_empty and not mail:
                self._sealed.add(key)
            return mail

    def watch_mail(self, context: _BindingContext, turn_id: str, signal: Future) -> bool:
        with self._owner._guard:
            self._active(context, turn_id)
            key = (context.agent_uid, turn_id)
            if self._mail.get(key):
                return True
            self._mail_waiters[key] = signal
            return False

    def finish_turn(self, uid: str, turn_id: str, *, preserve_sent_offers: bool = False) -> None:
        key = (uid, turn_id)
        self._mail.pop(key, None)
        self._mail_waiters.pop(key, None)
        self._sealed.discard(key)
        self._offers = {key: offer for key, offer in self._offers.items()
                        if (preserve_sent_offers or (offer.sender.agent_uid, offer.sender.turn_id) != (uid, turn_id))
                        and (offer.receiver.agent_uid, offer.receiver.turn_id) != (uid, turn_id)}

    def clear(self) -> None:
        self._mail.clear()
        self._mail_waiters.clear()
        self._sealed.clear()
        self._offers.clear()
        self._launching.clear()
