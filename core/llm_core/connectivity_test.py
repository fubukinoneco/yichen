from __future__ import annotations

import base64
import io
import queue
import time
import wave
from dataclasses import dataclass
from typing import Any

from .contracts import (
    ChatMessage,
    ContentPart,
    EventType,
    LLMInput,
    LLMRequest,
    LLMRoute,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    Operation,
)
from .runtime import LLMCoreRuntime


@dataclass(slots=True)
class ConnectivityResult:
    task_id: str
    success: bool
    queue_seconds: float | None
    first_event_seconds: float | None
    total_seconds: float
    error: dict[str, Any] | None


class ConnectivityTester:
    def __init__(self, runtime: LLMCoreRuntime) -> None:
        self.runtime = runtime

    def test(
        self,
        *,
        channel_id: str,
        model_id: str,
        operation: Operation = Operation.CHAT,
        timeout_seconds: float = 30,
    ) -> ConnectivityResult:
        request = self._minimal_request(channel_id, model_id, operation)
        started = time.monotonic()
        task_id = self.runtime.submit(request)
        first_event: float | None = None
        queue_seconds: float | None = None
        deferred = []
        try:
            while time.monotonic() - started < timeout_seconds:
                remaining = max(0.01, timeout_seconds - (time.monotonic() - started))
                try:
                    event = self.runtime.get_event(timeout=remaining)
                except queue.Empty:
                    break
                if event.task_id != task_id:
                    deferred.append(event)
                    continue
                queue_seconds = event.timing.queue_seconds
                if (
                    first_event is None
                    and event.event_type
                    not in {EventType.TASK_STARTED, EventType.STREAM_STARTED}
                ):
                    first_event = time.monotonic() - started
                if event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}:
                    return ConnectivityResult(
                        task_id=task_id,
                        success=event.event_type == EventType.TASK_COMPLETED,
                        queue_seconds=queue_seconds,
                        first_event_seconds=first_event,
                        total_seconds=time.monotonic() - started,
                        error=event.error.model_dump(mode="json") if event.error else None,
                    )
            return ConnectivityResult(
                task_id=task_id,
                success=False,
                queue_seconds=queue_seconds,
                first_event_seconds=first_event,
                total_seconds=time.monotonic() - started,
                error={"code": "QUEUE-003", "message": "connectivity test timed out"},
            )
        finally:
            self.runtime.put_events_back(deferred)

    @staticmethod
    def _minimal_request(
        channel_id: str,
        model_id: str,
        operation: Operation,
    ) -> LLMRequest:
        route = LLMRoute(channel_id=channel_id, model_id=model_id)
        if operation in {Operation.CHAT, Operation.IMAGE_UNDERSTANDING}:
            value = LLMInput(
                messages=[
                    ChatMessage(
                        role="user",
                        content=[ContentPart(type="text", text="Reply with OK.")],
                    )
                ]
            )
        elif operation == Operation.EMBEDDING:
            value = LLMInput(texts=["connectivity test"])
        elif operation == Operation.RERANK:
            value = LLMInput(query="test", documents=["test", "other"])
        elif operation in {Operation.IMAGE_GENERATION, Operation.VIDEO_GENERATION}:
            value = LLMInput(prompt="A plain blue square.")
        elif operation == Operation.SPEECH_TO_TEXT:
            value = LLMInput(
                media=MediaAsset(
                    media_type="audio",
                    filename="silence.wav",
                    sources=[
                        MediaSource(
                            kind=MediaSourceType.BASE64,
                            value=ConnectivityTester._silent_wav_base64(),
                            mime_type="audio/wav",
                        )
                    ],
                )
            )
        else:
            value = LLMInput(text="Connectivity test.")
        return LLMRequest(route=route, operation=operation, input=value)

    @staticmethod
    def _silent_wav_base64() -> str:
        buffer = io.BytesIO()
        with wave.open(buffer, "wb") as audio:
            audio.setnchannels(1)
            audio.setsampwidth(2)
            audio.setframerate(8000)
            audio.writeframes(b"\x00\x00" * 800)
        return base64.b64encode(buffer.getvalue()).decode("ascii")
