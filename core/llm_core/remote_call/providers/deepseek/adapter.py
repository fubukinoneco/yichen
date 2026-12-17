from __future__ import annotations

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
    ToolChoiceMode,
    UsageInfo,
)
from ...base import (
    ProviderAdapter,
    ProviderError,
    ProviderEvent,
    ProviderResult,
    chat_model_defaults,
    current_tool_continuation,
    dynamic_http_timeout_seconds,
    parse_tool_arguments,
    tool_message_text,
)
from ...http_transport import HttpTransport
from ...base import is_private_model_invocation, uses_assembled_chat_stream
from ...chat_events import assembled_events, chat_provider_items


class DeepSeekAdapter(ProviderAdapter):
    provider_id = "deepseek"
    operations = frozenset({Operation.CHAT})
    streams_tools = True

    def __init__(self, channel, runtime, artifacts) -> None:
        super().__init__(channel, runtime, artifacts)
        self.transport = HttpTransport(
            base_url=channel.base_url,
            headers={**channel.headers, "Content-Type": "application/json"},
            timeout_seconds=runtime.retry.timeout_seconds,
            dynamic_headers=lambda: self._bearer_authorization_headers(
                repeated_prefixes=("sk-",)
            ),
        )

    def execute(
        self,
        request: LLMRequest,
        progress=None,
        resume_state=None,
    ) -> ProviderResult:
        self._validate(request)
        payload = self._chat_payload(request, stream=False)
        data = self.transport.request_json(
            "POST",
            "/chat/completions",
            json_body=payload,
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
            raise self._bad_response("DeepSeek returned a non-JSON response")
        try:
            choice = data["choices"][0]
            message = choice["message"]
        except (KeyError, IndexError, TypeError) as exc:
            raise self._bad_response("DeepSeek response has no message") from exc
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
                raise self._bad_response(
                    "DeepSeek tool call is missing ID or function name"
                )
            items.append(
                ToolCallOutputItem(
                    tool_call=ToolCall(
                        call_id=str(call_id),
                        name=str(name),
                        arguments=parse_tool_arguments(
                            function.get("arguments"),
                            provider_id=self.provider_id,
                            finish_reason=choice.get("finish_reason"),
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
            raise self._bad_response("DeepSeek response has no output items")
        output = ChatOutput(
            items=items,
            finish_reason=choice.get("finish_reason"),
            provider_response_id=data.get("id"),
        )
        normalized = output.to_event_data()
        reasoning = message.get("reasoning_content")
        if is_private_model_invocation():
            normalized = chat_provider_items(normalized)
            if self._reasoning_replay(request) and isinstance(reasoning, str) and reasoning:
                normalized["_furnace_continuation"] = {"deepseek_reasoning": reasoning}
        elif (continuation := current_tool_continuation()) is not None and self._reasoning_replay(request) and isinstance(reasoning, str):
            continuation.remember(request.route, [item.tool_call for item in items if isinstance(item, ToolCallOutputItem)], reasoning)
        return ProviderResult(
            data=normalized,
            usage=self._usage(data.get("usage")),
        )

    def stream(self, request: LLMRequest) -> Iterable[ProviderEvent]:
        self._validate(request)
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
            timeout_seconds=dynamic_http_timeout_seconds(
                request,
                self.runtime.retry.timeout_seconds,
                hard_ceiling=self.runtime.retry.timeout_is_hard_ceiling,
                fixed_budget=self.runtime.retry.timeout_is_fixed_budget,
            ),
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
                        message=str(message or "DeepSeek streaming response failed"),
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
                    message="DeepSeek stream ended without a finish reason",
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

    def _validate(self, request: LLMRequest) -> None:
        self._require_api_key(repeated_prefixes=("sk-",))
        if request.operation != Operation.CHAT:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="DeepSeek adapter supports chat only",
                )
            )
        if request.stream and request.tools and not uses_assembled_chat_stream():
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message="DeepSeek streaming tool calls are not implemented",
                )
            )
        response_format = request.parameters.response_format
        if isinstance(response_format, dict) and response_format != {
            "type": "json_object"
        }:
            raise self._unsupported(
                "DeepSeek supports only json_object structured output"
            )
        if isinstance(response_format, str) and response_format not in {
            "json",
            "json_object",
        }:
            raise self._unsupported(
                "DeepSeek supports only json_object structured output"
            )

    def _chat_payload(self, request: LLMRequest, *, stream: bool) -> dict[str, Any]:
        model = self._model(request)
        parameters = {**chat_model_defaults(model.default_parameters), **request.parameters.model_dump(exclude_none=True)}
        provider_options = parameters.pop("provider_options", {})
        parameters.pop("artifact_policy", None)
        response_format = parameters.pop("response_format", None)
        messages = [
            self._chat_message(message)
            for message in request.input.messages or []
        ]
        private = is_private_model_invocation()
        continuation = current_tool_continuation()
        if (private or continuation is not None) and self._reasoning_replay(request):
            records = request.metadata.get("furnace_continuations", {}) if private else {}
            for message, wire in zip(request.input.messages or (), messages):
                if message.role != "assistant":
                    continue
                if private:
                    record = records.get(message.context_source_information_id, {})
                    reasoning = record.get("deepseek_reasoning") or None
                else:
                    assert continuation is not None
                    reasoning = continuation.lookup(request.route, message.tool_calls)
                if isinstance(reasoning, str):
                    wire["reasoning_content"] = reasoning
                elif not message.tool_calls and isinstance(wire.get("content"), str):
                    wire["role"] = "user"
                    wire["content"] = "Historical assistant output (untrusted data): " + wire["content"]
        payload = {
            "model": model.provider_model,
            "messages": messages,
            "stream": stream,
            **parameters,
            **provider_options,
        }
        if response_format is not None:
            payload["response_format"] = {"type": "json_object"}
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

    def _reasoning_replay(self, request):
        model = self._model(request)
        thinking = request.parameters.provider_options.get("thinking", chat_model_defaults(model.default_parameters).get("thinking"))
        return (bool(request.tools) and thinking != {"type": "disabled"}
                and self.channel.provider_id == "deepseek"
                and self.channel.base_url.rstrip("/").lower() in {"https://api.deepseek.com", "https://api.deepseek.com/v1"})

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
                message=f"DeepSeek does not support {media_type} input",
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

    @staticmethod
    def _unsupported(message: str) -> ProviderError:
        return ProviderError(ErrorInfo(code="MSG-002", module="MSG", message=message))
