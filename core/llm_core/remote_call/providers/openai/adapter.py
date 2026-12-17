from __future__ import annotations

import base64
import json
from collections.abc import Iterable
from typing import Any, Literal

from core.openai_wire import (
    RESPONSES_REPLAY_KEY,
    adapt_chat_parameters,
    is_official_openai_url,
    project_tool_schema,
    responses_items,
    responses_reasoning,
    responses_replay_items,
    responses_replay_metadata,
)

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
    ToolDefinition,
    UsageInfo,
    VOLCENGINE_CODING_OPENAI_BASE_URL,
)
from ...base import (
    ProviderAdapter,
    ProviderError,
    ProviderEvent,
    ProviderResult,
    chat_model_defaults,
    dynamic_http_timeout_seconds,
    is_private_model_invocation,
    parse_tool_arguments,
    tool_message_text,
    uses_assembled_chat_stream,
)
from ...http_transport import HttpTransport
from ...chat_events import assembled_events, chat_provider_items


class OpenAIAdapter(ProviderAdapter):
    provider_id = "openai"
    streams_tools = True
    operations = frozenset({Operation.CHAT, Operation.IMAGE_UNDERSTANDING, Operation.EMBEDDING,
                            Operation.IMAGE_GENERATION, Operation.SPEECH_TO_TEXT, Operation.TEXT_TO_SPEECH})

    def __init__(self, channel, runtime, artifacts) -> None:
        super().__init__(channel, runtime, artifacts)
        self.api_variant = str(
            channel.options.get("api_variant") or "openai_chat_completions"
        )
        self.transport = HttpTransport(
            base_url=channel.base_url,
            headers=dict(channel.headers),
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
        self._require_key()
        handlers = {
            Operation.CHAT: self._chat,
            Operation.IMAGE_UNDERSTANDING: self._chat,
            Operation.EMBEDDING: self._embedding,
            Operation.IMAGE_GENERATION: self._image,
            Operation.SPEECH_TO_TEXT: self._speech_to_text,
            Operation.TEXT_TO_SPEECH: self._text_to_speech,
        }
        handler = handlers.get(request.operation)
        if handler is None:
            raise ProviderError(
                ErrorInfo(
                    code="MSG-002",
                    module="MSG",
                    message=f"OpenAI operation is not implemented: {request.operation}",
                )
            )
        return handler(request)

    def stream(self, request: LLMRequest) -> Iterable[ProviderEvent]:
        self._require_key()
        if request.operation != Operation.CHAT:
            raise self._unsupported("OpenAI streaming is implemented for chat only")
        if uses_assembled_chat_stream():
            if self._uses_responses(request):
                payload = self._responses_payload(request)
                payload["stream"] = True
                yield from assembled_events(self, request, "/responses", payload,
                    lambda data: self._responses_result(data, request), responses=True,
                    observe_commentary=request.metadata.get("furnace_observe_commentary") is True)
            else:
                yield from assembled_events(self, request, "/chat/completions",
                    self._chat_completions_payload(request, stream=True),
                    lambda data: self._chat_completions_result(data, request),
                    owner_stream_idle=self._uses_coding_stream_budget(request))
            return
        if request.tools:
            raise self._unsupported("OpenAI streaming tool calls are not implemented")
        if self.api_variant == "openai_chat_completions":
            yield from self._stream_chat_completions(request)
            return
        payload = self._responses_payload(request)
        payload["stream"] = True
        completed_data: dict[str, Any] | None = None
        final_usage: UsageInfo | None = None
        for event in self.transport.stream_sse(
            "POST",
            "/responses",
            json_body=payload,
            timeout_seconds=dynamic_http_timeout_seconds(
                request,
                self.runtime.retry.timeout_seconds,
                hard_ceiling=self.runtime.retry.timeout_is_hard_ceiling,
                fixed_budget=self.runtime.retry.timeout_is_fixed_budget,
            ),
        ):
            event_type = event.get("type", "")
            if event_type in {"response.output_text.delta", "response.refusal.delta"}:
                yield ProviderEvent(kind="delta", data={"text": event.get("delta", "")})
            elif event_type in {
                "response.reasoning_text.delta",
                "response.reasoning_summary_text.delta",
            }:
                yield ProviderEvent(
                    kind="delta",
                    data={"reasoning": event.get("delta", "")},
                )
            elif event_type == "response.completed":
                response = event.get("response") or {}
                self._validate_responses_status(response)
                final_usage = self._responses_usage(response.get("usage"))
                completed_data = {
                    "provider_response_id": response.get("id"),
                    "status": response.get("status"),
                }
            elif event_type in {"response.failed", "response.incomplete", "error"}:
                if event_type != "error":
                    self._validate_responses_status(event.get("response") or {})
                error = event.get("error") or event.get("response", {}).get("error") or {}
                message = (
                    error.get("message")
                    if isinstance(error, dict)
                    else error
                )
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-004",
                        module="REMOTE",
                        message=str(message or "OpenAI streaming response failed"),
                        retryable=True,
                        details={"provider_error": error},
                    )
                )
        if completed_data is None:
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message="OpenAI stream ended without response.completed",
                    retryable=True,
                )
            )
        yield ProviderEvent(
            kind="completed",
            data=completed_data,
            usage=final_usage,
        )

    def reconnect(self) -> None:
        self.transport.reconnect()

    def close(self) -> None:
        self.transport.close()

    def _chat(self, request: LLMRequest) -> ProviderResult:
        if not self._uses_responses(request):
            return self._chat_completions(request)
        data = self.transport.request_json(
            "POST",
            "/responses",
            json_body=self._responses_payload(request),
            timeout_seconds=dynamic_http_timeout_seconds(
                request,
                self.runtime.retry.timeout_seconds,
                hard_ceiling=self.runtime.retry.timeout_is_hard_ceiling,
                fixed_budget=self.runtime.retry.timeout_is_fixed_budget,
            ),
        )
        return self._responses_result(data, request)

    def _uses_responses(self, request):
        if (is_private_model_invocation() and self.channel.provider_id == "volcengine"
                and "web_search_options" in request.parameters.provider_options):
            return True
        return self.api_variant != "openai_chat_completions"

    def _uses_coding_stream_budget(self, request: LLMRequest) -> bool:
        return (self.channel.adapter == self.channel.provider_id == "volcengine"
            and self.channel.channel_role == "chat"
            and self.channel.base_url.rstrip("/") == VOLCENGINE_CODING_OPENAI_BASE_URL
            and self._model(request).provider_model == "ark-code-latest")

    def _responses_result(self, data, request):
        if not isinstance(data, dict):
            raise self._bad_response("OpenAI returned a non-JSON response")
        self._validate_responses_status(data)
        output = self._chat_output(data, request)
        normalized = output.to_event_data()
        if is_private_model_invocation():
            normalized["provider_items"] = responses_items(data, mark_invalid_assistant=True)
            if self._stateless_responses():
                opaque = responses_reasoning(data)
                if opaque:
                    normalized["_furnace_continuation"] = {"responses_reasoning": opaque}
            if "web_search_options" in request.parameters.provider_options and any(
                isinstance(item, dict) and item.get("type") == "web_search_call"
                and item.get("status") in (None, "completed") for item in data.get("output", ())
            ):
                from ...native_search import search_receipt
                normalized["native_web_search"] = search_receipt(
                    "volcengine_responses" if self.channel.provider_id == "volcengine" else "openai_responses",
                    normalized["provider_metadata"].get("web_sources", []))
        return ProviderResult(
            data=normalized,
            usage=self._responses_usage(data.get("usage")),
        )

    def _chat_completions(self, request: LLMRequest) -> ProviderResult:
        data = self.transport.request_json(
            "POST",
            "/chat/completions",
            json_body=self._chat_completions_payload(request, stream=False),
            timeout_seconds=dynamic_http_timeout_seconds(
                request,
                self.runtime.retry.timeout_seconds,
                hard_ceiling=self.runtime.retry.timeout_is_hard_ceiling,
                fixed_budget=self.runtime.retry.timeout_is_fixed_budget,
            ),
        )
        return self._chat_completions_result(data, request)

    def _chat_completions_result(self, data, request):
        if not isinstance(data, dict):
            raise self._bad_response(
                "OpenAI-compatible provider returned a non-object JSON response",
                response_stage="chat_response_shape",
            )
        try:
            choice = data["choices"][0]
            message = choice["message"]
        except (KeyError, IndexError, TypeError) as error:
            raise self._bad_response(
                "OpenAI-compatible response has no message", response_stage="chat_response_shape"
            ) from error
        if not isinstance(message, dict):
            raise self._bad_response("OpenAI-compatible response has an invalid message",
                                     response_stage="chat_response_shape")
        finish = choice.get("finish_reason")
        try:
            items = self._chat_completions_output_items(message)
        except ProviderError as error:
            if (is_private_model_invocation() and finish == "length"
                    and error.error.details.get("diagnostic_response_stage") == "chat_tool_arguments"):
                diagnostic = {**error.error.details, "diagnostic_provider_finish_length": True}
                raise ProviderError(error.error.model_copy(update={"details": diagnostic})) from None
            raise
        output = ChatOutput(
            items=items,
            finish_reason=finish,
            provider_response_id=data.get("id"),
        )
        self._restore_tool_arguments(output, request, responses=False)
        normalized = output.to_event_data()
        return ProviderResult(
            data=chat_provider_items(normalized) if is_private_model_invocation() else normalized,
            usage=self._chat_completions_usage(data.get("usage")),
        )

    def _stream_chat_completions(
        self,
        request: LLMRequest,
    ) -> Iterable[ProviderEvent]:
        finish_reason: str | None = None
        usage: UsageInfo | None = None
        for event in self.transport.stream_sse(
            "POST",
            "/chat/completions",
            json_body=self._chat_completions_payload(request, stream=True),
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
                        message=str(
                            message
                            or "OpenAI-compatible streaming response failed"
                        ),
                        retryable=True,
                    )
                )
            if event.get("usage"):
                usage = self._chat_completions_usage(event["usage"])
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
                finish_reason = str(choice["finish_reason"])
        if finish_reason is None:
            raise self._bad_response(
                "OpenAI-compatible stream ended without a finish reason"
            )
        yield ProviderEvent(
            kind="completed",
            data={"finish_reason": finish_reason},
            usage=usage,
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
        data = self.transport.request_json("POST", "/embeddings", json_body=payload)
        if not isinstance(data, dict):
            raise self._bad_response("OpenAI returned a non-JSON embedding response")
        embeddings = [
            item["embedding"]
            for item in sorted(data.get("data", []), key=lambda item: item.get("index", 0))
        ]
        return ProviderResult(
            data={"embeddings": embeddings, "provider_model": data.get("model")},
            usage=self._embedding_usage(data.get("usage")),
        )

    def _image(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "prompt": request.input.prompt,
        }
        for key in ("size", "quality"):
            if value := getattr(request.parameters, key):
                payload[key] = value
        payload.update(request.parameters.provider_options)
        data = self.transport.request_json("POST", "/images/generations", json_body=payload)
        if not isinstance(data, dict):
            raise self._bad_response("OpenAI returned a non-JSON image response")
        artifacts = [
            self._media_from_generated(item, "image", "image/png")
            for item in data.get("data", [])
        ]
        return ProviderResult(
            data={"created": data.get("created")},
            artifacts=self._materialize(artifacts, request),
            usage=self._generic_usage(data.get("usage")),
        )

    def _speech_to_text(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        media = request.input.media
        assert media is not None
        content, mime_type, filename = self.artifacts.read_bytes(media)
        data_fields = {
            "model": model.provider_model,
            **{
                key: str(value)
                for key, value in request.parameters.provider_options.items()
            },
        }
        data = self.transport.request_json(
            "POST",
            "/audio/transcriptions",
            data=data_fields,
            files={"file": (filename, content, mime_type)},
        )
        if not isinstance(data, dict):
            raise self._bad_response("OpenAI returned a non-JSON transcription response")
        return ProviderResult(data={"text": data.get("text", ""), "provider": data})

    def _text_to_speech(self, request: LLMRequest) -> ProviderResult:
        model = self._model(request)
        defaults = model.default_parameters
        audio_format = request.parameters.audio_format or defaults.get("audio_format", "mp3")
        payload = {
            "model": model.provider_model,
            "input": request.input.text,
            "voice": request.parameters.voice or defaults.get("voice", "alloy"),
            "response_format": audio_format,
            **request.parameters.provider_options,
        }
        data = self.transport.request_json(
            "POST",
            "/audio/speech",
            json_body=payload,
            expected_binary=True,
        )
        if not isinstance(data, bytes):
            raise self._bad_response("OpenAI returned an invalid speech response")
        artifact = MediaAsset(
            media_type="audio",
            sources=[
                MediaSource(
                    kind=MediaSourceType.BASE64,
                    value=base64.b64encode(data).decode("ascii"),
                    mime_type="audio/mpeg" if audio_format == "mp3" else f"audio/{audio_format}",
                )
            ],
            filename=f"speech.{audio_format}",
        )
        return ProviderResult(artifacts=self._materialize([artifact], request))

    def _chat_completions_payload(
        self,
        request: LLMRequest,
        *,
        stream: bool,
    ) -> dict[str, Any]:
        model = self._model(request)
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "messages": [
                self._chat_completions_message(message)
                for message in request.input.messages or []
            ],
            "stream": stream,
            **chat_model_defaults(model.default_parameters),
        }
        if request.parameters.max_tokens is not None:
            payload["max_tokens"] = request.parameters.max_tokens
        if request.parameters.temperature is not None:
            payload["temperature"] = request.parameters.temperature
        if request.parameters.top_p is not None:
            payload["top_p"] = request.parameters.top_p
        if request.parameters.stop is not None:
            payload["stop"] = request.parameters.stop
        if request.parameters.response_format is not None:
            payload["response_format"] = self._chat_completions_response_format(
                request.parameters.response_format
            )
        payload.update(request.parameters.provider_options)
        if request.tools:
            payload["tools"] = [
                {
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        **self._tool_schema(tool, request, responses=False),
                    },
                }
                for tool in request.tools
            ]
            payload["tool_choice"] = self._chat_completions_tool_choice(request)
        if stream:
            payload.setdefault("stream_options", {"include_usage": True})
        return self._adapt_chat_parameters(payload, request, responses=False)

    def _chat_completions_message(
        self,
        message: ChatMessage,
    ) -> dict[str, Any]:
        if message.role == "tool":
            return {
                "role": "tool",
                "tool_call_id": message.tool_call_id,
                "content": tool_message_text(message),
            }
        result: dict[str, Any] = {
            "role": message.role,
            "content": self._chat_completions_content(message.content),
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

    def _chat_completions_content(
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
                raise self._unsupported(
                    f"OpenAI-compatible Chat Completions does not support "
                    f"{part.type} input"
                )
            source = self.artifacts.choose_source(part.media)
            if source.kind == MediaSourceType.PROVIDER_FILE:
                raise self._unsupported(
                    "OpenAI-compatible Chat Completions does not accept "
                    "provider file image input"
                )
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
    def _chat_completions_response_format(
        value: str | dict[str, Any],
    ) -> dict[str, Any]:
        if isinstance(value, str):
            format_type = (
                "json_object" if value in {"json", "json_object"} else value
            )
            return {"type": format_type}
        if value.get("type") == "json_schema":
            return {
                "type": "json_schema",
                "json_schema": {
                    key: value[key]
                    for key in ("name", "strict", "schema")
                },
            }
        return value

    @staticmethod
    def _chat_completions_tool_choice(request: LLMRequest) -> Any:
        if request.tool_choice.mode == ToolChoiceMode.NAMED:
            return {
                "type": "function",
                "function": {"name": request.tool_choice.name},
            }
        return request.tool_choice.mode.value

    def _chat_completions_output_items(
        self,
        message: dict[str, Any],
    ) -> list[ChatOutputItem]:
        items: list[ChatOutputItem] = []
        reasoning = message.get("reasoning_content")
        if reasoning:
            items.append(ReasoningOutputItem(text=str(reasoning)))
        content = self._chat_completions_content_text(message.get("content"))
        if content:
            items.append(TextOutputItem(text=content))
        for value in message.get("tool_calls") or []:
            function = value.get("function") or {}
            call_id = value.get("id")
            name = function.get("name")
            if not call_id or not name:
                raise self._bad_response(
                    "OpenAI-compatible tool call is missing ID or function name", response_stage="chat_tool_shape"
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
                        metadata={
                            key: item
                            for key, item in value.items()
                            if key not in {"id", "function"}
                        },
                    )
                )
            )
        if not items:
            raise self._bad_response(
                "OpenAI-compatible response has no output items", response_stage="chat_response_shape"
            )
        return items

    @staticmethod
    def _chat_completions_content_text(value: Any) -> str:
        if isinstance(value, str):
            return value
        if isinstance(value, list):
            return "".join(
                str(item.get("text") or "")
                for item in value
                if isinstance(item, dict)
            )
        return ""

    def _responses_payload(self, request: LLMRequest) -> dict[str, Any]:
        model = self._model(request)
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "input": self._response_input(request.input.messages or [], request=request),
            **chat_model_defaults(model.default_parameters),
        }
        if request.parameters.max_tokens:
            payload["max_output_tokens"] = request.parameters.max_tokens
        if request.parameters.temperature is not None:
            payload["temperature"] = request.parameters.temperature
        if request.parameters.top_p is not None:
            payload["top_p"] = request.parameters.top_p
        if request.parameters.response_format is not None:
            payload["text"] = {
                "format": self._responses_text_format(
                    request.parameters.response_format
                )
            }
        provider_options = dict(request.parameters.provider_options)
        web_search_options = provider_options.pop("web_search_options", None)
        payload.update(provider_options)
        if web_search_options is not None:
            if not isinstance(web_search_options, dict):
                raise self._unsupported("OpenAI web search options must be an object")
            payload["tools"] = [
                {"type": "web_search" if is_private_model_invocation() else "web_search_preview", **web_search_options}
            ]
        if request.tools:
            payload.setdefault("tools", []).extend(
                [
                    {
                        "type": "function",
                        "name": tool.name,
                        "description": tool.description,
                        **self._tool_schema(tool, request, responses=True),
                    }
                    for tool in request.tools
                ]
            )
            payload["tool_choice"] = self._tool_choice(request)
        if is_private_model_invocation():
            payload.pop("previous_response_id", None)
            payload.pop("conversation", None)
            payload.pop("background", None)
            if self._stateless_responses():
                payload["store"] = False
                include = payload.get("include", [])
                if not isinstance(include, list) or not all(isinstance(item, str) for item in include):
                    raise self._unsupported("Invalid Responses include options")
                payload["include"] = list(dict.fromkeys([*include, "reasoning.encrypted_content"]))
        return self._adapt_chat_parameters(payload, request, responses=True)

    def _stateless_responses(self):
        return (self.channel.provider_id == self.channel.adapter == "openai"
                and self.api_variant == "responses" and is_official_openai_url(self.channel.base_url))

    @staticmethod
    def _responses_text_format(value: str | dict[str, Any]) -> dict[str, Any]:
        if isinstance(value, dict):
            return value
        format_type = "json_object" if value in {"json", "json_object"} else value
        return {"type": format_type}

    def _response_input(
        self, messages: list[ChatMessage], *, request: LLMRequest | None = None,
    ) -> list[dict[str, Any]]:
        result: list[dict[str, Any]] = []
        private_metadata = request.metadata if request is not None and is_private_model_invocation() else {}
        owner_replay = private_metadata.get("furnace_continuations", {}) if private_metadata and self._stateless_responses() else {}
        owner_phases = private_metadata.get("furnace_interactive_phases", {})
        reasoning_ids = set()
        for message in messages:
            if message.role == "tool":
                result.append(
                    {
                        "type": "function_call_output",
                        "call_id": message.tool_call_id,
                        "output": tool_message_text(message),
                    }
                )
                continue
            replay: list[dict[str, Any]] = []
            source = message.context_source_information_id
            phase = owner_phases.get(source) if message.role == "assistant" else None
            record = owner_replay.get(source, {})
            if message.role == "assistant":
                for item in record.get("responses_reasoning", ()):
                    if item["id"] not in reasoning_ids:
                        reasoning_ids.add(item["id"])
                        result.append(item)
            if request is not None and self._uses_openai_tool_wire():
                calls = {(call.call_id, call.name) for call in message.tool_calls}
                seen: set[str] = set()
                for call in message.tool_calls:
                    for item in responses_replay_items(
                        call.metadata.get(RESPONSES_REPLAY_KEY),
                        base_url=self.channel.base_url,
                        model=self._model(request).provider_model,
                        call_id=call.call_id,
                        name=call.name,
                    ):
                        if item.get("type") == "function_call" and (item.get("call_id"), item.get("name")) not in calls:
                            continue
                        identity = json.dumps(item, sort_keys=True, ensure_ascii=False)
                        if identity not in seen:
                            seen.add(identity)
                            replay.append(item)
            if replay:
                result.extend(replay)
            elif message.content:
                result.append(
                    {
                        "role": message.role,
                        "content": [
                            self._response_part(part)
                            for part in message.content
                        ],
                        **({"phase": phase} if phase is not None else {}),
                    }
                )
            for call in message.tool_calls:
                if any(item.get("type") == "function_call" and item.get("call_id") == call.call_id for item in replay):
                    continue
                item: dict[str, Any] = {
                    "type": "function_call",
                    "call_id": call.call_id,
                    "name": call.name,
                    "arguments": json.dumps(
                        call.arguments,
                        ensure_ascii=False,
                        separators=(",", ":"),
                    ),
                }
                if call.provider_item_id and RESPONSES_REPLAY_KEY not in call.metadata:
                    item["id"] = call.provider_item_id
                if status := call.metadata.get("status"):
                    item["status"] = status
                result.append(item)
        return result

    def _uses_openai_tool_wire(self) -> bool:
        return self.provider_id == "openai" and self.channel.adapter == "openai"

    def _tool_schema(
        self, tool: ToolDefinition, request: LLMRequest, *, responses: bool,
    ) -> dict[str, Any]:
        if self._uses_openai_tool_wire() and (responses or tool.strict is True):
            projected = self._tool_projection(tool, request)
            return {"parameters": projected.parameters, "strict": projected.strict}
        return {
            "parameters": tool.parameters,
            **({"strict": tool.strict} if tool.strict is not None else {}),
        }

    def _tool_projection(self, tool: ToolDefinition, request: LLMRequest):
        return project_tool_schema(tool.parameters, tool.strict, fine_tuned=(
            is_official_openai_url(self.channel.base_url)
            and self._model(request).provider_model.startswith("ft:")
        ))

    def _adapt_chat_parameters(
        self, payload: dict[str, Any], request: LLMRequest, *, responses: bool,
    ) -> dict[str, Any]:
        if not self._uses_openai_tool_wire():
            return payload
        try:
            return adapt_chat_parameters(
                payload, model=self._model(request).provider_model,
                responses=responses, has_tools=bool(request.tools),
                official_model_rules=is_official_openai_url(self.channel.base_url),
            )
        except ValueError as error:
            raise self._unsupported(str(error)) from error

    def _restore_tool_arguments(
        self, output: ChatOutput, request: LLMRequest, *, responses: bool,
    ) -> None:
        if not self._uses_openai_tool_wire():
            return
        tools = {tool.name: tool for tool in request.tools}
        for item in output.items:
            if not isinstance(item, ToolCallOutputItem):
                continue
            tool = tools.get(item.tool_call.name)
            if tool is not None and (responses or tool.strict is True):
                projection = self._tool_projection(tool, request)
                item.tool_call.arguments = projection.restore_arguments(item.tool_call.arguments)

    def _validate_responses_status(self, data: dict[str, Any]) -> None:
        if not self._uses_openai_tool_wire():
            return
        status = data.get("status")
        if status == "completed":
            return
        if status is None and not is_official_openai_url(self.channel.base_url):
            return
        raise ProviderError(ErrorInfo(
            code="REMOTE-006", module="REMOTE",
            message=f"OpenAI Responses did not complete successfully: {status or 'missing status'}",
            details={"status": status, "error": data.get("error"), "incomplete_details": data.get("incomplete_details")},
        ))

    @staticmethod
    def _tool_choice(request: LLMRequest) -> Any:
        if request.tool_choice.mode == ToolChoiceMode.NAMED:
            return {
                "type": "function",
                "name": request.tool_choice.name,
            }
        return request.tool_choice.mode.value

    def _response_part(self, part: ContentPart) -> dict[str, Any]:
        if part.type == "text":
            return {"type": "input_text", "text": part.text}
        assert part.media is not None
        source = self.artifacts.choose_source(part.media)
        if part.type == "image":
            if source.kind == MediaSourceType.PROVIDER_FILE:
                return {"type": "input_image", "file_id": source.value}
            if source.kind == MediaSourceType.URL:
                return {"type": "input_image", "image_url": source.value}
            return {
                "type": "input_image",
                "image_url": self.artifacts.to_data_uri(source),
            }
        if part.type == "file":
            if source.kind == MediaSourceType.PROVIDER_FILE:
                return {"type": "input_file", "file_id": source.value}
            if source.kind == MediaSourceType.URL:
                return {"type": "input_file", "file_url": source.value}
            return {
                "type": "input_file",
                "filename": part.media.filename or f"{part.media.asset_id}.bin",
                "file_data": self.artifacts.to_data_uri(source),
            }
        raise self._unsupported(f"OpenAI Responses does not accept {part.type} input here")

    def _model(self, request: LLMRequest):
        return next(
            model
            for model in self.channel.models
            if model.model_id == request.route.model_id
        )

    def _require_key(self) -> None:
        self._require_api_key(repeated_prefixes=("sk-",))

    def _materialize(
        self,
        artifacts: list[MediaAsset],
        request: LLMRequest,
    ) -> list[MediaAsset]:
        return [
            self.artifacts.materialize(item, request.parameters.artifact_policy)
            for item in artifacts
        ]

    def _chat_output(self, data: dict[str, Any], request: LLMRequest | None = None) -> ChatOutput:
        items: list[ChatOutputItem] = []
        for value in data.get("output", []):
            item_type = value.get("type")
            if item_type == "reasoning":
                for part in value.get("summary", []):
                    if text := part.get("text"):
                        items.append(ReasoningOutputItem(text=text))
            elif item_type == "message":
                for part in value.get("content", []):
                    if part.get("type") in {
                        "output_text",
                        "text",
                        "refusal",
                    } and (text := part.get("text") or part.get("refusal")):
                        items.append(TextOutputItem(text=text))
            elif item_type == "function_call":
                call_id = value.get("call_id")
                name = value.get("name")
                if not call_id or not name:
                    raise self._bad_response(
                        "OpenAI function call is missing call_id or name"
                    )
                metadata = {
                    key: item for key, item in value.items()
                    if key not in {"id", "type", "call_id", "name", "arguments"}
                }
                if request is not None and self._uses_openai_tool_wire():
                    metadata[RESPONSES_REPLAY_KEY] = responses_replay_metadata(
                        data.get("output", []), base_url=self.channel.base_url,
                        model=self._model(request).provider_model,
                    )
                items.append(
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id=str(call_id),
                            name=str(name),
                            arguments=parse_tool_arguments(
                                value.get("arguments"),
                                provider_id=self.provider_id,
                            ),
                            provider_item_id=value.get("id"),
                            metadata=metadata,
                        )
                    )
                )
        if not items and data.get("output_text"):
            items.append(TextOutputItem(text=data["output_text"]))
        if not items:
            raise self._bad_response("OpenAI response has no output items")
        web_sources = self._web_sources(data)
        output = ChatOutput(
            items=items,
            provider_response_id=data.get("id"),
            status=data.get("status"),
            provider_metadata=(
                {"web_sources": web_sources} if web_sources else {}
            ),
        )
        if request is not None:
            self._restore_tool_arguments(output, request, responses=True)
        return output

    @staticmethod
    def _web_sources(data: dict[str, Any]) -> list[dict[str, str]]:
        sources: list[dict[str, str]] = []
        seen: set[str] = set()

        def append_source(value: Any) -> None:
            if not isinstance(value, dict):
                return
            url = value.get("url")
            if not isinstance(url, str) or not url or url in seen:
                return
            title = value.get("title")
            sources.append(
                {"url": url, "title": title if isinstance(title, str) else ""}
            )
            seen.add(url)

        for output in data.get("output", []):
            if not isinstance(output, dict):
                continue
            action = output.get("action")
            if isinstance(action, dict):
                for source in action.get("sources", []):
                    append_source(source)
            for content in output.get("content", []):
                if not isinstance(content, dict):
                    continue
                for annotation in content.get("annotations", []):
                    append_source(annotation)
        return sources

    @staticmethod
    def _media_from_generated(
        item: dict[str, Any],
        media_type: Literal["image", "audio", "video", "file"],
        mime_type: str,
    ) -> MediaAsset:
        if item.get("url"):
            source = MediaSource(
                kind=MediaSourceType.URL,
                value=item["url"],
                mime_type=mime_type,
                temporary=True,
            )
        elif item.get("b64_json"):
            source = MediaSource(
                kind=MediaSourceType.BASE64,
                value=item["b64_json"],
                mime_type=mime_type,
            )
        else:
            raise OpenAIAdapter._bad_response("generated media has no URL or base64 data")
        return MediaAsset(media_type=media_type, sources=[source])

    @staticmethod
    def _extract_output_text(data: dict[str, Any]) -> str:
        if data.get("output_text"):
            return data["output_text"]
        chunks: list[str] = []
        for item in data.get("output", []):
            if item.get("type") != "message":
                continue
            for part in item.get("content", []):
                if part.get("type") in {"output_text", "text"}:
                    chunks.append(part.get("text", ""))
        return "".join(chunks)

    @staticmethod
    def _extract_reasoning(data: dict[str, Any]) -> str:
        chunks: list[str] = []
        for item in data.get("output", []):
            if item.get("type") != "reasoning":
                continue
            for part in item.get("summary", []):
                chunks.append(part.get("text", ""))
        return "".join(chunks)

    @staticmethod
    def _responses_usage(value: dict[str, Any] | None) -> UsageInfo | None:
        if not value:
            return None
        return UsageInfo(
            input_tokens=value.get("input_tokens"),
            output_tokens=value.get("output_tokens"),
            total_tokens=value.get("total_tokens"),
            provider_usage=value,
        )

    @staticmethod
    def _chat_completions_usage(
        value: dict[str, Any] | None,
    ) -> UsageInfo | None:
        if not value:
            return None
        return UsageInfo(
            input_tokens=value.get("prompt_tokens"),
            output_tokens=value.get("completion_tokens"),
            total_tokens=value.get("total_tokens"),
            provider_usage=value,
        )

    @staticmethod
    def _embedding_usage(value: dict[str, Any] | None) -> UsageInfo | None:
        if not value:
            return None
        return UsageInfo(
            input_tokens=value.get("prompt_tokens"),
            total_tokens=value.get("total_tokens"),
            provider_usage=value,
        )

    @staticmethod
    def _generic_usage(value: dict[str, Any] | None) -> UsageInfo | None:
        return UsageInfo(provider_usage=value) if value else None

    @staticmethod
    def _unsupported(message: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(code="MSG-002", module="MSG", message=message)
        )

    @staticmethod
    def _bad_response(message: str, *, response_stage: str | None = None) -> ProviderError:
        details = ({"diagnostic_response_stage": response_stage}
                   if response_stage is not None and is_private_model_invocation() else {})
        return ProviderError(
            ErrorInfo(code="REMOTE-006", module="REMOTE", message=message, details=details)
        )
