from __future__ import annotations

import hashlib
from datetime import datetime
from typing import Any

from core.llm_core import MediaAsset, MediaSourceType

from .contracts.content import (
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
)
from .contracts.common import EventId, RunId
from .contracts.event import InboundEvent, ReplyTarget
from .contracts.model_output import (
    AssistantMessageItem,
    AssistantMessagePresentation,
    ConfirmationRequestItem,
    InputRequestItem,
    ModelNextAction,
    ModelOutput,
    OutputVisibility,
    StatusKind,
    StatusMessageItem,
    ToolCallItem,
)
from .contracts.capability import YICHEN_CAPTURE_ATTACHMENT_MARKERS, ToolExecutionResult, ToolExecutionStatus
from .contracts.response import (
    HubResponse,
    HubResponseItem,
    HubResponseKind,
    ResponseConfirmationRequestItem,
    ResponseAttachmentItem,
    ResponseInputRequestItem,
    ResponseStatusItem,
    ResponseTextItem,
)


RESPONSE_KIND_BY_ACTION = {
    ModelNextAction.FINAL: HubResponseKind.FINAL,
    ModelNextAction.EXECUTE_TOOLS: HubResponseKind.PROGRESS,
    ModelNextAction.WAIT_FOR_INPUT: HubResponseKind.INTERACTION,
    ModelNextAction.WAIT_FOR_CONFIRMATION: HubResponseKind.INTERACTION,
}


def has_internal_final_message(output: ModelOutput) -> bool:
    """Return whether a final output contains a nonempty internal completion."""

    if output.next_action != ModelNextAction.FINAL:
        return False
    return any(
        isinstance(item, AssistantMessageItem)
        and item.visibility == OutputVisibility.INTERNAL
        and item.presentation == AssistantMessagePresentation.FINAL
        and bool(item.content.strip())
        for item in output.items
    )


def project_model_output(
    output: ModelOutput,
    *,
    run_id: RunId,
    inbound_event_id: EventId,
    reply_target: ReplyTarget | None,
    sequence: int,
    created_at: datetime | None = None,
) -> HubResponse | None:
    if reply_target is None:
        return None

    kind, items = project_model_output_items(output)
    if not items:
        return None

    values = {
        "run_id": run_id,
        "inbound_event_id": inbound_event_id,
        "sequence": sequence,
        "kind": kind,
        "reply_target": reply_target,
        "items": items,
    }
    if created_at is not None:
        values["created_at"] = created_at
    return HubResponse.model_validate(values)


def project_model_output_items(
    output: ModelOutput,
    *,
    publish_progress_candidates: bool = False,
) -> tuple[HubResponseKind, list[HubResponseItem]]:
    items: list[HubResponseItem] = []
    for item in output.items:
        if isinstance(item, AssistantMessageItem):
            if item.visibility == OutputVisibility.PUBLIC:
                items.append(ResponseTextItem(text=item.content))
            elif (
                publish_progress_candidates
                and item.presentation
                == AssistantMessagePresentation.PROGRESS_CANDIDATE
            ):
                items.append(
                    ResponseStatusItem(
                        text=item.content,
                        status=StatusKind.PROGRESS,
                    )
                )
        elif isinstance(item, StatusMessageItem):
            if item.visibility == OutputVisibility.PUBLIC:
                items.append(
                    ResponseStatusItem(
                        text=item.content,
                        status=item.status,
                    )
                )
        elif isinstance(item, InputRequestItem):
            items.append(
                ResponseInputRequestItem(
                    interaction_id=item.interaction_id,
                    prompt=item.prompt,
                    expected_format=item.expected_format,
                    options=item.options,
                    metadata=item.metadata,
                )
            )
        elif isinstance(item, ConfirmationRequestItem):
            items.append(
                ResponseConfirmationRequestItem(
                    interaction_id=item.interaction_id,
                    prompt=item.prompt,
                    subject=item.subject,
                    metadata=item.metadata,
                )
            )
        elif isinstance(item, ToolCallItem):
            continue

    if not items:
        return RESPONSE_KIND_BY_ACTION[output.next_action], []
    return RESPONSE_KIND_BY_ACTION[output.next_action], items


_MEME_ERROR_TEXT = {
    "no_match": "没有符合条件的表情包，未发送。",
    "unknown_category": "没有符合该分类的可用表情包，未发送。",
    "unknown_tag": "没有符合指定标签的可用表情包，未发送。",
    "channel_disabled": "当前会话未启用表情包。",
    "small_unavailable": "表情包的小尺寸版本不可用，未发送原图。",
    "not_found": "表情包不存在或已不可用，未发送。",
    "invalid_directive": "表情包指令格式无效，未发送。",
    "command_too_large": "表情包指令过长，未发送。",
    "response_too_large": "回复超过表情包解析上限，未发送表情包。",
    "too_many_directives": "每次正文输出最多1个表情包，本次未发送表情包。",
}


def limit_meme_output(items: list[HubResponseItem]) -> list[HubResponseItem]:
    """Reject all memes in an oversized new logical output, not ordinary media."""

    meme_indexes = {
        index for index, item in enumerate(items)
        if isinstance(item, ResponseAttachmentItem)
        and isinstance(item.attachment.metadata.get("meme"), dict)
    }
    if len(meme_indexes) <= 1:
        return items
    return [
        item for index, item in enumerate(items) if index not in meme_indexes
    ] + [ResponseTextItem(text=_MEME_ERROR_TEXT["too_many_directives"])]


def project_meme_output(
    output: ModelOutput,
    service: Any,
    *,
    event: InboundEvent,
    selection_key: str,
    profile: dict[str, Any] | None = None,
    publish_progress_candidates: bool = False,
    producer_context: Any = None,
    join_final_text_fragments: bool = False,
) -> tuple[HubResponseKind, list[HubResponseItem]]:
    """Resolve only public final prose, keeping each command's exact position."""

    from .memes.commands import extract

    kind = RESPONSE_KIND_BY_ACTION[output.next_action]
    projections: list[tuple[int, HubResponseItem, list[dict[str, Any]] | None, bool]] = []
    selector_count = 0
    for index, item in enumerate(output.items):
        if isinstance(item, AssistantMessageItem):
            if item.visibility == OutputVisibility.PUBLIC:
                response_item: HubResponseItem = ResponseTextItem(text=item.content)
                executable = (
                    kind == HubResponseKind.FINAL
                    and item.presentation == AssistantMessagePresentation.FINAL
                )
            elif (
                publish_progress_candidates
                and item.presentation == AssistantMessagePresentation.PROGRESS_CANDIDATE
            ):
                response_item = ResponseStatusItem(text=item.content, status=StatusKind.PROGRESS)
                executable = False
            else:
                continue
            parts = extract(item.content, profile, "final" if executable else "progress")
        elif isinstance(item, StatusMessageItem):
            if item.visibility != OutputVisibility.PUBLIC:
                continue
            response_item = ResponseStatusItem(text=item.content, status=item.status)
            parts = extract(item.content, profile, "progress")
            executable = False
        elif isinstance(item, InputRequestItem):
            projections.append((index, ResponseInputRequestItem(
                interaction_id=item.interaction_id, prompt=item.prompt,
                expected_format=item.expected_format, options=item.options, metadata=item.metadata,
            ), None, False))
            continue
        elif isinstance(item, ConfirmationRequestItem):
            projections.append((index, ResponseConfirmationRequestItem(
                interaction_id=item.interaction_id, prompt=item.prompt,
                subject=item.subject, metadata=item.metadata,
            ), None, False))
            continue
        else:
            continue
        if executable:
            selector_count += sum(part["kind"] == "selector" for part in parts)
        projections.append((index, response_item, parts, executable))

    items: list[HubResponseItem] = []
    previous_text_index: int | None = None
    ordinal = 0
    limit_reported = False
    for index, response_item, parts, executable in projections:
        if parts is None:
            items.append(response_item)
            continue
        if join_final_text_fragments and executable and len(parts) == 1 and parts[0]["kind"] == "text":
            # Join only after normal command recognition. Text boundaries may
            # divide Markdown tokens, but joining must not create a command.
            text = parts[0]["text"]
            if previous_text_index == index - 1 and isinstance(items[-1], ResponseTextItem):
                items[-1] = items[-1].model_copy(update={"text": items[-1].text + text})
            else:
                items.append(response_item.model_copy(update={"text": text}))
            previous_text_index = index
            continue
        has_directive = any(part["kind"] != "text" for part in parts)
        for part in parts:
            if part["kind"] == "text":
                if part["text"].strip() or not has_directive:
                    items.append(response_item.model_copy(update={"text": part["text"]}))
                continue
            if not executable:
                continue
            ordinal += 1
            if selector_count > 1 and part["kind"] == "selector":
                if not limit_reported:
                    items.append(ResponseTextItem(text=_MEME_ERROR_TEXT["too_many_directives"]))
                    limit_reported = True
                continue
            code = part.get("code", "invalid_directive")
            if part["kind"] == "selector":
                if profile is None:
                    code = "channel_disabled"
                else:
                    try:
                        attachment = service.select(
                            part["selector"],
                            selection_key=f"{selection_key}:item:{index}:meme:{ordinal}",
                            event=event, variant="small", producer_context=producer_context,
                        )
                        if not isinstance(attachment, ResponseAttachmentItem):
                            raise TypeError("meme selection did not return an attachment")
                        items.append(attachment)
                        continue
                    except Exception as error:
                        code = getattr(error, "code", "library_unavailable")
            items.append(ResponseTextItem(text=_MEME_ERROR_TEXT.get(
                code, "表情包图库暂不可用，未发送。",
            )))
    return kind, items


def project_llm_artifacts(
    artifacts: list[MediaAsset],
) -> list[ResponseAttachmentItem]:
    items: list[ResponseAttachmentItem] = []
    for artifact in artifacts:
        locators = [
            AttachmentLocator(
                kind={
                    MediaSourceType.LOCAL_PATH: AttachmentLocatorKind.LOCAL_PATH,
                    MediaSourceType.URL: AttachmentLocatorKind.URL,
                    MediaSourceType.PROVIDER_FILE: AttachmentLocatorKind.PROVIDER,
                    MediaSourceType.BASE64: AttachmentLocatorKind.BASE64,
                }[source.kind],
                value=source.value,
                provider=(
                    source.provider or "llm_core"
                    if source.kind == MediaSourceType.PROVIDER_FILE
                    else None
                ),
                temporary=source.temporary,
            )
            for source in artifact.sources
        ]
        size_value = artifact.metadata.get("size_bytes")
        size_bytes = (
            size_value
            if isinstance(size_value, int)
            and not isinstance(size_value, bool)
            and size_value >= 0
            else None
        )
        mime_type = next(
            (source.mime_type for source in artifact.sources if source.mime_type),
            None,
        )
        items.append(
            ResponseAttachmentItem(
                attachment=AttachmentReference(
                    attachment_id=(
                        artifact.asset_id
                        if artifact.asset_id.startswith("att_")
                        and len(artifact.asset_id) == 36
                        and all(
                            character in "0123456789abcdef"
                            for character in artifact.asset_id[4:]
                        )
                        else "att_"
                        + hashlib.sha256(
                            artifact.asset_id.encode("utf-8")
                        ).hexdigest()[:32]
                    ),
                    media_type=AttachmentMediaType(artifact.media_type),
                    filename=artifact.filename,
                    mime_type=mime_type,
                    size_bytes=size_bytes,
                    locators=locators,
                    metadata={
                        "llm_core_asset_id": artifact.asset_id,
                        **{key: value for key, value in artifact.metadata.items() if key != "meme"},
                    },
                )
            )
        )
    return items


def project_tool_result_attachments(
    results: list[ToolExecutionResult],
) -> list[ResponseAttachmentItem]:
    by_id: dict[str, ResponseAttachmentItem] = {}
    for result in results:
        # All capture variants are one-shot model evidence. The desktop owns any
        # temporary tool preview; the channel must never import it as a delivery.
        if result.status != ToolExecutionStatus.SUCCEEDED or result.capture_tool_id is not None:
            continue
        # Old journals lack capture_tool_id. The original gateway method can
        # still exclude a delivery, but cannot authorize a fresh model input.
        if (result.capability_id == "beichen.yichen.invoke_tool" and isinstance(result.output, dict)
                and isinstance(tool := result.output.get("tool_id"), str)
                and tool in YICHEN_CAPTURE_ATTACHMENT_MARKERS):
            continue
        for attachment in result.response_attachments:
            by_id[attachment.attachment_id] = ResponseAttachmentItem(
                attachment=attachment
            )
    return list(by_id.values())
