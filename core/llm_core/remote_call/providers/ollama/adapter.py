from __future__ import annotations

import base64
import json
from collections.abc import Iterable
from typing import Any

from ....contracts import (
    ChatMessage,
    ChatOutput,
    ChatOutputItem,
    ContentPart,
    ErrorInfo,
    LLMRequest,
    MediaSourceType,
    Operation,
    ReasoningOutputItem,
    TextOutputItem,
    ToolCall,
    ToolCallOutputItem,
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
from ...http_transport import HttpTransport
from ...base import dynamic_http_timeout_seconds, is_private_model_invocation
from ...chat_events import chat_provider_items
from ...http_transport import current_provider_cancellation_check
from core.openai_wire import InvalidStream, ResponsesStream


class OllamaAdapter(ProviderAdapter):
    """Adapter for Ollama's native ``/api/chat`` protocol."""

    provider_id = "ollama"
    operations = frozenset({Operation.CHAT})

    def __init__(self, channel, runtime, artifacts) -> None:
        super().__init__(channel, runtime, artifacts)
        self.transport = HttpTransport(
            base_url=channel.base_url,
            headers={**channel.headers, "Content-Type": "application/json"},
            timeout_seconds=runtime.retry.timeout_seconds,
            dynamic_headers=(
                self._bearer_authorization_headers
                if channel.auth_kind == "bearer"
                else None
            ),
        )

    def execute(
        self,
        request: LLMRequest,
        progress=None,
        resume_state=None,
    ) -> ProviderResult:
        self._validate(request)
        if is_private_model_invocation():
            return self._private_chat(request)
        data = self.transport.request_json(
            "POST",
            "/chat",
            json_body=self._chat_payload(request, stream=False),
        )
        if not isinstance(data, dict):
            raise self._bad_response("Ollama returned a non-JSON response")
        if error := data.get("error"):
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-004",
                    module="REMOTE",
                    message=str(error),
                    retryable=True,
                )
            )
        message = data.get("message")
        if not isinstance(message, dict):
            raise self._bad_response("Ollama response has no message")
        output = self._chat_output(message, data)
        return ProviderResult(
            data=output.to_event_data(),
            usage=self._usage(data),
        )

    def _private_chat(self, request):
        payload = self._chat_payload(request, stream=True)
        timeout = dynamic_http_timeout_seconds(request, self.runtime.retry.timeout_seconds,
            hard_ceiling=self.runtime.retry.timeout_is_hard_ceiling, fixed_budget=self.runtime.retry.timeout_is_fixed_budget)
        text, reasoning, calls = [], [], []
        completed = None
        try:
            with self.transport.bounded_event_body("/chat", json_body=payload, timeout_seconds=timeout) as (body, exchange):
                for line in ResponsesStream.iter_lines(body, allow_unterminated=True):
                    check = current_provider_cancellation_check()
                    if check is not None and check():
                        raise ProviderError(ErrorInfo(code="TASK-CANCELLED", module="TASK", message="Ollama request cancelled."))
                    if not line:
                        continue
                    value = json.loads(line)
                    if not isinstance(value, dict) or value.get("error") or completed is not None:
                        raise InvalidStream()
                    message = value.get("message", {})
                    if not isinstance(message, dict):
                        raise InvalidStream()
                    for key, parts in (("content", text), ("thinking", reasoning)):
                        if isinstance(message.get(key), str):
                            parts.append(message[key])
                    if isinstance(message.get("tool_calls"), list):
                        calls.extend(message["tool_calls"])
                        if len(calls) > 128:
                            raise InvalidStream()
                    if value.get("done") is True:
                        completed = value
                        exchange.report(value, ollama=True)
                if completed is None:
                    raise InvalidStream()
        except (ValueError, RecursionError):
            raise self._bad_response("Ollama stream was invalid or incomplete") from None
        output = self._chat_output({"content": "".join(text), "thinking": "".join(reasoning), "tool_calls": calls}, completed)
        return ProviderResult(data=chat_provider_items(output.to_event_data()), usage=self._usage(completed))

    def stream(self, request: LLMRequest) -> Iterable[ProviderEvent]:
        self._validate(request)
        done = False
        finish_reason: str | None = None
        usage: UsageInfo | None = None
        for event in self.transport.stream_json_lines(
            "POST",
            "/chat",
            json_body=self._chat_payload(request, stream=True),
        ):
            if error := event.get("error"):
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-004",
                        module="REMOTE",
                        message=str(error),
                        retryable=True,
                    )
                )
            message = event.get("message") or {}
            if message.get("thinking"):
                yield ProviderEvent(
                    kind="delta",
                    data={"reasoning": str(message["thinking"])},
                )
            if message.get("content"):
                yield ProviderEvent(
                    kind="delta",
                    data={"text": str(message["content"])},
                )
            if event.get("done") is True:
                done = True
                finish_reason = event.get("done_reason")
                usage = self._usage(event)
        if not done:
            raise self._bad_response("Ollama stream ended without a done event")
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
        if request.operation != Operation.CHAT:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="Ollama adapter supports chat only",
                )
            )
        if request.stream and request.tools:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="Ollama streaming tool calls are not implemented",
                )
            )

    def _chat_payload(self, request: LLMRequest, *, stream: bool) -> dict[str, Any]:
        model = self._model(request)
        defaults = dict(chat_model_defaults(model.default_parameters))
        options = dict(defaults.pop("options", {}))
        provider_options = dict(request.parameters.provider_options)
        options.update(provider_options.pop("options", {}))
        if request.parameters.temperature is not None:
            options["temperature"] = request.parameters.temperature
        if request.parameters.top_p is not None:
            options["top_p"] = request.parameters.top_p
        if request.parameters.max_tokens is not None:
            options["num_predict"] = request.parameters.max_tokens
        if request.parameters.stop is not None:
            options["stop"] = request.parameters.stop
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "messages": [
                self._chat_message(message)
                for message in request.input.messages or []
            ],
            "stream": stream,
            **defaults,
            **provider_options,
        }
        if options:
            payload["options"] = options
        if request.parameters.response_format:
            format_value = request.parameters.response_format
            if is_private_model_invocation():
                if isinstance(format_value, dict):
                    format_value = "json" if format_value["type"] == "json_object" else format_value["schema"]
                elif format_value == "json_object":
                    format_value = "json"
            payload["format"] = format_value
        if request.tools:
            payload["tools"] = [
                {
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    },
                }
                for tool in request.tools
            ]
        return payload

    def _chat_message(self, message: ChatMessage) -> dict[str, Any]:
        if message.role == "tool":
            return {"role": "tool", "content": tool_message_text(message)}
        text_parts: list[str] = []
        images: list[str] = []
        for part in message.content:
            if part.type == "text":
                text_parts.append(part.text or "")
                continue
            if part.type != "image" or part.media is None:
                raise self._unsupported_input(part.type)
            images.append(self._image_data(part))
        result: dict[str, Any] = {
            "role": message.role,
            "content": "".join(text_parts),
        }
        if images:
            result["images"] = images
        if message.tool_calls:
            result["tool_calls"] = [
                {
                    "type": "function",
                    "function": {
                        "name": call.name,
                        "arguments": call.arguments,
                    },
                }
                for call in message.tool_calls
            ]
        return result

    def _chat_output(
        self,
        message: dict[str, Any],
        response: dict[str, Any],
    ) -> ChatOutput:
        items: list[ChatOutputItem] = []
        if message.get("thinking"):
            items.append(ReasoningOutputItem(text=str(message["thinking"])))
        if message.get("content"):
            items.append(TextOutputItem(text=str(message["content"])))
        for index, value in enumerate(message.get("tool_calls") or []):
            function = value.get("function") or {}
            name = function.get("name")
            if not name:
                raise self._bad_response("Ollama tool call is missing a function name")
            items.append(
                ToolCallOutputItem(
                    tool_call=ToolCall(
                        call_id=str(value.get("id") or f"ollama-call-{index + 1}"),
                        name=str(name),
                        arguments=parse_tool_arguments(
                            function.get("arguments", {}),
                            provider_id=self.provider_id,
                        ),
                    )
                )
            )
        if not items:
            raise self._bad_response("Ollama response has no output items")
        return ChatOutput(
            items=items,
            finish_reason=response.get("done_reason"),
            status="completed" if response.get("done") else None,
            provider_metadata={
                key: response[key]
                for key in ("model", "created_at", "load_duration")
                if key in response
            },
        )

    def _model(self, request: LLMRequest):
        return next(
            model
            for model in self.channel.models
            if model.model_id == request.route.model_id
        )

    def _image_data(self, part: ContentPart) -> str:
        assert part.media is not None
        source = self.artifacts.choose_source(
            part.media,
            {
                MediaSourceType.BASE64,
                MediaSourceType.LOCAL_PATH,
                MediaSourceType.URL,
            },
        )
        if source.kind == MediaSourceType.BASE64:
            return source.value
        if source.kind == MediaSourceType.LOCAL_PATH:
            return self.artifacts.to_data_uri(source).partition(",")[2]
        data, _, _ = self.artifacts.read_bytes(part.media)
        if len(data) > self.runtime.media.max_inline_bytes:
            raise self._unsupported_input("image larger than the inline media limit")
        return base64.b64encode(data).decode("ascii")

    @staticmethod
    def _unsupported_input(media_type: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(
                code="MSG-002",
                module="MSG",
                message=f"Ollama adapter does not support {media_type} input",
            )
        )

    @staticmethod
    def _usage(value: dict[str, Any]) -> UsageInfo | None:
        input_tokens = value.get("prompt_eval_count")
        output_tokens = value.get("eval_count")
        if input_tokens is None and output_tokens is None:
            return None
        return UsageInfo(
            input_tokens=input_tokens,
            output_tokens=output_tokens,
            total_tokens=(input_tokens or 0) + (output_tokens or 0),
            provider_usage={
                key: value[key]
                for key in (
                    "prompt_eval_count",
                    "eval_count",
                    "prompt_eval_duration",
                    "eval_duration",
                )
                if key in value
            },
        )

    @staticmethod
    def _bad_response(message: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(code="REMOTE-006", module="REMOTE", message=message)
        )
