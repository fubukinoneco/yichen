from __future__ import annotations

import json
import logging
import sqlite3
from collections.abc import Callable, Iterable, Iterator
from typing import TYPE_CHECKING, Any

from core.llm_core import ChatMessage, ContentPart

from .capture_evidence import trusted_desktop_capture_scope
from .connectors.native import NATIVE_CONNECTOR_ID, NATIVE_RUNTIME_ADAPTER, NATIVE_RUNTIME_INSTANCE_ID
from .contracts.delivery import ResponseDeliveryResult, ResponseDeliveryStatus
from .contracts.event import ActorKind, EventType, InboundEvent
from .contracts.response import (
    ResponseAttachmentItem,
    ResponseConfirmationRequestItem,
    ResponseInputRequestItem,
    ResponseTextItem,
)
from .conversation_history import ConversationHistoryStore, ConversationHistoryStoreError
from .errors import HubRuntimeError
from .information_control.contracts import (
    AttachmentInformationPart,
    AudienceVisibility,
    FinalStandardInformation,
    InformationActorKind,
    InformationCategory,
    InformationDirection,
    IngressDomain,
    ModelRole,
    ModelVisibleInformation,
    TargetKind,
    TextInformationPart,
    inbound_handling_from_extensions,
    inbound_handling_label,
)
from .information_control.state import InformationRecordStatus

if TYPE_CHECKING:
    from .information_control.repository import SQLiteInformationControlRepository
    from .run_repository import RunRecord


_LOGGER = logging.getLogger(__name__)
_CANDIDATE_LIMIT = 36
_MESSAGE_LIMIT = 12
_ATTACHMENT_LIMIT = 4
_TEXT_MESSAGE_BYTES = 2_048
_TOTAL_BYTES = 12_288
_DIALOGUE_TARGETS = {
    TargetKind.DIRECT_SESSION: AudienceVisibility.DIRECT,
    TargetKind.GROUP_SESSION: AudienceVisibility.GROUP,
    TargetKind.CHANNEL: AudienceVisibility.CHANNEL,
    TargetKind.THREAD: AudienceVisibility.CHANNEL,
}
_REPLY_METADATA = {"actor_id", "actor_display_name", "reply_to_external_message_id"}
_READ_ERRORS = (ConversationHistoryStoreError, HubRuntimeError, OSError, sqlite3.Error, ValueError)


def native_dialogue_scope(event: InboundEvent) -> tuple[str, str, str] | None:
    """Return the owner, source workspace, and session established by the native host."""
    raw = event.source.metadata.get("beichen_trusted_host_scope")
    if (
        event.source.adapter != NATIVE_RUNTIME_ADAPTER
        or event.source.instance_id != NATIVE_RUNTIME_INSTANCE_ID
        or event.source.module_id != NATIVE_CONNECTOR_ID
        or event.reply_target is None
        or event.actor.kind != ActorKind.USER
        or not isinstance(raw, dict)
        or (scope := trusted_desktop_capture_scope(raw)) is None
    ):
        return None
    source = event.source.metadata.get("source")
    metadata = source.get("metadata") if isinstance(source, dict) else None
    owner, workspace, _generation = scope
    session = raw["desktop_session_id"]
    if (
        not isinstance(metadata, dict) or metadata.get("workspace_id") != workspace
        or raw["principal_id"] != event.actor.external_id
        or session != event.session.session_id
    ):
        return None
    return owner, workspace, session


def conversation_source_event(record: RunRecord, *, request_id: str, flow: str) -> InboundEvent | None:
    if flow == "message":
        event = record.root_event
        return event if event.event_type == EventType.MESSAGE and event.source.external_event_id == request_id else None
    if flow == "interaction":
        for event in reversed(record.interaction_events):
            if event.event_type == EventType.INTERACTION_RESPONSE and event.source.external_event_id == request_id:
                return event
    return None


def native_history_event(
    find_run: Callable[[str], RunRecord | None], *, request_id: str, scope: tuple[str, str, str],
) -> tuple[RunRecord, InboundEvent] | None:
    # An answer has its own request and history row, not a second Run.
    for flow, prefix in (("message", ""), ("interaction", "interaction:")):
        record = find_run(f"{NATIVE_CONNECTOR_ID}:{prefix}{request_id}")
        if record is None:
            continue
        event = conversation_source_event(record, request_id=request_id, flow=flow)
        if event is None or native_dialogue_scope(record.root_event) != scope or native_dialogue_scope(event) != scope:
            return None
        return record, event
    return None


class ConversationContext:
    """Select prior visible dialogue, not an older Run's private transcript."""

    def __init__(
        self,
        information: SQLiteInformationControlRepository,
        inspect_response: Callable[[str], ResponseDeliveryResult],
        *,
        native_history: Callable[[], ConversationHistoryStore | None] | None = None,
        find_native_run: Callable[[str], RunRecord | None] | None = None,
        inspect_run_responses: Callable[[str], Iterable[ResponseDeliveryResult]] | None = None,
        describe_attachments: Callable[..., list[dict[str, Any]]] | None = None,
    ) -> None:
        self._information = information
        self._inspect_response = inspect_response
        self._native_history = native_history
        self._find_native_run = find_native_run
        self._inspect_run_responses = inspect_run_responses
        self._describe_attachments = describe_attachments

    def messages(
        self, event: InboundEvent, current: ModelVisibleInformation | None,
    ) -> list[ChatMessage]:
        if (
            event.event_type != EventType.MESSAGE
            or event.actor.kind != ActorKind.USER
            or event.reply_target is None
            or current is None
            or current.role != ModelRole.USER
            or current.direction != InformationDirection.INBOUND
            or current.category != InformationCategory.HUMAN_MESSAGE
            or current.actor.kind != InformationActorKind.HUMAN
            or current.actor.channel_account_id != event.actor.external_id
            or current.handling_label is not None
            or current.target.kind not in _DIALOGUE_TARGETS
        ):
            return []
        try:
            anchor = self._information.query(event_id=str(event.event_id))
            final = anchor.final_information if anchor is not None else None
            if (
                anchor is None or final is None or anchor.status != InformationRecordStatus.JOURNALED
                or current.source_information_id != anchor.information_id
                or current.source_final_hash != final.final_hash or current.path != final.path
                or current.target != final.target
            ):
                return []
            if current.path.ingress_domain == IngressDomain.YICHEN_NATIVE:
                return _bounded_messages(self._native_messages(event, current))
            if current.path.ingress_domain == IngressDomain.EXTERNAL_CHANNEL:
                return _bounded_messages(self._external_messages(event, final))
        except _READ_ERRORS as error:
            _LOGGER.warning("Prior conversation unavailable (%s)", type(error).__name__)
        return []

    def _native_messages(
        self, event: InboundEvent, current: ModelVisibleInformation,
    ) -> Iterator[ChatMessage]:
        scope = native_dialogue_scope(event)
        request_id = event.source.external_event_id
        store = self._native_history() if self._native_history is not None else None
        if scope is None or not request_id or store is None or current.target.target_id != scope[2]:
            return
        owner, workspace, session = scope
        for row in store.native_dialogue_before(
            source_workspace_id=workspace, actor_id=owner, session_id=session,
            request_id=request_id, limit=_CANDIDATE_LIMIT,
        ):
            attachments = self._native_attachments(event, scope, row) if row["attachment_ids"] else []
            message = _dialogue_message(row["role"], row["text"], attachments)
            if message is not None:
                yield message

    def _native_attachments(
        self, caller: InboundEvent, scope: tuple[str, str, str], row: dict[str, Any],
    ) -> list[dict[str, Any]]:
        if self._find_native_run is None or self._describe_attachments is None:
            return []
        request = row["request_id"]
        allowed = set(row["attachment_ids"])
        try:
            source = native_history_event(self._find_native_run, request_id=request, scope=scope)
            if source is None:
                return []
            run, event = source
            if row["role"] == "user":
                return self._attachment_rows(str(event.event_id), caller, allowed)
            if self._inspect_run_responses is None:
                return []
            selected: list[dict[str, Any]] = []
            for delivery in self._inspect_run_responses(str(run.state.run_id)):
                response = delivery.response
                if (
                    delivery.status != ResponseDeliveryStatus.DELIVERED or response is None
                    or delivery.sent_at is None or delivery.response_id != response.response_id
                    or not run.matches_response(response, event)
                ):
                    continue
                matching = allowed & {
                    item.attachment.attachment_id for item in response.items
                    if isinstance(item, ResponseAttachmentItem)
                }
                if matching:
                    selected.extend(self._attachment_rows(str(response.response_id), caller, matching))
                    allowed.difference_update(matching)
                    if not allowed or len(selected) >= _ATTACHMENT_LIMIT:
                        break
            return selected
        except _READ_ERRORS:
            return []

    def _external_messages(
        self, event: InboundEvent, current: FinalStandardInformation,
    ) -> Iterator[ChatMessage]:
        direct = current.target.kind == TargetKind.DIRECT_SESSION
        for record in self._information.recent_dialogue_before(
            path_key=current.path.path_key, experience_order=current.experience_order, limit=_CANDIDATE_LIMIT,
        ):
            prior = record.final_information
            if (
                prior is None or prior.path != current.path or prior.target != current.target
                or prior.audience.visibility != _DIALOGUE_TARGETS[current.target.kind]
                or prior.audience != current.audience
            ):
                continue
            if (
                record.direction == InformationDirection.INBOUND and record.event_id is not None
                and prior.category == InformationCategory.HUMAN_MESSAGE
                and prior.actor.kind == InformationActorKind.HUMAN
                and (not direct or prior.actor.channel_account_id == current.actor.channel_account_id)
                and prior.path.stable_endpoint != f"qq:{prior.actor.channel_account_id}"
                and inbound_handling_label(inbound_handling_from_extensions(prior.extensions)) is None
            ):
                texts = [part.text for part in prior.content if isinstance(part, TextInformationPart)]
                attachments = (
                    self._attachment_rows(record.event_id, event)
                    if any(isinstance(part, AttachmentInformationPart) for part in prior.content)
                    else []
                )
                if not texts and not attachments:
                    continue
                if not direct:
                    actor = prior.actor
                    speaker = {"id": actor.channel_account_id[:128]}
                    if actor.display_name_snapshot:
                        speaker["name"] = actor.display_name_snapshot[:128]
                    texts.insert(0, "Historical speaker: " + json.dumps(speaker, ensure_ascii=True))
                message = _dialogue_message("user", "\n".join(texts), attachments, record.information_id)
            elif (
                record.direction == InformationDirection.OUTBOUND and record.response_id is not None
                and prior.category == InformationCategory.BEICHEN_EXPRESSION
                and prior.actor.kind == InformationActorKind.BEICHEN
            ):
                message = self._external_response(record.response_id, event, direct=direct)
            else:
                continue
            if message is not None:
                yield message

    def _external_response(self, response_id: str, event: InboundEvent, *, direct: bool) -> ChatMessage | None:
        try:
            delivery = self._inspect_response(response_id)
        except _READ_ERRORS:
            return None
        response, target = delivery.response, event.reply_target
        if (
            delivery.status != ResponseDeliveryStatus.DELIVERED or response is None or target is None
            or delivery.sent_at is None or delivery.response_id != response.response_id
            or delivery.response_id != response_id
        ):
            return None
        old_target = response.reply_target
        if (
            (old_target.adapter, old_target.instance_id) != (target.adapter, target.instance_id)
            or {key: value for key, value in old_target.address.items() if key not in _REPLY_METADATA}
            != {key: value for key, value in target.address.items() if key not in _REPLY_METADATA}
            or (direct and old_target.address.get("actor_id") != target.address.get("actor_id"))
        ):
            return None
        texts: list[str] = []
        attachment_ids: set[str] = set()
        for item in response.items:
            if isinstance(item, ResponseTextItem):
                texts.append(item.text)
            elif isinstance(item, ResponseInputRequestItem):
                texts.append(item.prompt)
                texts.extend(f"{label}. {option}" for label, option in zip("ABC", item.options))
            elif isinstance(item, ResponseConfirmationRequestItem):
                texts.append(item.prompt)
            elif isinstance(item, ResponseAttachmentItem):
                attachment_ids.add(item.attachment.attachment_id)
        attachments = self._attachment_rows(response_id, event, attachment_ids) if attachment_ids else []
        return _dialogue_message("assistant", "\n".join(texts), attachments, response_id)

    def _attachment_rows(
        self, source_id: str, caller: InboundEvent, allowed: set[str] | None = None,
    ) -> list[dict[str, Any]]:
        if self._describe_attachments is None:
            return []
        try:
            rows = self._describe_attachments(source_id, caller=caller)
        except _READ_ERRORS:
            return []
        return [
            row for row in rows if row.get("source_id") == source_id
            and (allowed is None or row.get("attachment_id") in allowed)
        ][:_ATTACHMENT_LIMIT]


def _dialogue_message(
    role: str, text: str, attachments: list[dict[str, Any]], source_id: str | None = None,
) -> ChatMessage | None:
    text = text.strip()
    encoded = text.encode("utf-8")
    if len(encoded) > _TEXT_MESSAGE_BYTES:
        text = encoded[:_TEXT_MESSAGE_BYTES].decode("utf-8", errors="ignore") + " [truncated]"
    lines = [text] if text else []
    readable = False
    for row in attachments[:_ATTACHMENT_LIMIT]:
        descriptor = {
            key: (row[key][:128] if key == "filename" and isinstance(row[key], str) else row[key])
            for key in ("source_id", "attachment_id", "media_type", "filename", "mime_type", "size_bytes",
                        "status", "read_kind", "read_capability_id")
            if type(row.get(key)) in (str, int)
        }
        readable |= isinstance(descriptor.get("read_capability_id"), str)
        lines.append("Historical attachment: " + json.dumps(descriptor, ensure_ascii=True, separators=(",", ":")))
    if readable:
        lines.append(
            "Historical references have not been opened. When needed, use beichen_describe_capability with the "
            "read_capability_id as name and target_kind=tool."
        )
    if not lines:
        return None
    return ChatMessage(
        role="user" if role == "user" else "assistant",
        content=[ContentPart(type="text", text="\n".join(lines))],
        context_source_information_id=source_id,
    )


def _bounded_messages(newest_first: Iterable[ChatMessage]) -> list[ChatMessage]:
    retained: list[ChatMessage] = []
    remaining = _TOTAL_BYTES
    for message in newest_first:
        size = len((message.content[0].text or "").encode("utf-8"))
        if size > remaining:
            break
        remaining -= size
        retained.append(message)
        if len(retained) >= _MESSAGE_LIMIT:
            break
    return retained[::-1]
