from __future__ import annotations

from core.beichen_hub import (
    AbilityProtocol,
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    InteractionDecision,
    InteractionKind,
    InteractionResponsePayload,
    MessagePayload,
    ModelRoute,
    ProtocolBinding,
    ProtocolDisclosure,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
    ProtocolNode,
    ProtocolNodeType,
    ReplyTarget,
    SessionContext,
    SessionScope,
    SourceContext,
    TextContentPart,
)
from core.beichen_hub.contracts import utc_now


def dictionary_protocol(
    *,
    disclosure: ProtocolDisclosure = ProtocolDisclosure.CORE,
    allow_normal_users: bool = False,
) -> AbilityProtocol:
    return AbilityProtocol(
        protocol_id="example.dictionary_answering",
        protocol_name="Dictionary answering",
        description="Query dictionary material and compose an answer.",
        disclosure=disclosure,
        allow_normal_users=allow_normal_users,
        group_id="language",
        entry_node="parse_query",
        nodes=[
            ProtocolNode(
                node_id="parse_query",
                node_type=ProtocolNodeType.LLM_STEP,
                title="Parse query",
                instruction="Identify the term and target language.",
            ),
            ProtocolNode(
                node_id="local_dictionary",
                node_type=ProtocolNodeType.TOOL,
                title="Local dictionary",
                interface_ref=ProtocolInterfaceRef(
                    kind=ProtocolInterfaceKind.TOOL,
                    ref_id="dictionary.lookup",
                ),
            ),
            ProtocolNode(
                node_id="remote_dictionary",
                node_type=ProtocolNodeType.MCP,
                title="Remote dictionary",
                interface_ref=ProtocolInterfaceRef(
                    kind=ProtocolInterfaceKind.MCP,
                    ref_id="dictionary.remote",
                ),
            ),
            ProtocolNode(
                node_id="enough",
                node_type=ProtocolNodeType.CONDITION,
                title="Enough evidence",
            ),
            ProtocolNode(
                node_id="answer_style",
                node_type=ProtocolNodeType.SKILL,
                title="Answer style",
                interface_ref=ProtocolInterfaceRef(
                    kind=ProtocolInterfaceKind.SKILL,
                    ref_id="skills/dictionary_answer_style/SKILL.md",
                ),
            ),
            ProtocolNode(
                node_id="final_answer",
                node_type=ProtocolNodeType.OUTPUT,
                title="Final answer",
            ),
        ],
        bindings=[
            ProtocolBinding(from_node="parse_query", to_node="local_dictionary"),
            ProtocolBinding(from_node="local_dictionary", to_node="enough"),
            ProtocolBinding(
                from_node="enough",
                to_node="answer_style",
                label="sufficient",
                condition="Local result is enough.",
                is_default=True,
            ),
            ProtocolBinding(
                from_node="enough",
                to_node="remote_dictionary",
                label="needs_external",
                condition="Need external corpus or server facts.",
            ),
            ProtocolBinding(from_node="remote_dictionary", to_node="answer_style"),
            ProtocolBinding(from_node="answer_style", to_node="final_answer"),
        ],
        when_to_use="Use when the user asks for word meaning.",
        when_not_to_use="Do not use for broad encyclopedia research.",
        tags=["dictionary", "language"],
    )


def message_event(
    deduplication_key: str,
    *,
    session_id: str = "session-1",
    actor_id: str = "user-1",
    text: str = "hello",
    control_mode: ControlMode = ControlMode.PROJECT,
) -> InboundEvent:
    return InboundEvent(
        deduplication_key=deduplication_key,
        event_type=EventType.MESSAGE,
        occurred_at=utc_now(),
        source=SourceContext(adapter="test", instance_id="instance-1"),
        actor=ActorReference(
            kind=ActorKind.USER,
            external_id=actor_id,
        ),
        session=SessionContext(
            session_id=session_id,
            scope=SessionScope.DIRECT,
            external_id=session_id,
        ),
        reply_target=ReplyTarget(
            adapter="test",
            instance_id="instance-1",
            address={"session_id": session_id},
        ),
        execution=ExecutionContext(
            control_mode=control_mode,
            model_route=ModelRoute(
                channel_id="test-channel",
                model_id="test-model",
            ),
        ),
        payload=MessagePayload(content=[TextContentPart(text=text)]),
    )


def interaction_event(
    deduplication_key: str,
    *,
    run_id: str,
    interaction_id: str,
    interaction_kind: InteractionKind,
    session_id: str = "session-1",
    actor_id: str = "user-1",
) -> InboundEvent:
    payload = (
        InteractionResponsePayload(
            run_id=run_id,
            interaction_id=interaction_id,
            interaction_kind=interaction_kind,
            content=[TextContentPart(text="additional input")],
        )
        if interaction_kind == InteractionKind.INPUT
        else InteractionResponsePayload(
            run_id=run_id,
            interaction_id=interaction_id,
            interaction_kind=interaction_kind,
            decision=InteractionDecision.ACCEPTED,
        )
    )
    return InboundEvent(
        deduplication_key=deduplication_key,
        event_type=EventType.INTERACTION_RESPONSE,
        occurred_at=utc_now(),
        source=SourceContext(adapter="test", instance_id="instance-1"),
        actor=ActorReference(
            kind=ActorKind.USER,
            external_id=actor_id,
        ),
        session=SessionContext(
            session_id=session_id,
            scope=SessionScope.DIRECT,
            external_id=session_id,
        ),
        reply_target=ReplyTarget(
            adapter="test",
            instance_id="instance-1",
            address={"session_id": session_id},
        ),
        payload=payload,
    )
