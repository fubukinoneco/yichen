from __future__ import annotations

import json
import math
import re
import time
from collections.abc import Iterable
from typing import Any, Callable, Literal

from ....contracts import (
    ChatMessage,
    ChatOutput,
    ChatOutputItem,
    ContentPart,
    ErrorInfo,
    LLMRequest,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    Operation,
    ReasoningOutputItem,
    TextOutputItem,
    ToolCall,
    ToolCallOutputItem,
    ToolChoiceMode,
    UsageInfo,
)
from ...base import (
    ProviderAdapter,
    ProviderError,
    ProviderEvent,
    ProviderResult,
    chat_model_defaults,
    parse_tool_arguments,
    tool_message_text,
)
from ...http_transport import HttpTransport, current_provider_cancellation_check, current_provider_request_budget
from ...base import is_private_model_invocation, uses_assembled_chat_stream
from ...chat_events import assembled_events, chat_provider_items
from ...native_search import collect_search_sources, search_receipt
from ..openai.adapter import OpenAIAdapter


class GLMAdapter(ProviderAdapter):
    provider_id = "glm"
    operations = frozenset({Operation.CHAT, Operation.EMBEDDING, Operation.RERANK, Operation.IMAGE_GENERATION,
                            Operation.VIDEO_GENERATION, Operation.TEXT_TO_SPEECH, Operation.SPEECH_TO_TEXT})
    streams_tools = True

    def __init__(self, channel, runtime, artifacts) -> None:
        super().__init__(channel, runtime, artifacts)
        self.transport = HttpTransport(
            base_url=channel.base_url,
            headers=dict(channel.headers),
            timeout_seconds=runtime.retry.timeout_seconds,
            dynamic_headers=self._bearer_authorization_headers,
        )

    def execute(
        self,
        request: LLMRequest,
        progress: Callable[[ProviderEvent], None] | None = None,
        resume_state: dict[str, Any] | None = None,
    ) -> ProviderResult:
        self._require_key()
        if request.operation == Operation.VIDEO_GENERATION:
            return self._video(request, progress, resume_state)
        handlers = {
            Operation.CHAT: self._chat,
            Operation.EMBEDDING: self._embedding,
            Operation.RERANK: self._rerank,
            Operation.IMAGE_GENERATION: self._image,
            Operation.SPEECH_TO_TEXT: self._speech_to_text,
            Operation.TEXT_TO_SPEECH: self._text_to_speech,
        }
        handler = handlers.get(request.operation)
        if handler is None:
            raise self._unsupported(
                f"GLM operation is not implemented: {request.operation}"
            )
        return handler(request)

    def stream(self, request: LLMRequest) -> Iterable[ProviderEvent]:
        self._require_key()
        if request.operation != Operation.CHAT:
            raise self._unsupported("GLM streaming is implemented for chat only")
        payload = self._chat_payload(request, stream=True)
        if uses_assembled_chat_stream():
            yield from assembled_events(self, request, "/chat/completions", payload,
                                        lambda data: self._chat_result(data, request))
            return
        finish_reason: str | None = None
        usage: UsageInfo | None = None
        for event in self.transport.stream_sse(
            "POST",
            "/chat/completions",
            json_body=payload,
        ):
            if event.get("error"):
                error = event["error"]
                message = (
                    error.get("message")
                    if isinstance(error, dict)
                    else error
                )
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-004",
                        module="REMOTE",
                        message=str(message or "GLM streaming response failed"),
                        retryable=True,
                    )
                )
            if event.get("usage"):
                usage = self._usage(event["usage"])
            choices = event.get("choices") or []
            if not choices:
                continue
            choice = choices[0]
            delta = choice.get("delta") or {}
            if delta.get("reasoning_content"):
                yield ProviderEvent(
                    kind="delta",
                    data={"reasoning": delta["reasoning_content"]},
                )
            if delta.get("content"):
                yield ProviderEvent(kind="delta", data={"text": delta["content"]})
            if choice.get("finish_reason") is not None:
                finish_reason = choice["finish_reason"]
        if finish_reason is None:
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message="GLM stream ended without a finish reason",
                    retryable=True,
                )
            )
        yield ProviderEvent(
            kind="completed",
            data={"finish_reason": finish_reason},
            usage=usage,
        )

    def reconnect(self) -> None:
        self.transport.reconnect()

    def close(self) -> None:
        self.transport.close()

    def _chat(self, request: LLMRequest) -> ProviderResult:
        data = self.transport.request_json(
            "POST",
            "/chat/completions",
            json_body=self._chat_payload(request, stream=False),
        )
        return self._chat_result(data, request)

    def _chat_result(self, data, request):
        if not isinstance(data, dict):
            raise self._bad_response("GLM returned a non-JSON response")
        try:
            choice = data["choices"][0]
            message = choice["message"]
        except (KeyError, IndexError, TypeError) as exc:
            raise self._bad_response("GLM response has no message") from exc
        items: list[ChatOutputItem] = []
        if message.get("reasoning_content") is not None:
            items.append(ReasoningOutputItem(text=message["reasoning_content"]))
        if message.get("content"):
            items.append(TextOutputItem(text=message["content"]))
        for value in message.get("tool_calls") or []:
            function = value.get("function") or {}
            call_id = value.get("id")
            name = function.get("name")
            if not call_id or not name:
                raise self._bad_response("GLM tool call is missing ID or function name")
            items.append(
                ToolCallOutputItem(
                    tool_call=ToolCall(
                        call_id=str(call_id),
                        name=str(name),
                        arguments=parse_tool_arguments(
                            function.get("arguments"),
                            provider_id=self.provider_id,
                        ),
                        metadata={
                            key: item
                            for key, item in value.items()
                            if key not in {"id", "function"}
                        },
                    )
                )
            )
        if not items:
            raise self._bad_response("GLM response has no output items")
        output = ChatOutput(
            items=items,
            finish_reason=choice.get("finish_reason"),
            provider_response_id=data.get("id"),
        )
        normalized = output.to_event_data()
        if is_private_model_invocation():
            normalized = chat_provider_items(normalized)
            if "web_search_options" in request.parameters.provider_options and any(
                "web_search" in container for container in (data, choice, message)
            ):
                receipt = search_receipt("glm_chat", (source for container in (data, choice, message)
                    for source in collect_search_sources(container.get("web_search"))))
                normalized["native_web_search"] = receipt
                if receipt["sources"]:
                    normalized["web_sources"] = receipt["sources"]
        return ProviderResult(
            data=normalized,
            usage=self._usage(data.get("usage")),
        )

    def _embedding(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        payload = {
            "model": model.provider_model,
            "input": request.input.texts,
            **request.parameters.provider_options,
        }
        if request.parameters.dimensions:
            payload["dimensions"] = request.parameters.dimensions
        data = self.transport.request_json("POST", "/embeddings", json_body=payload)
        if not isinstance(data, dict):
            raise self._bad_response("GLM returned a non-JSON embedding response")
        embeddings = [
            item["embedding"]
            for item in sorted(data.get("data", []), key=lambda item: item.get("index", 0))
        ]
        return ProviderResult(
            data={"embeddings": embeddings, "provider_model": data.get("model")},
            usage=self._usage(data.get("usage")),
        )

    def _rerank(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        payload = {
            "model": model.provider_model,
            "query": request.input.query,
            "documents": request.input.documents,
            **request.parameters.provider_options,
        }
        data = self.transport.request_json("POST", "/rerank", json_body=payload)
        if not isinstance(data, dict):
            raise self._bad_response("GLM returned a non-JSON rerank response")
        return ProviderResult(
            data={
                "results": data.get("results") or data.get("data") or [],
                "provider_response_id": data.get("id"),
            },
            usage=self._usage(data.get("usage")),
        )

    def _image(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        payload = {
            "model": model.provider_model,
            "prompt": request.input.prompt,
            **model.default_parameters,
            **request.parameters.provider_options,
        }
        if request.parameters.size:
            payload["size"] = request.parameters.size
        if request.parameters.quality:
            payload["quality"] = request.parameters.quality
        data = self.transport.request_json(
            "POST",
            "/images/generations",
            json_body=payload,
        )
        if not isinstance(data, dict):
            raise self._bad_response("GLM returned a non-JSON image response")
        artifacts = [
            self._media_from_item(item, "image", "image/png")
            for item in data.get("data", [])
        ]
        return ProviderResult(
            data={"created": data.get("created")},
            artifacts=self._materialize(artifacts, request),
        )

    def _video(
        self,
        request: LLMRequest,
        progress: Callable[[ProviderEvent], None] | None,
        resume_state: dict[str, Any] | None,
    ) -> ProviderResult:
        if is_private_model_invocation():
            self._video_poll_policy()
        resumed_task_id = (resume_state or {}).get("provider_task_id")
        if resumed_task_id:
            task_id = str(resumed_task_id)
            if progress:
                progress(
                    ProviderEvent(
                        kind="progress",
                        data={"provider_task_id": task_id, "status": "RESUMED"},
                    )
                )
            return self._poll_video(task_id, request, progress)
        model = self._model(request)
        payload = {
            "model": model.provider_model,
            "prompt": request.input.prompt,
            **model.default_parameters,
            **request.parameters.provider_options,
        }
        if request.parameters.duration_seconds:
            payload["duration"] = request.parameters.duration_seconds
        data = self.transport.request_json(
            "POST",
            "/videos/generations",
            json_body=payload,
        )
        if not isinstance(data, dict):
            raise self._bad_response("GLM returned a non-JSON video submission response")
        submitted_task_id = data.get("id") or data.get("task_id")
        if (is_private_model_invocation() and (not isinstance(submitted_task_id, str)
                or not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", submitted_task_id))):
            raise self._video_unknown()
        if not submitted_task_id:
            raise self._bad_response("GLM video response has no task id")
        task_id = str(submitted_task_id)
        if progress:
            progress(
                ProviderEvent(
                    kind="progress",
                    data={"provider_task_id": task_id, "status": "SUBMITTED"},
                )
            )
        return self._poll_video(task_id, request, progress)

    def _poll_video(
        self,
        task_id: str,
        request: LLMRequest,
        progress: Callable[[ProviderEvent], None] | None,
    ) -> ProviderResult:
        interval = float(self.channel.options.get("video_poll_interval_seconds", 2))
        timeout = float(self.channel.options.get("video_poll_timeout_seconds", 600))
        deadline = time.monotonic() + timeout
        private = is_private_model_invocation()
        if private:
            timeout, interval = self._video_poll_policy()
            budget = current_provider_request_budget()
            deadline = min(time.monotonic() + timeout, budget.deadline if budget is not None else float("inf"))
        poll_errors = 0
        while time.monotonic() < deadline:
            try:
                data = self.transport.request_json("GET", f"/async-result/{task_id}")
                poll_errors = 0
            except ProviderError as exc:
                if private and exc.error.code != "TASK-CANCELLED":
                    raise self._video_unknown() from None
                if exc.error.retryable and poll_errors < self.runtime.retry.max_retries:
                    poll_errors += 1
                    time.sleep(self.runtime.retry.retry_interval_seconds)
                    continue
                raise ProviderError(
                    exc.error.model_copy(update={"retryable": False}),
                    status_code=exc.status_code,
                ) from exc
            if not isinstance(data, dict):
                if private:
                    raise self._video_unknown()
                raise self._bad_response("GLM returned a non-JSON video status response")
            status = str(data.get("task_status") or data.get("status") or "").upper()
            if progress:
                progress(
                    ProviderEvent(
                        kind="progress",
                        data={"provider_task_id": task_id, "status": status or "PROCESSING"},
                    )
                )
            if status in {"SUCCESS", "SUCCEEDED", "COMPLETED"}:
                items = data.get("video_result") or data.get("data") or []
                artifacts = [
                    self._media_from_item(item, "video", "video/mp4")
                    for item in items
                ]
                return ProviderResult(
                    data={"provider_task_id": task_id, "status": status},
                    artifacts=self._materialize(artifacts, request),
                )
            if status in {"FAIL", "FAILED"}:
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-004",
                        module="REMOTE",
                        message=data.get("message") or "GLM video generation failed",
                    )
                )
            if private:
                if status not in {"PROCESSING", "PENDING", "RUNNING", "QUEUED", "SUBMITTED"}:
                    raise self._video_unknown()
                stop = min(deadline, time.monotonic() + interval)
                check = current_provider_cancellation_check()
                while time.monotonic() < stop:
                    if check is not None and check():
                        raise ProviderError(ErrorInfo(code="TASK-CANCELLED", module="TASK", message="Video polling cancelled."))
                    time.sleep(min(0.05, max(0.0, stop - time.monotonic())))
            else:
                time.sleep(interval)
        if private:
            raise self._video_unknown()
        raise ProviderError(
            ErrorInfo(
                code="QUEUE-003",
                module="QUEUE",
                message=f"GLM video task timed out: {task_id}",
                retryable=False,
            )
        )

    def _video_poll_policy(self):
        budget = self.channel.options.get("video_poll_timeout_seconds", 600)
        delay = self.channel.options.get("video_poll_interval_seconds", 2)
        if (type(budget) not in (int, float) or not math.isfinite(budget) or not 0 < budget <= 7200
                or type(delay) not in (int, float) or not math.isfinite(delay) or not 0.05 <= delay <= 30):
            raise self._unsupported("Invalid GLM video polling configuration")
        return float(budget), float(delay)

    @staticmethod
    def _video_unknown():
        return ProviderError(ErrorInfo(code="furnace.result_unknown", module="REMOTE",
                                       message="The original video job did not deliver a confirmed result."))

    def _speech_to_text(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        media = request.input.media
        assert media is not None
        content, mime_type, filename = self.artifacts.read_bytes(media)
        data = self.transport.request_json(
            "POST",
            "/audio/transcriptions",
            data={
                "model": model.provider_model,
                **{
                    key: str(value)
                    for key, value in request.parameters.provider_options.items()
                },
            },
            files={"file": (filename, content, mime_type)},
        )
        if not isinstance(data, dict):
            raise self._bad_response("GLM returned a non-JSON transcription response")
        return ProviderResult(data={"text": data.get("text", ""), "provider": data})

    def _text_to_speech(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        payload = {
            "model": model.provider_model,
            "input": request.input.text,
            **model.default_parameters,
            **request.parameters.provider_options,
        }
        if request.parameters.voice:
            payload["voice"] = request.parameters.voice
        if request.parameters.audio_format:
            payload["response_format"] = request.parameters.audio_format
        data = self.transport.request_json("POST", "/audio/speech", json_body=payload)
        if not isinstance(data, dict):
            raise self._bad_response("GLM returned a non-JSON speech response")
        source_value = (
            data.get("url")
            or data.get("audio_url")
            or (data.get("data") or {}).get("url")
        )
        encoded = data.get("audio") or data.get("b64_json")
        if source_value:
            source = MediaSource(
                kind=MediaSourceType.URL,
                value=source_value,
                mime_type="audio/mpeg",
                temporary=True,
            )
        elif encoded:
            source = MediaSource(
                kind=MediaSourceType.BASE64,
                value=encoded,
                mime_type="audio/mpeg",
            )
        else:
            raise self._bad_response("GLM speech response has no audio data")
        artifact = MediaAsset(media_type="audio", sources=[source])
        return ProviderResult(artifacts=self._materialize([artifact], request))

    def _chat_payload(self, request: LLMRequest, *, stream: bool) -> dict[str, Any]:
        if request.tools and stream and not uses_assembled_chat_stream():
            raise self._unsupported("GLM streaming tool calls are not implemented")
        if request.tools and request.tool_choice.mode != ToolChoiceMode.AUTO:
            raise self._unsupported("GLM currently supports automatic tool choice only")
        model = self._model(request)
        parameters = {
            **chat_model_defaults(model.default_parameters),
            **request.parameters.model_dump(exclude_none=True),
        }
        provider_options = parameters.pop("provider_options", {})
        parameters.pop("artifact_policy", None)
        payload = {
            "model": model.provider_model,
            "messages": [
                self._chat_message(message)
                for message in request.input.messages or []
            ],
            "stream": stream,
            **parameters,
            **provider_options,
        }
        if request.tools:
            payload["tools"] = [
                {
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                        **(
                            {"strict": tool.strict}
                            if tool.strict is not None
                            else {}
                        ),
                    },
                }
                for tool in request.tools
            ]
            payload["tool_choice"] = "auto"
        if is_private_model_invocation():
            if request.parameters.response_format is not None:
                payload["response_format"] = OpenAIAdapter._chat_completions_response_format(request.parameters.response_format)
            if "web_search_options" in payload:
                payload.pop("web_search_options")
                payload.setdefault("tools", []).append({"type": "web_search", "web_search": {
                    "enable": True, "search_engine": "search_pro", "search_result": True}})
                payload["tool_choice"] = "auto"
        return payload

    def _chat_message(self, message: ChatMessage) -> dict[str, Any]:
        if message.role == "tool":
            return {
                "role": "tool",
                "tool_call_id": message.tool_call_id,
                "content": tool_message_text(message),
            }
        result: dict[str, Any] = {
            "role": message.role,
            "content": (
                [self._chat_part(part) for part in message.content]
                if message.content
                else None
            ),
        }
        if message.tool_calls:
            result["tool_calls"] = [
                {
                    "id": call.call_id,
                    "type": "function",
                    "function": {
                        "name": call.name,
                        "arguments": json.dumps(
                            call.arguments,
                            ensure_ascii=False,
                            separators=(",", ":"),
                        ),
                    },
                }
                for call in message.tool_calls
            ]
        return result

    def _chat_part(self, part: ContentPart) -> dict[str, Any]:
        if part.type == "text":
            return {"type": "text", "text": part.text}
        assert part.media is not None
        source = self.artifacts.choose_source(part.media)
        if source.kind == MediaSourceType.URL:
            value: Any = {"url": source.value}
        elif source.kind == MediaSourceType.PROVIDER_FILE:
            value = {"file_id": source.value}
        else:
            value = {"url": self.artifacts.to_data_uri(source)}
        type_map = {
            "image": "image_url",
            "video": "video_url",
            "audio": "input_audio",
            "file": "file_url",
        }
        return {"type": type_map[part.type], type_map[part.type]: value}

    def _model(self, request: LLMRequest):
        return next(
            model
            for model in self.channel.models
            if model.model_id == request.route.model_id
        )

    def _require_key(self) -> None:
        self._require_api_key()

    def _materialize(
        self,
        artifacts: list[MediaAsset],
        request: LLMRequest,
    ) -> list[MediaAsset]:
        return [
            self.artifacts.materialize(item, request.parameters.artifact_policy)
            for item in artifacts
        ]

    @staticmethod
    def _media_from_item(
        item: dict[str, Any],
        media_type: Literal["image", "audio", "video", "file"],
        mime_type: str,
    ) -> MediaAsset:
        url = item.get("url") or item.get("video_url") or item.get("image_url")
        encoded = item.get("b64_json") or item.get("base64")
        if url:
            source = MediaSource(
                kind=MediaSourceType.URL,
                value=url,
                mime_type=mime_type,
                temporary=True,
            )
        elif encoded:
            source = MediaSource(
                kind=MediaSourceType.BASE64,
                value=encoded,
                mime_type=mime_type,
            )
        else:
            raise GLMAdapter._bad_response("generated media has no URL or base64 data")
        return MediaAsset(media_type=media_type, sources=[source])

    @staticmethod
    def _usage(value: dict[str, Any] | None) -> UsageInfo | None:
        if not value:
            return None
        return UsageInfo(
            input_tokens=value.get("prompt_tokens"),
            output_tokens=value.get("completion_tokens"),
            total_tokens=value.get("total_tokens"),
            provider_usage=value,
        )

    @staticmethod
    def _unsupported(message: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(code="MSG-002", module="MSG", message=message)
        )

    @staticmethod
    def _bad_response(message: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(code="REMOTE-006", module="REMOTE", message=message)
        )
