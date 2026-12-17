"""Reserved expression fences and the public assistant reply surfaces."""
from __future__ import annotations

import re
from itertools import groupby
from typing import cast

from markdown_it import MarkdownIt

from .connectors.framework import FRAMEWORK_ADAPTER, FRAMEWORK_CONNECTOR_ID
from .contracts.common import RunId
from .contracts.event import ActorKind, EventType, InboundEvent, InteractionResponsePayload, SessionScope
from .contracts.model_output import (
    AssistantMessageItem, AssistantMessagePresentation, ModelNextAction,
    ModelOutput, ModelOutputItem, OutputVisibility,
)
from .framework_pdi import PDI_ROUTE_KEY, admission_ack_for


FRAMEWORK_EXPRESSION_BOUND = "framework_expression_reply_v1"
SHARED_SILENT_FINAL = "[[yichen:no-reply]]"
_EXPRESSION_MARKER = "```yc1"
_EXPRESSION_OPEN = re.compile(r"```yc1[ \t]*(?:\r?\n|$)")
_MARKDOWN_LINES = re.compile(r"[^\r\n]*(?:\r\n?|\n)|[^\r\n]+$")
_SEE_EXPRESSION = "查看原对话中的表达块。"


def shared_expression_reply_supported(
    root: InboundEvent | None, trigger: InboundEvent | None, *, run_id: RunId,
) -> bool:
    """Check the original admitted conversation and the actual reply route."""
    if (root is None or root.event_type != EventType.MESSAGE or not root.direct_user_interaction
            or root.reply_target is None or root.source.adapter != FRAMEWORK_ADAPTER
            or root.source.module_id != FRAMEWORK_CONNECTOR_ID or root.raw_payload is not None
            or root.metadata.get("beichen_agent_task_feedback") is True):
        return False
    target = root.reply_target
    if trigger is not None:
        if (trigger.reply_target != target or trigger.source != root.source or trigger.actor != root.actor
                or trigger.session != root.session or trigger.metadata.get("beichen_agent_task_feedback") is True):
            return False
        if trigger.event_id == root.event_id:
            if trigger.event_type != EventType.MESSAGE:
                return False
        elif (
            trigger.event_type != EventType.INTERACTION_RESPONSE
            or not isinstance(trigger.payload, InteractionResponsePayload) or trigger.payload.run_id != run_id
        ):
            return False
    workspace = root.source.instance_id
    kind = root.session.scope
    conversation = root.session.external_id
    address_session = f"framework:{workspace}:{kind.value}:{conversation}"
    if (kind not in {SessionScope.DIRECT, SessionScope.GROUP} or not conversation
            or not root.source.external_event_id
            or not (root.actor.kind == ActorKind.USER or kind == SessionScope.GROUP and root.actor.kind == ActorKind.SERVICE)
            or target.adapter != FRAMEWORK_ADAPTER or target.instance_id != workspace
            or target.metadata.get("connector_id") != FRAMEWORK_CONNECTOR_ID
            or target.address.get("workspace_id") != workspace or target.address.get("scope") != kind.value
            or target.address.get("conversation_id") != conversation or target.address.get("session_id") != address_session
            or target.address.get("account_id") != root.actor.external_id
            or target.reply_to_external_message_id != root.source.external_event_id):
        return False
    if PDI_ROUTE_KEY in root.metadata or PDI_ROUTE_KEY in target.metadata:
        route = root.metadata.get(PDI_ROUTE_KEY)
        if not isinstance(route, dict) or target.metadata.get(PDI_ROUTE_KEY) != route:
            return False
        try:
            return admission_ack_for(root) is not None
        except ValueError:
            return False
    # The protected Framework service, not a message field or adapter label,
    # marks canonical Server, Windows guest, and managed Personal ingress.
    return (root.metadata.get(FRAMEWORK_EXPRESSION_BOUND) is True
            and target.address.get("transport") in {"server", "personal"}
            and root.session.session_id == address_session)


def apply_shared_reply_choice(
    output: ModelOutput, root: InboundEvent, trigger: InboundEvent, *, run_id: RunId,
) -> ModelOutput:
    """A deliberate read without a reply is an internal final, not an empty send."""
    if output.next_action != ModelNextAction.FINAL or not output.items:
        return output
    if not all(isinstance(item, AssistantMessageItem)
               and item.visibility == OutputVisibility.PUBLIC
               and item.presentation == AssistantMessagePresentation.FINAL
               for item in output.items):
        return output
    messages = cast(list[AssistantMessageItem], output.items)
    if ("".join(item.content for item in messages).strip() != SHARED_SILENT_FINAL
            or not shared_expression_reply_supported(root, trigger, run_id=run_id)):
        return output
    result = messages[0].model_copy(update={"visibility": OutputVisibility.INTERNAL, "content": SHARED_SILENT_FINAL})
    return output.model_copy(update={"items": [result]})


def native_expression_as_plain_text(text: str) -> str:
    """Avoid reading or copying reserved source; never render or validate it here."""
    if _EXPRESSION_MARKER not in text:
        return text
    lines = _MARKDOWN_LINES.findall(text)
    rendered: list[str] = []
    start = 0
    for token in MarkdownIt("commonmark").parse(text):
        if token.type != "fence" or token.level != 0 or token.map is None:
            continue
        begin, end = token.map
        if not _EXPRESSION_OPEN.fullmatch(lines[begin]):
            continue
        # Even an incomplete reserved block is source, not speech. The
        # original item is untouched and can still display it as code.
        rendered.extend(lines[start:begin])
        rendered.append(_SEE_EXPRESSION + ("\n" if lines[end - 1].endswith(("\n", "\r")) else ""))
        start = end
    if not start:
        return text
    rendered.extend(lines[start:])
    return "".join(rendered)


def join_native_expression_body(output: ModelOutput, *, shared: bool = False) -> ModelOutput:
    """Rebuild adjacent public final text; keep the local marker-only policy."""
    if output.next_action != ModelNextAction.FINAL:
        return output

    def public_final_text(item: ModelOutputItem) -> bool:
        return (
            isinstance(item, AssistantMessageItem)
            and item.visibility == OutputVisibility.PUBLIC
            and item.presentation == AssistantMessagePresentation.FINAL
        )

    projected: list[ModelOutputItem] = []
    for is_text, group in groupby(output.items, key=public_final_text):
        items = list(group)
        if is_text and len(items) > 1:
            text_items = cast(list[AssistantMessageItem], items)
            text = "".join(item.content for item in text_items)
            if shared or _EXPRESSION_MARKER in text:
                projected.append(text_items[0].model_copy(update={"content": text}))
                continue
        projected.extend(items)
    return output.model_copy(update={"items": projected}) if len(projected) != len(output.items) else output
