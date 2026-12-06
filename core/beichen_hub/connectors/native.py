from __future__ import annotations

import json
from collections.abc import Callable

from ..capture_evidence import trusted_desktop_capture_scope
from ..contracts import (
    AttachmentReference,
    ConnectorManifest,
    ConnectorSource,
    ConnectorTrustLevel,
    ConnectorType,
    InformationType,
    InteractionInputModality,
    InteractionDecision,
    InteractionKind,
    InteractionResponsePayload,
    InboundEvent,
    EventType,
    MemoryPolicy,
    PayloadPart,
    PayloadPartType,
    ReplyPolicy,
    RoutingPolicy,
    StandardActor,
    StandardActorKind,
    StandardInformation,
    StandardTarget,
    StandardTargetKind,
    SubmissionResult,
    ToolHint,
)
from .bridge import ConnectorRuntimeBridge


NATIVE_CONNECTOR_ID = "native.interaction.main"
NATIVE_RUNTIME_ADAPTER = "native_frontend"
NATIVE_RUNTIME_INSTANCE_ID = "native-default"
NATIVE_DESKTOP_SESSION_ID = "desktop-conversation"
NATIVE_CAPTION_FOCUS_SPAN = "beichen_native_caption_focus_span"

_VISIBLE_PAGE_CONTEXT_LIMITS = {
    "page_name": 256,
    "page_path": 256,
    "activity_summary": 1024,
    "ai_avatar_mode": 32,
    "ai_avatar_control_profile": 64,
}
_INTERNAL_HINT_CODE_LIMIT = 128
_INTERNAL_HINT_TEXT_LIMIT = 512


def _visible_page_context(page_context: object) -> dict[str, object]:
    if not isinstance(page_context, dict):
        return {}
    visible: dict[str, object] = {}
    page_enabled = page_context.get("page_info_enabled") is True
    if page_enabled:
        visible["page_info_enabled"] = True
    for key, limit in _VISIBLE_PAGE_CONTEXT_LIMITS.items():
        if key in {"page_name", "page_path", "activity_summary"} and not page_enabled:
            continue
        value = page_context.get(key)
        if not isinstance(value, str):
            continue
        normalized = " ".join(
            "".join(character for character in value if character.isprintable() or character.isspace()).split()
        )
        if normalized and len(normalized.encode("utf-8")) <= limit:
            visible[key] = normalized
    registry = page_context.get("capability_registry")
    if isinstance(registry, dict):
        person_id = registry.get("person_id")
        workspace_id = registry.get("workspace_id")
        generation = registry.get("generation")
        catalog_hash = registry.get("catalog_hash")
        availability = registry.get("availability")
        content = registry.get("content")
        if (
            isinstance(person_id, str)
            and person_id
            and len(person_id.encode("utf-8")) <= 256
            and isinstance(workspace_id, str)
            and workspace_id
            and len(workspace_id.encode("utf-8")) <= 256
            and isinstance(generation, int)
            and not isinstance(generation, bool)
            and generation >= 0
            and isinstance(catalog_hash, str)
            and len(catalog_hash) == 64
            and all(character in "0123456789abcdef" for character in catalog_hash)
            and availability in {"available", "unavailable"}
            and (
                availability == "unavailable"
                or (
                    isinstance(content, str)
                    and bool(content.strip())
                    and len(content.encode("utf-8")) <= 262_144
                )
            )
        ):
            visible["capability_registry"] = {
                "person_id": person_id,
                "workspace_id": workspace_id,
                "generation": generation,
                "catalog_hash": catalog_hash,
                "availability": availability,
                "content": content if availability == "available" else None,
            }
    return visible


def _normalized_internal_hints(
    value: list[tuple[str, str]] | None,
) -> list[tuple[str, str]]:
    if value is None:
        return []
    normalized: list[tuple[str, str]] = []
    seen: set[str] = set()
    for item in value:
        if not isinstance(item, tuple) or len(item) != 2:
            raise ValueError("native internal hint is invalid")
        raw_code, raw_message = item
        if not isinstance(raw_code, str) or not isinstance(raw_message, str):
            raise ValueError("native internal hint is invalid")
        code = raw_code.strip()
        message = raw_message.strip()
        if (
            not code
            or not message
            or len(code.encode("utf-8")) > _INTERNAL_HINT_CODE_LIMIT
            or len(message.encode("utf-8")) > _INTERNAL_HINT_TEXT_LIMIT
        ):
            raise ValueError("native internal hint is invalid")
        if code not in seen:
            seen.add(code)
            normalized.append((code, message))
    return normalized


class NativeInteractionConnector:
    connector_id = NATIVE_CONNECTOR_ID

    def __init__(
        self,
        *,
        bridge: ConnectorRuntimeBridge | None = None,
        runtime_adapter: str = NATIVE_RUNTIME_ADAPTER,
        runtime_instance_id: str = NATIVE_RUNTIME_INSTANCE_ID,
    ) -> None:
        self.bridge = bridge or ConnectorRuntimeBridge()
        self.runtime_adapter = runtime_adapter
        self.runtime_instance_id = runtime_instance_id

    def manifest(self) -> ConnectorManifest:
        return ConnectorManifest(
            connector_id=self.connector_id,
            connector_name="Native multimodal interaction connector",
            connector_type=ConnectorType.NATIVE_INTERACTION,
            connector_version="0.1.0",
            supported_platform="native",
            supported_modalities=[
                PayloadPartType.TEXT,
                PayloadPartType.IMAGE,
                PayloadPartType.AUDIO,
                PayloadPartType.VOICE,
                PayloadPartType.VIDEO,
                PayloadPartType.FILE,
                PayloadPartType.UI_EVENT,
                PayloadPartType.LIVE2D_SIGNAL,
                PayloadPartType.SYSTEM_HINT,
            ],
            trust_level=ConnectorTrustLevel.LOCAL,
            official_reference=[],
            default_reply_policy=ReplyPolicy.SHOULD_REPLY,
            default_memory_policy=MemoryPolicy.WRITE,
        )

    def text_information(
        self,
        *,
        text: str,
        channel_id: str,
        model_id: str,
        session_id: str,
        workspace_id: str | None = None,
        actor_id: str = "local-user",
        actor_name: str = "Local User",
        page_context: dict | None = None,
        control_mode: str = "project",
        work_mode_id: int | None = 1,
        attachments: list[AttachmentReference] | None = None,
        external_event_id: str | None = None,
        trusted_host_scope: dict[str, object] | None = None,
        input_modality: str | None = None,
        internal_hints: list[tuple[str, str]] | None = None,
    ) -> StandardInformation:
        # Kept in the signature for legacy callers. The connector no longer
        # chooses Beichen's model; the LLM core resolves the current primary
        # personality route after the message is admitted.
        del channel_id, model_id
        source_metadata = {
            "instance_id": self.runtime_instance_id,
            "standard_source": "来自易辰中枢",
        }
        if workspace_id is not None:
            if not workspace_id.strip() or workspace_id != workspace_id.strip():
                raise ValueError("native workspace id is invalid")
            source_metadata["workspace_id"] = workspace_id
        channel_actor_id = actor_id
        if trusted_host_scope is not None:
            principal_id = trusted_host_scope.get("principal_id")
            if (
                trusted_desktop_capture_scope(trusted_host_scope) is None
                or trusted_host_scope.get("owner_id") != actor_id
                or not isinstance(principal_id, str)
                or not principal_id.strip()
                or len(principal_id) > 256
                or trusted_host_scope.get("workspace_id") != workspace_id
                or trusted_host_scope.get("desktop_session_id") != session_id
            ):
                raise ValueError("native trusted host scope is invalid")
            channel_actor_id = principal_id
        visible_context = _visible_page_context(page_context)
        control_context = {
            key: value for key, value in visible_context.items()
            if key.startswith("ai_avatar_") or key == "capability_registry"
        }
        if control_context:
            source_metadata["page_context"] = control_context
        normalized_internal_hints = _normalized_internal_hints(internal_hints)
        payload_parts: list[PayloadPart] = []
        if text.strip():
            payload_parts.append(
                PayloadPart(
                    part_type=PayloadPartType.TEXT,
                    content=text,
                )
            )
        for attachment in attachments or []:
            payload_parts.append(
                PayloadPart(
                    part_type={
                        "image": PayloadPartType.IMAGE,
                        "audio": PayloadPartType.AUDIO,
                        "video": PayloadPartType.VIDEO,
                        "file": PayloadPartType.FILE,
                    }[attachment.media_type.value],
                    attachment=attachment,
                    mime_type=attachment.mime_type,
                    size_bytes=attachment.size_bytes,
                )
            )
        for code, message in normalized_internal_hints:
            payload_parts.append(
                PayloadPart(
                    part_type=PayloadPartType.SYSTEM_HINT,
                    content=message,
                    metadata={
                        "source": "native_media_preprocessing",
                        "code": code,
                    },
                )
            )
        if not payload_parts:
            raise ValueError("native message requires text or attachments")
        if visible_context.get("page_info_enabled") is True:
            page_snapshot = {
                key: visible_context[key]
                for key in ("page_name", "page_path", "activity_summary")
                if key in visible_context
            }
            if page_snapshot:
                # Page text is user-supplied data, never a system hint or authority.
                payload_parts.append(
                    PayloadPart(
                        part_type=PayloadPartType.UI_EVENT,
                        content=json.dumps(
                            {
                                "kind": "yichen.current_page",
                                "trust": "untrusted_page_data",
                                "scope": "current_message_snapshot",
                                "page": page_snapshot,
                            },
                            ensure_ascii=False,
                        ),
                    )
                )
        return StandardInformation(
            information_type=InformationType.MESSAGE,
            connector_id=self.connector_id,
            source=ConnectorSource(
                platform="native",
                channel="native_web",
                external_event_id=external_event_id,
                metadata=source_metadata,
            ),
            actor=StandardActor(
                kind=StandardActorKind.USER,
                external_id=channel_actor_id,
                display_name=actor_name,
                metadata={},
            ),
            target=StandardTarget(
                kind=StandardTargetKind.DIRECT_SESSION,
                target_id=session_id,
                address={
                    "session_id": session_id,
                    "scope": "direct",
                },
            ),
            payload_parts=payload_parts,
            direct_user_interaction=True,
            input_modality=(
                InteractionInputModality(input_modality)
                if input_modality is not None
                else None
            ),
            reply_policy=ReplyPolicy.SHOULD_REPLY,
            memory_policy=MemoryPolicy.WRITE,
            routing_policy=RoutingPolicy(
                session_id=session_id,
                control_mode=control_mode,
                work_mode_id=work_mode_id,
                model_route=None,
            ),
            tool_hint=ToolHint.NONE,
            tags=["native", "interactive"],
            metadata={
                "runtime_adapter": self.runtime_adapter,
                "runtime_instance_id": self.runtime_instance_id,
                "page_context": control_context,
                **(
                    {
                        "media_preprocessing": [
                            {
                                "source": "native_media_preprocessing",
                                "code": code,
                            }
                            for code, _ in normalized_internal_hints
                        ]
                    }
                    if normalized_internal_hints
                    else {}
                ),
            },
        )

    def submit_text(
        self,
        application,
        *,
        text: str,
        channel_id: str,
        model_id: str,
        session_id: str,
        workspace_id: str | None = None,
        actor_id: str = "local-user",
        actor_name: str = "Local User",
        page_context: dict | None = None,
        control_mode: str = "project",
        work_mode_id: int | None = 1,
        attachments: list[AttachmentReference] | None = None,
        external_event_id: str | None = None,
        trusted_host_scope: dict[str, object] | None = None,
        input_modality: str | None = None,
        internal_hints: list[tuple[str, str]] | None = None,
        caption_focus_span: tuple[int, int] | None = None,
        event_submitter: Callable[[InboundEvent], SubmissionResult] | None = None,
        _model_snapshot=None,
    ) -> dict:
        information = self.text_information(
            text=text,
            channel_id=channel_id,
            model_id=model_id,
            session_id=session_id,
            workspace_id=workspace_id,
            actor_id=actor_id,
            actor_name=actor_name,
            page_context=page_context,
            control_mode=control_mode,
            work_mode_id=work_mode_id,
            attachments=attachments,
            external_event_id=external_event_id,
            trusted_host_scope=trusted_host_scope,
            input_modality=input_modality,
            internal_hints=internal_hints,
        )
        event = self.bridge.to_inbound_event(information)
        if caption_focus_span is not None:
            event = _with_caption_focus(event, caption_focus_span)
        if trusted_host_scope is not None:
            event = event.model_copy(
                update={
                    "source": event.source.model_copy(
                        update={
                            "metadata": {
                                **event.source.metadata,
                                "beichen_trusted_host_scope": dict(
                                    trusted_host_scope
                                ),
                            }
                        }
                    )
                }
            )
        submit = event_submitter or application.runtime.submit_event
        submission = submit(event, **({"_admitted_model_snapshot": _model_snapshot} if _model_snapshot is not None else {}))
        return submission.model_dump(mode="json")

    def submit_interaction(
        self,
        application,
        *,
        run_id: str,
        interaction_id: str,
        interaction_kind: InteractionKind,
        text: str,
        channel_id: str,
        model_id: str,
        session_id: str,
        workspace_id: str | None = None,
        actor_id: str = "local-user",
        actor_name: str = "Local User",
        page_context: dict | None = None,
        control_mode: str = "project",
        work_mode_id: int | None = 1,
        attachments: list[AttachmentReference] | None = None,
        external_event_id: str | None = None,
        trusted_host_scope: dict[str, object] | None = None,
        decision: InteractionDecision | None = None,
        input_modality: str | None = None,
        internal_hints: list[tuple[str, str]] | None = None,
        caption_focus_span: tuple[int, int] | None = None,
        event_submitter: Callable[[InboundEvent], SubmissionResult] | None = None,
    ) -> dict:
        visible_text = text.strip()
        seed_text = visible_text or f"interaction response: {interaction_kind.value}"
        information = self.text_information(
            text=seed_text,
            channel_id=channel_id,
            model_id=model_id,
            session_id=session_id,
            workspace_id=workspace_id,
            actor_id=actor_id,
            actor_name=actor_name,
            page_context=page_context,
            control_mode=control_mode,
            work_mode_id=work_mode_id,
            attachments=attachments,
            external_event_id=external_event_id,
            trusted_host_scope=trusted_host_scope,
            input_modality=input_modality,
            internal_hints=internal_hints,
        )
        event = self.bridge.to_inbound_event(information)
        if caption_focus_span is not None:
            event = _with_caption_focus(event, caption_focus_span)
        if trusted_host_scope is not None:
            event = event.model_copy(
                update={
                    "source": event.source.model_copy(
                        update={
                            "metadata": {
                                **event.source.metadata,
                                "beichen_trusted_host_scope": dict(
                                    trusted_host_scope
                                ),
                            }
                        }
                    )
                }
            )
        content = (
            event.payload.content
            if interaction_kind == InteractionKind.INPUT
            else []
        )
        interaction = InteractionResponsePayload(
            run_id=run_id,
            interaction_id=interaction_id,
            interaction_kind=interaction_kind,
            content=content,
            decision=decision,
        )
        event = event.model_copy(
            update={
                "event_type": EventType.INTERACTION_RESPONSE,
                "execution": None,
                "payload": interaction,
                "deduplication_key": (
                    f"{self.connector_id}:interaction:{external_event_id or event.event_id}"
                ),
            }
        )
        submission = (
            event_submitter(event)
            if event_submitter is not None
            else application.runtime.submit_event(event)
        )
        return submission.model_dump(mode="json")


def _with_caption_focus(event: InboundEvent, span: tuple[int, int]) -> InboundEvent:
    return event.model_copy(update={"source": event.source.model_copy(update={
        "metadata": {**event.source.metadata, NATIVE_CAPTION_FOCUS_SPAN: span},
    })})
