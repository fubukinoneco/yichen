"""Automatic speech is a delivery option, not a model tool invocation."""
from __future__ import annotations

from .contracts import (
    ActorKind, ActorReference, EventType, HubRunStatus, InboundEvent,
    ResponseDeliveryStatus, SystemEventPayload, TextContentPart, utc_now,
)
from .speech import safe_speech_preparation_error

SPEECH_FAILURE_EVENT = "beichen.speech.delivery_failed"


def is_speech_delivery_feedback(event: InboundEvent) -> bool:
    return (
        event.event_type == EventType.SYSTEM_EVENT
        and isinstance(event.payload, SystemEventPayload)
        and event.payload.event_name == SPEECH_FAILURE_EVENT
        and event.actor.kind == ActorKind.SERVICE
        and event.actor.external_id == "beichen-speech-delivery"
        and event.metadata.get("trusted_internal_event") is True
        and event.metadata.get("automatic_speech_disabled") is True
        and event.deduplication_key == f"speech-feedback:{event.payload.data.get('response_id')}"
    )


def submit_speech_failure(runtime, response, error_code: str):
    """Only a confirmed text fallback may produce the text-delivered fact."""
    delivered = runtime.inspect_response(response.response_id)
    if delivered.status != ResponseDeliveryStatus.DELIVERED:
        return None
    record = runtime.get_run_record(response.run_id)
    if record.state.status == HubRunStatus.CANCELLED:
        return None
    origin = record.root_event
    if is_speech_delivery_feedback(origin):
        return None
    error_code = safe_speech_preparation_error(error_code)
    event = InboundEvent(
        deduplication_key=f"speech-feedback:{response.response_id}",
        occurred_at=utc_now(),
        event_type=EventType.SYSTEM_EVENT,
        source=origin.source,
        session=origin.session,
        actor=ActorReference(kind=ActorKind.SERVICE, external_id="beichen-speech-delivery"),
        execution=origin.execution,
        reply_target=response.reply_target,
        payload=SystemEventPayload(
            event_name=SPEECH_FAILURE_EVENT,
            content=[TextContentPart(text=(
                "原文已成功发送。仅本次自动语音处理失败，不要因此重复发送原文。"
                "你可以决定是否需要修复或补发语音。"
                f"关联输出：{response.response_id}；语音错误：{error_code}。"
            ))],
            data={"response_id": response.response_id, "run_id": response.run_id,
                  "error_code": error_code, "text_delivered": True},
        ),
        metadata={"trusted_internal_event": True, "automatic_speech_disabled": True},
    )
    return runtime.submit_event(event)
