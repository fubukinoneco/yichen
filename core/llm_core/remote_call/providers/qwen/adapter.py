from __future__ import annotations

import json
import time
from collections.abc import Iterable
from typing import Any
from urllib.parse import urlsplit
from uuid import uuid4

from websockets.sync.client import connect as ws_connect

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
    dynamic_http_timeout_seconds,
    parse_tool_arguments,
    tool_message_text,
)
from ...http_transport import HttpTransport
from ...base import is_private_model_invocation, uses_assembled_chat_stream
from ...chat_events import assembled_events, chat_provider_items
from ...native_search import collect_search_sources, search_receipt
from ..openai.adapter import OpenAIAdapter


class QwenAdapter(ProviderAdapter):
    """OpenAI Chat Completions adapter for Alibaba Model Studio Qwen."""

    provider_id = "qwen"
    operations = frozenset({Operation.CHAT, Operation.IMAGE_UNDERSTANDING, Operation.EMBEDDING,
                            Operation.TEXT_TO_SPEECH, Operation.SPEECH_TO_TEXT})
    streams_tools = True

    def __init__(self, channel, runtime, artifacts) -> None:
        super().__init__(channel, runtime, artifacts)
        self.transport = HttpTransport(
            base_url=self._compatible_mode_base(channel.base_url),
            headers={**channel.headers, "Content-Type": "application/json"},
            timeout_seconds=runtime.retry.timeout_seconds,
            dynamic_headers=self._bearer_authorization_headers,
        )

    def execute(
        self,
        request: LLMRequest,
        progress=None,
        resume_state=None,
    ) -> ProviderResult:
        self._validate(request)
        if request.operation == Operation.EMBEDDING:
            return self._embedding(request)
        if request.operation == Operation.TEXT_TO_SPEECH:
            return self._tts(request)
        if request.operation == Operation.SPEECH_TO_TEXT:
            return self._stt(request)
        data = self.transport.request_json(
            "POST",
            "/chat/completions",
            json_body=self._chat_payload(request, stream=False),
            timeout_seconds=dynamic_http_timeout_seconds(
                request,
                self.runtime.retry.timeout_seconds,
                hard_ceiling=self.runtime.retry.timeout_is_hard_ceiling,
                fixed_budget=self.runtime.retry.timeout_is_fixed_budget,
            ),
        )
        return self._chat_result(data, request)

    def _chat_result(self, data, request):
        if not isinstance(data, dict):
            raise self._bad_response("Qwen returned a non-JSON response")
        try:
            choice = data["choices"][0]
            message = choice["message"]
        except (KeyError, IndexError, TypeError) as exc:
            raise self._bad_response("Qwen response has no message") from exc

        output = ChatOutput(
            items=self._output_items(message),
            finish_reason=choice.get("finish_reason"),
            provider_response_id=data.get("id"),
        )
        normalized = output.to_event_data()
        if is_private_model_invocation():
            normalized = chat_provider_items(normalized)
            sources = (source for container in (data, choice, message) for name in ("search_info", "citations")
                       for source in collect_search_sources(container.get(name)))
            receipt = search_receipt("qwen_chat", sources, empty_is_success=True)
            if receipt["sources"]:
                normalized["web_sources"] = receipt["sources"]
            if "web_search_options" in request.parameters.provider_options:
                normalized["native_web_search"] = receipt
        return ProviderResult(
            data=normalized,
            usage=self._usage(data.get("usage")),
        )

    def stream(self, request: LLMRequest) -> Iterable[ProviderEvent]:
        self._validate(request)
        if uses_assembled_chat_stream():
            yield from assembled_events(self, request, "/chat/completions", self._chat_payload(request, stream=True),
                                        lambda data: self._chat_result(data, request))
            return
        finish_reason: str | None = None
        usage: UsageInfo | None = None
        for event in self.transport.stream_sse(
            "POST",
            "/chat/completions",
            json_body=self._chat_payload(request, stream=True),
            timeout_seconds=dynamic_http_timeout_seconds(
                request,
                self.runtime.retry.timeout_seconds,
                hard_ceiling=self.runtime.retry.timeout_is_hard_ceiling,
                fixed_budget=self.runtime.retry.timeout_is_fixed_budget,
            ),
        ):
            if event.get("error"):
                error = event["error"]
                message = error.get("message") if isinstance(error, dict) else error
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-004",
                        module="REMOTE",
                        message=str(message or "Qwen streaming response failed"),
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
                    data={"reasoning": str(delta["reasoning_content"])},
                )
            if delta.get("content"):
                yield ProviderEvent(
                    kind="delta",
                    data={"text": str(delta["content"])},
                )
            if choice.get("finish_reason") is not None:
                finish_reason = choice["finish_reason"]
        if finish_reason is None:
            raise self._bad_response("Qwen stream ended without a finish reason")
        yield ProviderEvent(
            kind="completed",
            data={"finish_reason": finish_reason},
            usage=usage,
        )

    def reconnect(self) -> None:
        self.transport.reconnect()

    def close(self) -> None:
        self.transport.close()

    def _validate(self, request: LLMRequest) -> None:
        self._require_api_key()
        if request.operation not in {
            Operation.CHAT,
            Operation.IMAGE_UNDERSTANDING,
            Operation.EMBEDDING,
            Operation.TEXT_TO_SPEECH,
            Operation.SPEECH_TO_TEXT,
        }:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message=f"Qwen operation is not implemented: {request.operation}",
                )
            )
        if request.operation == Operation.CHAT and request.stream and request.tools and not uses_assembled_chat_stream():
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="Qwen streaming tool calls are not implemented",
                )
            )

    def _embedding(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "input": request.input.texts,
        }
        if request.parameters.dimensions:
            payload["dimensions"] = request.parameters.dimensions
        payload.update(request.parameters.provider_options)
        data = self.transport.request_json(
            "POST",
            "/embeddings",
            json_body=payload,
        )
        if not isinstance(data, dict):
            raise self._bad_response("Qwen returned a non-JSON embedding response")
        embeddings = [
            item["embedding"]
            for item in sorted(
                data.get("data", []),
                key=lambda item: item.get("index", 0),
            )
        ]
        return ProviderResult(
            data={
                "embeddings": embeddings,
                "provider_model": data.get("model"),
            },
            usage=self._usage(data.get("usage")),
        )

    def _tts(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        defaults = model.default_parameters or {}
        text = (request.input.text or "").strip()
        if not text:
            raise self._bad_response("Qwen TTS requires text input")
        voice = (
            request.parameters.voice
            or (self.channel.options or {}).get("voice")
            or defaults.get("voice")
            or "Cherry"
        )
        payload = {
            "model": model.provider_model,
            "input": {
                "text": text,
                "voice": voice,
                **request.parameters.provider_options,
            },
        }
        if request.parameters.audio_format:
            payload["parameters"] = {"audio_format": request.parameters.audio_format}
        data = self.transport.request_json(
            "POST",
            self._api_v1_path("/services/aigc/multimodal-generation/generation"),
            json_body=payload,
        )
        if not isinstance(data, dict):
            raise self._bad_response("Qwen returned a non-JSON TTS response")
        output = data.get("output") or {}
        audio = output.get("audio") or {}
        url = audio.get("url")
        encoded = audio.get("data")
        if url:
            source = MediaSource(
                kind=MediaSourceType.URL,
                value=str(url),
                mime_type="audio/wav",
                temporary=True,
            )
        elif encoded:
            source = MediaSource(
                kind=MediaSourceType.BASE64,
                value=str(encoded),
                mime_type="audio/wav",
            )
        else:
            raise self._bad_response("Qwen TTS response has no audio data")
        artifact = MediaAsset(
            media_type="audio",
            sources=[source],
            filename="speech.wav",
        )
        return ProviderResult(artifacts=self._materialize([artifact], request))

    def _stt(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        options = dict(self.channel.options or {})
        ws_url = str(options.get("stt_ws_url") or self._default_stt_ws_url())
        media = request.input.media
        assert media is not None
        content, _, _ = self.artifacts.read_bytes(media)
        task_id = str(uuid4())
        model_name = model.provider_model or "paraformer-realtime-v2"
        parameters: dict[str, Any] = {
            "format": "wav",
            "sample_rate": 16000,
            "disfluency_removal_enabled": False,
            "language_hints": ["zh"],
            **request.parameters.provider_options,
        }
        run_task = {
            "header": {
                "action": "run-task",
                "task_id": task_id,
                "streaming": "duplex",
            },
            "payload": {
                "task_group": "audio",
                "task": "asr",
                "function": "recognition",
                "model": model_name,
                "parameters": parameters,
                "input": {},
            },
        }
        finish_task = {
            "header": {
                "action": "finish-task",
                "task_id": task_id,
                "streaming": "duplex",
            },
            "payload": {"input": {}},
        }
        headers = {
            "Authorization": f"Bearer {self._credential_value(required=True) or ''}"
        }
        sentences: list[str] = []
        with ws_connect(
            ws_url,
            additional_headers=headers,
            close_timeout=5,
            open_timeout=15,
        ) as connection:
            connection.send(json.dumps(run_task, ensure_ascii=False))
            self._wait_dashscope_event(connection, "task-started", task_id)
            chunk_size = 64 * 1024
            chunks = [
                content[offset : offset + chunk_size]
                for offset in range(0, len(content), chunk_size)
            ]
            if not chunks:
                chunks = [b""]
            for chunk in chunks:
                connection.send(chunk)
            connection.send(json.dumps(finish_task, ensure_ascii=False))
            deadline = time.monotonic() + max(
                30.0,
                min(120.0, float(self.runtime.retry.timeout_seconds)),
            )
            while time.monotonic() < deadline:
                message = connection.recv(
                    timeout=max(0.1, deadline - time.monotonic())
                )
                if isinstance(message, bytes):
                    continue
                try:
                    event = json.loads(message)
                except json.JSONDecodeError:
                    continue
                header = event.get("header") or {}
                if header.get("task_id") != task_id:
                    continue
                event_name = header.get("event")
                if event_name == "result-generated":
                    sentence = (
                        ((event.get("payload") or {}).get("output") or {})
                        .get("sentence")
                        or {}
                    )
                    text = sentence.get("text")
                    if sentence.get("sentence_end") and isinstance(text, str):
                        sentences.append(text)
                elif event_name == "task-failed":
                    raise ProviderError(
                        ErrorInfo(
                            code="REMOTE-004",
                            module="REMOTE",
                            message=str(
                                header.get("error_message")
                                or header.get("error_code")
                                or "Qwen STT task failed"
                            ),
                            retryable=True,
                            details={"provider_error": event},
                        )
                    )
                elif event_name == "task-finished":
                    break
            else:
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-006",
                        module="REMOTE",
                        message="Qwen STT timed out waiting for a final result.",
                        retryable=True,
                    )
                )
        text = "".join(sentences).strip()
        return ProviderResult(data={"text": text, "provider": "qwen"})

    @staticmethod
    def _wait_dashscope_event(connection, expected: str, task_id: str) -> None:
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            message = connection.recv(timeout=max(0.1, deadline - time.monotonic()))
            if isinstance(message, bytes):
                continue
            try:
                event = json.loads(message)
            except json.JSONDecodeError:
                continue
            header = event.get("header") or {}
            if header.get("event") == expected and header.get("task_id") == task_id:
                return
            if header.get("event") == "task-failed":
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-004",
                        module="REMOTE",
                        message=str(
                            header.get("error_message")
                            or header.get("error_code")
                            or "Qwen STT task failed"
                        ),
                        retryable=True,
                        details={"provider_error": event},
                    )
                )
        raise ProviderError(
            ErrorInfo(
                code="REMOTE-006",
                module="REMOTE",
                message=f"Qwen STT did not receive {expected} before timeout.",
                retryable=True,
            )
        )

    def _default_stt_ws_url(self) -> str:
        try:
            endpoint = urlsplit(self.channel.base_url)
            host = endpoint.hostname or ""
            secure = (endpoint.scheme in ("https", "wss") and endpoint.port in (None, 443)
                      and endpoint.username is None and endpoint.password is None)
        except ValueError:
            secure, host = False, ""
        workspace = host.removesuffix(".cn-beijing.maas.aliyuncs.com")
        beijing_workspace = workspace != host and bool(workspace) and "." not in workspace
        if secure and (host == "dashscope.aliyuncs.com" or beijing_workspace):
            return f"wss://{host}/api-ws/v1/inference"
        raise ProviderError(ErrorInfo(code="REMOTE-001", module="REMOTE",
            message="Qwen Paraformer requires a Beijing endpoint or an explicitly configured STT URL."))

    @staticmethod
    def _compatible_mode_base(value: str) -> str:
        base = value.rstrip("/")
        if base.endswith("/compatible-mode/v1"):
            return base
        return f'{base.removesuffix("/api/v1")}/compatible-mode/v1'

    def _api_v1_path(self, path: str) -> str:
        base = self.channel.base_url.rstrip("/")
        if base.endswith("/compatible-mode/v1"):
            base = base[: -len("/compatible-mode/v1")]
        if not base.endswith("/api/v1"):
            base = f"{base}/api/v1"
        return f"{base}{path}"

    def _chat_payload(self, request: LLMRequest, *, stream: bool) -> dict[str, Any]:
        model = self._model(request)
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "messages": [
                self._chat_message(message)
                for message in request.input.messages or []
            ],
            "stream": stream,
            **chat_model_defaults(model.default_parameters),
        }
        if request.parameters.temperature is not None:
            payload["temperature"] = request.parameters.temperature
        if request.parameters.top_p is not None:
            payload["top_p"] = request.parameters.top_p
        if request.parameters.max_tokens is not None:
            payload["max_tokens"] = request.parameters.max_tokens
        if request.parameters.stop is not None:
            payload["stop"] = request.parameters.stop
        payload.update(request.parameters.provider_options)
        if is_private_model_invocation():
            if request.parameters.response_format is not None:
                payload["response_format"] = OpenAIAdapter._chat_completions_response_format(request.parameters.response_format)
            if "web_search_options" in payload:
                payload.pop("web_search_options")
                payload["enable_search"] = True
                payload["search_options"] = {"forced_search": True}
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
            payload["tool_choice"] = self._tool_choice(request)
        if stream:
            payload.setdefault("stream_options", {"include_usage": True})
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
            "content": self._chat_content(message.content),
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

    def _output_items(self, message: dict[str, Any]) -> list[ChatOutputItem]:
        items: list[ChatOutputItem] = []
        if message.get("reasoning_content"):
            items.append(
                ReasoningOutputItem(text=str(message["reasoning_content"]))
            )
        if message.get("content"):
            items.append(TextOutputItem(text=str(message["content"])))
        for value in message.get("tool_calls") or []:
            function = value.get("function") or {}
            call_id = value.get("id")
            name = function.get("name")
            if not call_id or not name:
                raise self._bad_response(
                    "Qwen tool call is missing ID or function name"
                )
            items.append(
                ToolCallOutputItem(
                    tool_call=ToolCall(
                        call_id=str(call_id),
                        name=str(name),
                        arguments=parse_tool_arguments(
                            function.get("arguments"),
                            provider_id=self.provider_id,
                        ),
                    )
                )
            )
        if not items:
            raise self._bad_response("Qwen response has no output items")
        return items

    @staticmethod
    def _tool_choice(request: LLMRequest) -> Any:
        if request.tool_choice.mode == ToolChoiceMode.NAMED:
            return {
                "type": "function",
                "function": {"name": request.tool_choice.name},
            }
        return request.tool_choice.mode.value

    def _model(self, request: LLMRequest):
        return next(
            model
            for model in self.channel.models
            if model.model_id == request.route.model_id
        )

    def _materialize(
        self,
        artifacts: list[MediaAsset],
        request: LLMRequest,
    ) -> list[MediaAsset]:
        return [
            self.artifacts.materialize(item, request.parameters.artifact_policy)
            for item in artifacts
        ]

    def _chat_content(
        self,
        parts: list[ContentPart],
    ) -> str | list[dict[str, Any]] | None:
        if all(part.type == "text" for part in parts):
            text = "".join(part.text or "" for part in parts)
            return text if text else None
        content: list[dict[str, Any]] = []
        for part in parts:
            if part.type == "text":
                content.append({"type": "text", "text": part.text or ""})
                continue
            if part.type != "image" or part.media is None:
                raise self._unsupported_input(part.type)
            source = self.artifacts.choose_source(part.media)
            if source.kind == MediaSourceType.PROVIDER_FILE:
                raise self._unsupported_input("provider file image")
            image_url = (
                source.value
                if source.kind == MediaSourceType.URL
                else self.artifacts.to_data_uri(source)
            )
            content.append(
                {"type": "image_url", "image_url": {"url": image_url}}
            )
        return content

    @staticmethod
    def _unsupported_input(media_type: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(
                code="MSG-002",
                module="MSG",
                message=f"Qwen adapter does not support {media_type} input",
            )
        )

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
    def _bad_response(message: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(code="REMOTE-006", module="REMOTE", message=message)
        )
