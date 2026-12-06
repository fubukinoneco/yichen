from __future__ import annotations

from typing import Any

from ..contracts import (
    ActorKind,
    ActorReference,
    AttachmentContentPart,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ConnectorSource,
    ContentPart,
    ControlMode,
    EventType,
    ExecutionContext,
    HubResponse,
    HubResponseKind,
    InformationType,
    MentionContentPart,
    MentionTargetKind,
    MessagePayload,
    ModelRoute,
    OutputType,
    PayloadPart,
    PayloadPartType,
    ReferenceContentPart,
    ReferenceKind,
    ReplyTarget,
    ResponseAttachmentItem,
    ResponseConfirmationRequestItem,
    ResponseErrorItem,
    ResponseInputRequestItem,
    ResponseStatusItem,
    ResponseTextItem,
    RoutingPolicy,
    SessionContext,
    SessionScope,
    SourceContext,
    StandardActor,
    StandardActorKind,
    StandardInformation,
    StandardOutputAction,
    StandardTarget,
    StandardTargetKind,
    StructuredContentPart,
    SystemEventPayload,
    TextContentPart,
)


class ConnectorRuntimeBridge:
    def to_inbound_event(self, information: StandardInformation):
        from ..contracts import InboundEvent

        event_type, payload = self._payload_for(information)
        adapter = self._runtime_adapter(information)
        instance_id = self._runtime_instance_id(information)
        page_context = information.source.metadata.get("page_context")
        reply_requested = information.reply_policy.value not in {
            "no_reply",
            "silent_task",
        }
        reply_target = None
        if reply_requested:
            reply_target = ReplyTarget(
                adapter=adapter,
                instance_id=instance_id,
                address={
                    **(
                        information.target.address
                        or {"target_id": information.target.target_id}
                    ),
                    "actor_id": information.actor.external_id,
                    "actor_display_name": information.actor.display_name,
                    "reply_to_external_message_id": (
                        information.source.external_event_id
                    ),
                },
                reply_to_external_message_id=(
                    information.source.external_event_id
                ),
                metadata={
                    "connector_id": information.connector_id,
                    "target_kind": information.target.kind.value,
                },
            )
        return InboundEvent(
            deduplication_key=self._deduplication_key(information),
            event_type=event_type,
            occurred_at=information.timestamp,
            source=SourceContext(
                adapter=adapter,
                instance_id=instance_id,
                module_id=information.connector_id,
                external_event_id=information.source.external_event_id,
                metadata={
                    "connector_id": information.connector_id,
                    "source": information.source.model_dump(mode="json"),
                    "reply_policy": information.reply_policy.value,
                    "memory_policy": information.memory_policy.value,
                    "tool_hint": information.tool_hint.value,
                    "tags": information.tags,
                    **(
                        {"page_context": page_context}
                        if isinstance(page_context, dict)
                        else {}
                    ),
                },
            ),
            actor=self._actor(information.actor),
            session=self._session(information.target, information.routing_policy),
            direct_user_interaction=information.direct_user_interaction,
            reply_target=reply_target,
            execution=self._execution(
                information.routing_policy,
                event_type,
                reply_requested=reply_requested,
            ),
            payload=payload,
            raw_payload=information.metadata.get("raw_payload"),
            metadata={
                "standard_information": information.model_dump(mode="json"),
                **(
                    {
                        "inbound_handling_candidate": information.reply_decision.model_dump(
                            mode="json"
                        )
                    }
                    if information.reply_decision is not None
                    else {}
                ),
            },
        )

    def response_to_output_action(
        self,
        response: HubResponse,
    ) -> StandardOutputAction:
        target = StandardTarget(
            kind=self._target_kind_from_scope(
                str(response.reply_target.address.get("scope", "direct"))
            ),
            target_id=str(
                response.reply_target.address.get("session_id")
                or response.reply_target.address.get("target_id")
                or response.reply_target.address
            ),
            address=response.reply_target.address,
            metadata=response.reply_target.metadata,
        )
        return StandardOutputAction(
            case_id=response.run_id,
            connector_id=str(
                response.metadata.get("connector_id")
                or response.reply_target.adapter
            ),
            target=target,
            output_type=self._output_type(response),
            payload_parts=[
                part
                for item in response.items
                for part in self._response_item_parts(item)
            ],
            metadata={
                "response_id": response.response_id,
                "response_kind": response.kind.value,
                "sequence": response.sequence,
                "inbound_event_id": response.inbound_event_id,
            },
        )

    def _payload_for(
        self,
        information: StandardInformation,
    ) -> tuple[EventType, Any]:
        content = [
            self._content_part(part)
            for part in information.payload_parts
        ]
        if information.information_type in {
            InformationType.NOTICE,
            InformationType.SYSTEM,
            InformationType.OBSERVATION,
            InformationType.FEEDBACK,
        }:
            return (
                EventType.SYSTEM_EVENT,
                SystemEventPayload(
                    event_name=information.information_type.value,
                    content=content,
                    data={
                        "connector_id": information.connector_id,
                        "tool_hint": information.tool_hint.value,
                        "tags": information.tags,
                    },
                ),
            )
        return EventType.MESSAGE, MessagePayload(content=content)

    def _content_part(self, part: PayloadPart) -> ContentPart:
        if part.part_type == PayloadPartType.TEXT:
            return TextContentPart(text=part.content or "")
        if part.part_type == PayloadPartType.MENTION:
            target_kind = MentionTargetKind(
                str(part.metadata.get("target_kind", "user"))
            )
            return MentionContentPart(
                target_kind=target_kind,
                external_id=(
                    None if target_kind == MentionTargetKind.EVERYONE else (
                        str(part.metadata["external_id"])
                        if "external_id" in part.metadata
                        else part.content
                    )
                ),
                display_name=part.alt_text,
                metadata=part.metadata,
            )
        if part.part_type == PayloadPartType.REPLY_REF:
            return ReferenceContentPart(
                reference_kind=ReferenceKind.MESSAGE,
                reference_id=part.content or part.part_id,
                excerpt=part.alt_text,
                metadata=part.metadata,
            )
        if part.part_type in {
            PayloadPartType.IMAGE,
            PayloadPartType.AUDIO,
            PayloadPartType.VOICE,
            PayloadPartType.VIDEO,
            PayloadPartType.FILE,
            PayloadPartType.CAMERA_FRAME,
        }:
            return AttachmentContentPart(
                attachment=part.attachment or self._attachment_from_asset(part)
            )
        return StructuredContentPart(
            content_type=part.part_type.value,
            data={
                "part_id": part.part_id,
                "content": part.content,
                "asset_ref": (
                    part.asset_ref.model_dump(mode="json")
                    if part.asset_ref is not None
                    else None
                ),
                "alt_text": part.alt_text,
                "transcript": part.transcript,
                "metadata": part.metadata,
            },
        )

    @staticmethod
    def _attachment_from_asset(part: PayloadPart) -> AttachmentReference:
        if part.asset_ref is None:
            raise ValueError("attachment payload is missing asset_ref")
        media_type = {
            PayloadPartType.IMAGE: AttachmentMediaType.IMAGE,
            PayloadPartType.AUDIO: AttachmentMediaType.AUDIO,
            PayloadPartType.VOICE: AttachmentMediaType.AUDIO,
            PayloadPartType.VIDEO: AttachmentMediaType.VIDEO,
            PayloadPartType.FILE: AttachmentMediaType.FILE,
            PayloadPartType.CAMERA_FRAME: AttachmentMediaType.IMAGE,
        }[part.part_type]
        locator_kind = AttachmentLocatorKind.PROVIDER
        locator_value = part.asset_ref.asset_id
        provider: str | None = "connector_asset"
        if part.asset_ref.uri is not None:
            locator_kind = (
                AttachmentLocatorKind.URL
                if part.asset_ref.uri.startswith(("http://", "https://"))
                else AttachmentLocatorKind.LOCAL_PATH
            )
            locator_value = part.asset_ref.uri
            provider = None
        return AttachmentReference(
            media_type=media_type,
            filename=part.asset_ref.filename,
            mime_type=part.mime_type or part.asset_ref.mime_type,
            size_bytes=part.size_bytes or part.asset_ref.size_bytes,
            locators=[
                AttachmentLocator(
                    kind=locator_kind,
                    value=locator_value,
                    provider=provider,
                    temporary=part.asset_ref.temporary,
                )
            ],
            metadata={
                "connector_asset_id": part.asset_ref.asset_id,
                **part.asset_ref.metadata,
            },
        )

    @staticmethod
    def _actor(actor: StandardActor) -> ActorReference:
        kind = {
            StandardActorKind.USER: ActorKind.USER,
            StandardActorKind.SYSTEM: ActorKind.SYSTEM,
            StandardActorKind.SENSOR: ActorKind.SERVICE,
            StandardActorKind.BOT: ActorKind.SERVICE,
            StandardActorKind.CONNECTOR: ActorKind.SERVICE,
            StandardActorKind.SERVICE: ActorKind.SERVICE,
        }[actor.kind]
        return ActorReference(
            kind=kind,
            external_id=actor.external_id,
            display_name=actor.display_name,
            metadata={
                "standard_actor_kind": actor.kind.value,
                **actor.metadata,
            },
        )

    @staticmethod
    def _session(
        target: StandardTarget,
        routing: RoutingPolicy,
    ) -> SessionContext:
        scope = {
            StandardTargetKind.DIRECT_SESSION: SessionScope.DIRECT,
            StandardTargetKind.GROUP_SESSION: SessionScope.GROUP,
            StandardTargetKind.CHANNEL: SessionScope.CHANNEL,
            StandardTargetKind.THREAD: SessionScope.THREAD,
            StandardTargetKind.ENVIRONMENT: SessionScope.SYSTEM,
            StandardTargetKind.SYSTEM: SessionScope.SYSTEM,
            StandardTargetKind.INTERNAL: SessionScope.INTERNAL,
        }[target.kind]
        return SessionContext(
            session_id=routing.session_id,
            scope=scope,
            external_id=target.target_id,
            thread_id=target.thread_id,
            metadata={
                "target_kind": target.kind.value,
                **target.metadata,
            },
        )

    @staticmethod
    def _execution(
        routing: RoutingPolicy,
        event_type: EventType,
        *,
        reply_requested: bool,
    ) -> ExecutionContext | None:
        if event_type != EventType.MESSAGE or not reply_requested:
            return None
        model_route = routing.model_route
        return ExecutionContext(
            control_mode=ControlMode(routing.control_mode),
            model_route=(
                ModelRoute(
                    channel_id=model_route.channel_id,
                    model_id=model_route.model_id,
                    route_name=model_route.route_name,
                    credential_ref=model_route.credential_ref,
                )
                if model_route is not None
                else None
            ),
            work_mode_id=routing.work_mode_id,
        )

    @staticmethod
    def _runtime_adapter(information: StandardInformation) -> str:
        return str(information.metadata.get("runtime_adapter") or information.connector_id)

    @staticmethod
    def _runtime_instance_id(information: StandardInformation) -> str:
        return str(
            information.metadata.get("runtime_instance_id")
            or information.source.metadata.get("instance_id")
            or "default"
        )

    @staticmethod
    def _deduplication_key(information: StandardInformation) -> str:
        external = information.source.external_event_id
        if external:
            return f"{information.connector_id}:{external}"
        return f"{information.connector_id}:{information.information_id}"

    @staticmethod
    def _output_type(response: HubResponse) -> OutputType:
        if response.kind == HubResponseKind.INTERACTION:
            return OutputType.SHOW_UI_CARD
        if any(isinstance(item, ResponseAttachmentItem) for item in response.items):
            return OutputType.SEND_MULTIMODAL
        if response.kind == HubResponseKind.PROGRESS:
            return OutputType.SHOW_NOTIFICATION
        return OutputType.SEND_MESSAGE

    @staticmethod
    def _response_item_parts(item: Any) -> list[PayloadPart]:
        if isinstance(item, ResponseTextItem):
            return [
                PayloadPart(
                    part_type=PayloadPartType.TEXT,
                    content=item.text,
                )
            ]
        if isinstance(item, ResponseStatusItem):
            return [
                PayloadPart(
                    part_type=PayloadPartType.SYSTEM_HINT,
                    content=item.text,
                    metadata={"status": item.status.value},
                )
            ]
        if isinstance(item, ResponseErrorItem):
            return [
                PayloadPart(
                    part_type=PayloadPartType.SYSTEM_HINT,
                    content=item.message,
                    metadata={
                        "code": item.code,
                        "retryable": item.retryable,
                        "details": item.details,
                    },
                )
            ]
        if isinstance(item, ResponseAttachmentItem):
            attachment = item.attachment
            return [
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
            ]
        if isinstance(item, (ResponseInputRequestItem, ResponseConfirmationRequestItem)):
            return [
                PayloadPart(
                    part_type=PayloadPartType.UI_EVENT,
                    content=item.prompt,
                    metadata=item.model_dump(mode="json"),
                )
            ]
        raise TypeError(f"unsupported response item: {type(item).__name__}")

    @staticmethod
    def _target_kind_from_scope(scope: str) -> StandardTargetKind:
        return {
            "group": StandardTargetKind.GROUP_SESSION,
            "channel": StandardTargetKind.CHANNEL,
            "thread": StandardTargetKind.THREAD,
            "system": StandardTargetKind.SYSTEM,
            "internal": StandardTargetKind.INTERNAL,
        }.get(scope, StandardTargetKind.DIRECT_SESSION)


def connector_source(platform: str, **metadata: Any) -> ConnectorSource:
    return ConnectorSource(platform=platform, metadata=metadata)
