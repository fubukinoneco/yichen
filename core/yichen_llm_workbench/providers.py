from __future__ import annotations

import base64
import ipaddress
import json
import math
import os
import re
import sys
import threading
import time
from collections.abc import Iterator
from dataclasses import dataclass
from typing import Any, Callable
from urllib.parse import urlsplit
from uuid import uuid4

import httpx

from core.openai_wire import (
    ToolSchemaProjection,
    adapt_chat_parameters,
    is_official_openai_url,
    project_tool_schema,
)
from core.shared.provider_observation import ModelHttpExchange, ProviderWireObservation


from .assets import AssetResolutionError, ResolvedAsset, WorkbenchAssetManager
from .capability_truth import adapter_supported_operations
from .contracts import (
    INTERNAL_NATIVE_WEB_SEARCH_KEY,
    INTERNAL_NATIVE_TOOL_STATE_KEY,
    INTERNAL_AGENT_DEADLINE_KEY,
    INTERNAL_RUN_STAGE_KEY,
    LOCAL_LLAMA_ADAPTER,
    MAX_AGENT_SESSION_TIMEOUT_SECONDS,
    MAX_OUTPUT_ARTIFACTS,
    MAX_TOTAL_OUTPUT_ARTIFACT_BYTES,
    AssetKind,
    ChannelConfig,
    JobRequest,
    ModelSpec,
    OPENAI_BASE_URL,
    Operation,
    RuntimeConfig,
    native_web_search_kind,
)


_OUTPUT_TOKEN_PARAMETER_KEYS = (
    "max_tokens",
    "max_completion_tokens",
    "max_output_tokens",
    "num_predict",
)
_PROVIDER_USAGE_PARAMETER_KEYS = (
    "usage",
    "include_usage",
    "return_usage",
    "stream_options",
)
_MISSING = object()
_GENERATION_TIMEOUT_CODE = "llm.provider_generation_timeout"
_GENERATION_TIMEOUT_MESSAGE = (
    "provider generation exceeded the configured total timeout"
)
_CONTEXT_LENGTH_UNSUPPORTED_CODE = "llm.provider_context_length_unsupported"
_CONTEXT_LENGTH_UNSUPPORTED_MESSAGE = (
    "The selected model or provider rejected the current input length. "
    "Lower the Workbench context width or choose a model that supports it."
)
_MEDIA_JSON_RESPONSE_LIMIT_BYTES = 256 * 1_048_576
_CHAT_JSON_RESPONSE_LIMIT_BYTES = 32 * 1_048_576
_VECTOR_JSON_RESPONSE_LIMIT_BYTES = 128 * 1_048_576
_RERANK_JSON_RESPONSE_LIMIT_BYTES = 32 * 1_048_576
_PROVIDER_ERROR_RESPONSE_LIMIT_BYTES = 1_048_576
_RESPONSES_STATUS_ERRORS = {
    "failed": (
        "llm.provider_response_failed",
        "OpenAI response reported a failed terminal status",
    ),
    "incomplete": (
        "llm.provider_response_incomplete",
        "OpenAI response reported an incomplete terminal status",
    ),
    "cancelled": (
        "llm.provider_response_cancelled",
        "OpenAI response reported a cancelled terminal status",
    ),
    "queued": (
        "llm.provider_response_nonterminal",
        "OpenAI response did not complete synchronously",
    ),
    "in_progress": (
        "llm.provider_response_nonterminal",
        "OpenAI response did not complete synchronously",
    ),
}


def _json_response_limit(path: str) -> int:
    normalized = urlsplit(path).path.rstrip("/").casefold()
    if normalized.endswith(("/embed", "/embeddings")):
        return _VECTOR_JSON_RESPONSE_LIMIT_BYTES
    if normalized.endswith("/rerank"):
        return _RERANK_JSON_RESPONSE_LIMIT_BYTES
    return _CHAT_JSON_RESPONSE_LIMIT_BYTES


def _require_json_content_type(response: httpx.Response) -> None:
    content_type = response.headers.get("content-type", "")
    media_type = content_type.split(";", 1)[0].strip().casefold()
    if media_type != "application/json" and not media_type.endswith("+json"):
        raise ProviderExecutionError(
            "llm.provider_response_invalid.content_type",
            "provider success response must use a JSON content type",
        )


def _decode_json_object(content: bytes) -> Any:
    try:
        text = content.decode("utf-8", errors="strict")
    except UnicodeDecodeError as error:
        raise ProviderExecutionError(
            "llm.provider_response_invalid.encoding",
            "provider JSON response must be valid UTF-8",
        ) from error

    def reject_nonfinite(value: str) -> Any:
        raise ValueError(f"non-finite JSON number: {value}")

    try:
        return json.loads(text, parse_constant=reject_nonfinite)
    except (json.JSONDecodeError, ValueError) as error:
        raise ProviderExecutionError(
            "llm.provider_response_invalid.json",
            "provider success response is not valid JSON",
        ) from error


@dataclass(slots=True)
class ProviderExecutionError(RuntimeError):
    code: str
    message: str
    retryable: bool = False
    status_code: int | None = None
    detail: str | None = None
    protocol_correction_kinds: tuple[str, ...] = ()
    protocol_correction_details: tuple[dict[str, Any], ...] = ()
    protocol_corrections: int | None = None
    execution_transcript: tuple[dict[str, Any], ...] = ()
    usage: dict[str, Any] | None = None
    session_checkpoint_available: bool = False
    tool_calls: int | None = None
    tool_requests_current_step: int | None = None

    def __str__(self) -> str:
        return self.message


@dataclass(frozen=True, slots=True)
class ProviderAbortResult:
    provider_interrupted: bool
    resources_released: bool
    diagnostic: str | None = None


@dataclass(slots=True)
class _OllamaLeaseState:
    active_count: int = 0
    unload_requested: bool = False
    unload_in_progress: bool = False
    unload_succeeded: bool | None = None
    unload_diagnostic: str | None = None


_OLLAMA_LEASE_CONDITION = threading.Condition()
_OLLAMA_LEASES: dict[tuple[str, str], _OllamaLeaseState] = {}


def _ollama_lease_key(base_url: str, model: str) -> tuple[str, str]:
    return (base_url.rstrip("/").casefold(), model)


def _acquire_ollama_lease(key: tuple[str, str]) -> _OllamaLeaseState:
    with _OLLAMA_LEASE_CONDITION:
        state = _OLLAMA_LEASES.setdefault(key, _OllamaLeaseState())
        while state.unload_in_progress:
            _OLLAMA_LEASE_CONDITION.wait(timeout=0.1)
            state = _OLLAMA_LEASES.setdefault(key, _OllamaLeaseState())
        state.active_count += 1
        return state


def _request_ollama_unload(
    key: tuple[str, str],
) -> tuple[_OllamaLeaseState, bool]:
    with _OLLAMA_LEASE_CONDITION:
        state = _OLLAMA_LEASES.setdefault(key, _OllamaLeaseState())
        state.unload_requested = True
        state.unload_succeeded = None
        state.unload_diagnostic = None
        should_unload = state.active_count == 0 and not state.unload_in_progress
        if should_unload:
            state.unload_in_progress = True
        _OLLAMA_LEASE_CONDITION.notify_all()
        return state, should_unload


def _release_ollama_lease(
    key: tuple[str, str],
) -> tuple[_OllamaLeaseState, bool]:
    with _OLLAMA_LEASE_CONDITION:
        state = _OLLAMA_LEASES.get(key)
        if state is None or state.active_count <= 0:
            raise RuntimeError("llm.ollama_lease_invalid")
        state.active_count -= 1
        should_unload = (
            state.active_count == 0
            and state.unload_requested
            and not state.unload_in_progress
        )
        if should_unload:
            state.unload_in_progress = True
        elif state.active_count == 0 and not state.unload_requested:
            _OLLAMA_LEASES.pop(key, None)
        _OLLAMA_LEASE_CONDITION.notify_all()
        return state, should_unload


def _complete_ollama_unload(
    key: tuple[str, str],
    state: _OllamaLeaseState,
    *,
    succeeded: bool,
    diagnostic: str | None,
) -> None:
    with _OLLAMA_LEASE_CONDITION:
        state.unload_in_progress = False
        state.unload_succeeded = succeeded
        state.unload_diagnostic = diagnostic
        if succeeded:
            state.unload_requested = False
            if state.active_count == 0 and _OLLAMA_LEASES.get(key) is state:
                _OLLAMA_LEASES.pop(key, None)
        _OLLAMA_LEASE_CONDITION.notify_all()


class ProviderClient:
    """Stateless remote/Ollama transport owned by the LLM workbench."""

    def __init__(
        self,
        channel: ChannelConfig,
        runtime: RuntimeConfig,
        *,
        transport: httpx.BaseTransport | None = None,
        asset_manager: WorkbenchAssetManager | None = None,
    ) -> None:
        self.channel = channel
        self.runtime = runtime
        self._cancellation = threading.Event()
        self._active_ollama_model: str | None = None
        self._active_ollama_key: tuple[str, str] | None = None
        self._idle_ollama_model: str | None = None
        self._idle_ollama_key: tuple[str, str] | None = None
        self._active_model_lock = threading.Lock()
        self._execution_lock = threading.Lock()
        self._execution_active = False
        self._execution_finished = threading.Event()
        self._execution_finished.set()
        self._abort_lock = threading.Lock()
        self._abort_result: ProviderAbortResult | None = None
        self._transport = transport
        self._asset_manager = asset_manager
        self._resolved_assets: dict[str, ResolvedAsset] = {}
        self._generation_timeout_seconds = runtime.generation_read_timeout_seconds
        headers = {
            "Accept": "application/json",
            "Accept-Encoding": "identity",
            **channel.headers,
        }
        if channel.auth_kind == "bearer":
            headers["Authorization"] = f"Bearer {channel.api_key}"
        self._headers = headers
        self._trust_env = not _is_loopback_url(channel.base_url)
        self._client = httpx.Client(
            headers=headers,
            timeout=runtime.request_timeout_seconds,
            transport=transport,
            trust_env=self._trust_env,
        )

    def close(self) -> None:
        self._client.close()

    def abort(self) -> ProviderAbortResult:
        """Interrupt one in-flight request and release owned provider resources."""

        with self._abort_lock:
            if self._abort_result is not None:
                return self._abort_result
            self._cancellation.set()
            with self._execution_lock:
                execution_active = self._execution_active
            with self._active_model_lock:
                ollama_model = self._active_ollama_model
                ollama_key = self._active_ollama_key
                if ollama_model is None or ollama_key is None:
                    ollama_model = self._idle_ollama_model
                    ollama_key = self._idle_ollama_key
                    self._idle_ollama_model = None
                    self._idle_ollama_key = None
            unload_state: _OllamaLeaseState | None = None
            should_unload = False
            if ollama_model is not None and ollama_key is not None:
                unload_state, should_unload = _request_ollama_unload(ollama_key)
            close_failed = False
            try:
                self._client.close()
            except (httpx.HTTPError, RuntimeError):
                close_failed = True
            if (
                should_unload
                and unload_state is not None
                and ollama_model is not None
                and ollama_key is not None
            ):
                succeeded, diagnostic = self._unload_ollama_model(ollama_model)
                _complete_ollama_unload(
                    ollama_key,
                    unload_state,
                    succeeded=succeeded,
                    diagnostic=diagnostic,
                )
            if execution_active and not self._execution_finished.wait(timeout=2.0):
                result = ProviderAbortResult(
                    provider_interrupted=False,
                    resources_released=False,
                    diagnostic=(
                        "llm.provider_abort_transport_close_failed"
                        if close_failed
                        else "llm.provider_abort_confirmation_timeout"
                    ),
                )
            elif unload_state is not None:
                result = self._ollama_abort_result(unload_state)
            elif not execution_active:
                result = ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=True,
                    diagnostic="llm.provider_abort_no_active_execution",
                )
            else:
                result = ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=True,
                    diagnostic="llm.provider_abort_completed",
                )
            self._abort_result = result
            return result

    def bind_execution_context(
        self,
        _invocation_id: str,
        cancellation: threading.Event,
    ) -> None:
        self._cancellation = cancellation

    def bind_wire_observer(self, observer: Callable[[str, dict[str, Any]], None]) -> None:
        if not callable(observer) or getattr(self, "_wire_observer", None) is not None:
            raise ValueError("provider wire observer must be bound once")
        self._wire_observer = observer

    def bind_asset_context(self, request: JobRequest) -> None:
        if self._asset_manager is None:
            if request.input.get("asset_bindings"):
                raise ProviderExecutionError(
                    "llm.asset_runtime_unavailable",
                    "provider asset runtime is unavailable",
                )
            return
        try:
            self._resolved_assets = self._asset_manager.resolve_request_assets(request)
        except AssetResolutionError as error:
            raise ProviderExecutionError(error.code, error.message) from error

    def execute(self, request: JobRequest, model: ModelSpec) -> dict[str, Any]:
        with self._execution_lock:
            if self._execution_active:
                raise ProviderExecutionError(
                    "llm.provider_execution_conflict",
                    "one provider client cannot execute concurrent requests",
                )
            self._execution_active = True
            self._execution_finished.clear()
        try:
            self._generation_timeout_seconds = _request_generation_timeout_seconds(
                request,
                self.runtime.generation_read_timeout_seconds,
            )
            if request.operation not in adapter_supported_operations(
                self.channel.adapter
            ):
                raise ProviderExecutionError(
                    "llm.operation_unsupported",
                    f"unsupported workbench operation: {request.operation.value}",
                )
            if request.operation == Operation.CHAT:
                return self._chat(request, model)
            if request.operation == Operation.EMBEDDING:
                return self._embedding(request, model)
            if request.operation == Operation.RERANK:
                return self._rerank(request, model)
            if request.operation == Operation.IMAGE_GENERATION:
                return self._media_generation(request, model, AssetKind.IMAGE)
            if request.operation == Operation.VIDEO_GENERATION:
                return self._media_generation(request, model, AssetKind.VIDEO)
            if request.operation in {Operation.SPEECH_TO_TEXT, Operation.TEXT_TO_SPEECH}:
                from .voice_provider import execute_voice_provider
                return execute_voice_provider(self, request, model)
            raise ProviderExecutionError(
                "llm.operation_unsupported",
                f"unsupported workbench operation: {request.operation.value}",
            )
        finally:
            self._generation_timeout_seconds = (
                self.runtime.generation_read_timeout_seconds
            )
            with self._execution_lock:
                self._execution_active = False
            self._execution_finished.set()

    def health(self) -> dict[str, str]:
        if not self.channel.enabled:
            return {"status": "disabled"}
        if not self.channel.credential_ready:
            return {"status": "unconfigured"}
        return {"status": "ready"}

    def _chat(self, request: JobRequest, model: ModelSpec) -> dict[str, Any]:
        native_search = self._requested_native_web_search(request)
        if (
            self.channel.adapter == "ollama"
            and self.channel.options.get("api_variant", "native") == "native"
        ):
            return self._ollama_chat(request, model)
        if native_search in {"openai_responses", "volcengine_responses"} or (
            self.channel.adapter == "openai"
            and self.channel.options.get("api_variant") == "responses"
        ):
            return self._openai_responses(
                request,
                model,
                native_search_kind=native_search,
            )
        return self._chat_completions(
            request,
            model,
            native_search_kind=native_search,
        )

    def _chat_completions(
        self,
        request: JobRequest,
        model: ModelSpec,
        *,
        native_search_kind: str | None = None,
    ) -> dict[str, Any]:
        parameters = self._parameters(model, request)
        if native_search_kind == "qwen_chat":
            parameters["enable_search"] = True
            parameters["search_options"] = {"forced_search": True}
        elif native_search_kind == "glm_chat":
            tools = parameters.get("tools")
            if tools is None:
                tools = []
            if not isinstance(tools, list):
                raise ProviderExecutionError(
                    "llm.request_invalid",
                    "internal native tools are invalid",
                )
            parameters["tools"] = [
                *tools,
                {
                    "type": "web_search",
                    "web_search": {
                        "enable": True,
                        "search_engine": "search_pro",
                        "search_result": True,
                    },
                },
            ]
            parameters["tool_choice"] = "auto"
        if parameters.get("response_format") == "json_object":
            parameters["response_format"] = {"type": "json_object"}
        interactive = self._interactive_wire()
        if interactive is not None and interactive.output_limit is not None:
            cap = interactive.output_limit
            if self.channel.adapter in {"openai", "volcengine"} and "max_completion_tokens" in parameters:
                value = parameters["max_completion_tokens"]
                parameters.pop("max_tokens", None)
                parameters["max_completion_tokens"] = min(cap, value) if type(value) is int and value > 0 else cap
            else:
                parameters["max_tokens"] = cap
        endpoint = self.channel.base_url.rstrip("/").lower()
        official_openai = self.channel.adapter == "openai" and endpoint == OPENAI_BASE_URL
        official_deepseek = self.channel.adapter == "deepseek" and endpoint in {
            "https://api.deepseek.com", "https://api.deepseek.com/v1",
        }
        live = interactive is not None and not interactive.compact and (
            official_openai or official_deepseek or self.channel.options.get("workbench_interactive_chat_sse") is True)
        if interactive is not None:
            parameters.pop("previous_response_id", None)
            parameters.pop("conversation", None)
        if live:
            parameters["stream"] = True
            if official_openai:
                parameters["stream_options"] = {"include_usage": True}
        projections = self._prepare_openai_tools(parameters, model, responses=False)
        parameters = self._adapt_openai_parameters(parameters, model, responses=False)
        if (interactive is not None and not interactive.compact and official_openai
                and self.channel.provider_id == "openai" and parameters.get("tools")
                and request.input.get(INTERNAL_NATIVE_TOOL_STATE_KEY) is True
                and not any(key.casefold() == "host" for key in self.channel.headers)):
            # The persistent interactive decoder accepts exactly one complete proposal.
            parameters["parallel_tool_calls"] = False
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "messages": self._chat_messages(
                request.input.get("messages"),
                allow_tool_state=request.input.get(INTERNAL_NATIVE_TOOL_STATE_KEY)
                is True,
                asset_resolver=lambda asset_id: self._asset_message_part(
                    asset_id,
                    asset_format="chat_completions",
                ),
            ),
            **parameters,
        }
        if interactive is not None and interactive.protocol_material is not None and payload.get("tools"):
            from .v2.agent_runtime.provider_items import deepseek_messages, deepseek_protocol, deepseek_thinking
            if deepseek_protocol(self.channel) and deepseek_thinking(payload):
                deepseek_messages(request.input["messages"], payload["messages"], interactive.protocol_material)
        data = self._request_json(
            "POST",
            "chat/completions",
            payload,
            wait_for_output=True,
            **({"interactive_sse": "chat"} if live else {}),
        )
        choices = data.get("choices")
        if not isinstance(choices, list) or not choices:
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_choices",
                "provider response contains no choices",
            )
        choice = choices[0]
        message = choice.get("message") if isinstance(choice, dict) else None
        if not isinstance(message, dict):
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_message",
                "provider response contains no message",
            )
        tool_calls = message.get("tool_calls")
        text = self._content_text(message.get("content"))
        reasoning = message.get("reasoning_content")
        if not isinstance(reasoning, str):
            reasoning = ""
        if interactive is not None and interactive.protocol_material is not None and payload.get("tools"):
            from .v2.agent_runtime.provider_items import deepseek_protocol, deepseek_thinking
            if deepseek_protocol(self.channel) and deepseek_thinking(payload) and isinstance(message.get("reasoning_content"), str):
                interactive.protocol_output = {"deepseek_reasoning": reasoning}
        result: dict[str, Any] = {
            "data": {
                "text": text,
                "finish_reason": choice.get("finish_reason"),
                "provider_response_id": data.get("id"),
            },
            "artifacts": [],
            "usage": self._usage(data.get("usage")),
        }
        if reasoning and interactive is None:
            result["data"]["reasoning"] = reasoning
        if interactive is not None and interactive.expose_items:
            from .v2.agent_runtime.provider_items import chat_items
            result["data"]["interactive_items"] = chat_items(text, reasoning)
        if isinstance(tool_calls, list) and tool_calls:
            result["data"]["tool_calls"] = self._restore_native_tool_arguments(tool_calls, projections)
        if self.channel.adapter == "qwen":
            self._append_qwen_sources(
                data,
                choice,
                message,
                result["data"],
            )
        if native_search_kind == "qwen_chat":
            result["data"]["native_web_search"] = self._native_search_observation(
                native_search_kind,
                result["data"].get("web_sources", []),
                evidence=True,
                empty_is_success=True,
            )
        elif native_search_kind == "glm_chat":
            evidence, sources = self._glm_web_search_sources(data, choice, message)
            if evidence:
                if sources and "web_sources" not in result["data"]:
                    result["data"]["web_sources"] = sources
                result["data"]["native_web_search"] = self._native_search_observation(
                    native_search_kind,
                    sources,
                    evidence=True,
                )
        return result

    def _openai_responses(
        self,
        request: JobRequest,
        model: ModelSpec,
        *,
        native_search_kind: str | None = None,
    ) -> dict[str, Any]:
        parameters = self._parameters(model, request)
        background = parameters.pop("background", False)
        if background is not False and background is not None:
            raise ProviderExecutionError(
                "llm.background_not_supported",
                "the workbench accepts synchronous Responses requests only",
            )
        allow_tool_state = request.input.get(INTERNAL_NATIVE_TOOL_STATE_KEY) is True
        tools = parameters.pop("tools", _MISSING)
        projections: dict[str, ToolSchemaProjection] = {}
        parallel_tool_calls = parameters.get("parallel_tool_calls", _MISSING)
        if tools is not _MISSING or parallel_tool_calls is not _MISSING:
            if not allow_tool_state:
                raise ProviderExecutionError(
                    "llm.request_invalid",
                    "native tool controls are reserved for the workbench",
                )
            if tools is _MISSING or parallel_tool_calls is not False:
                raise ProviderExecutionError(
                    "llm.request_invalid",
                    "internal Responses tool calls must be non-parallel",
                )
            native_parameters = {"tools": tools}
            projections = self._prepare_openai_tools(native_parameters, model, responses=True)
            parameters["tools"] = self._responses_tools(native_parameters["tools"])
        if native_search_kind in {"openai_responses", "volcengine_responses"}:
            parameters["tools"] = [
                *parameters.get("tools", []),
                {"type": "web_search"},
            ]
        response_format = parameters.pop("response_format", None)
        interactive = self._interactive_wire()
        if interactive is not None and interactive.output_limit is not None:
            parameters["max_output_tokens"] = interactive.output_limit
        # Only exact supported endpoints opt into the private live transport.
        # Compatible endpoints retain unary behavior unless their registered
        # channel configuration explicitly advertises Responses SSE.
        live = interactive is not None and not interactive.compact and (
            self.channel.base_url.rstrip("/").lower() == OPENAI_BASE_URL
            or self.channel.options.get("workbench_interactive_responses_sse") is True)
        if interactive is not None:
            # A prior provider conversation is not Workbench's local ledger.
            # Leave normal account storage policy unchanged, but never accept
            # an unrelated continuation identifier from configured defaults.
            parameters.pop("previous_response_id", None)
            parameters.pop("conversation", None)
            from .v2.agent_runtime.provider_items import responses_protocol
            if interactive.protocol_material is not None and responses_protocol(self.channel):
                parameters["store"] = False  # Workbench owns the stateless rollout.
                include = parameters.get("include", [])
                if include is None:
                    include = []
                if type(include) is list and all(type(value) is str for value in include):
                    parameters["include"] = list(dict.fromkeys([*include, "reasoning.encrypted_content"]))
        if live:
            parameters["stream"] = True
        parameters = self._adapt_openai_parameters(parameters, model, responses=True)
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "input": self._responses_input(
                request.input.get("messages"),
                allow_tool_state=allow_tool_state,
                preserve_assistant_phase=interactive is not None,
                protocol_material=None if interactive is None else interactive.protocol_material,
                asset_resolver=lambda asset_id: self._asset_message_part(
                    asset_id,
                    asset_format="responses",
                ),
            ),
            **parameters,
        }
        if response_format is not None:
            payload["text"] = {"format": self._responses_format(response_format)}
        response_path = (
            self._volcengine_responses_url()
            if native_search_kind == "volcengine_responses"
            else "responses"
        )
        data = self._request_json(
            "POST",
            response_path,
            payload,
            wait_for_output=True,
            **({"interactive_sse": "responses"} if live else {}),
        )
        if interactive is not None:
            interactive.terminal_usage = self._usage(data.get("usage"))
        self._validate_responses_status(
            data,
            native_search_kind=native_search_kind,
        )
        if interactive is not None and interactive.protocol_material is not None:
            from .v2.agent_runtime.provider_items import responses_protocol, responses_reasoning
            if responses_protocol(self.channel) and (items := responses_reasoning(data)):
                interactive.protocol_output = {"responses_reasoning": items}
        text_chunks: list[str] = []
        reasoning_chunks: list[str] = []
        tool_calls: list[dict[str, Any]] = []
        sources: list[dict[str, str]] = []
        source_urls: set[str] = set()
        native_search_completed = False
        for item in data.get("output", []):
            if not isinstance(item, dict):
                continue
            item_type = item.get("type")
            if item_type == "reasoning":
                for part in item.get("summary", []):
                    if isinstance(part, dict) and isinstance(part.get("text"), str):
                        reasoning_chunks.append(part["text"])
            elif item_type == "message":
                for part in item.get("content", []):
                    if not isinstance(part, dict):
                        continue
                    value = part.get("text") or part.get("refusal")
                    if isinstance(value, str):
                        text_chunks.append(value)
                    for annotation in part.get("annotations", []):
                        self._append_source(annotation, sources, source_urls)
            elif item_type == "function_call":
                tool_calls.append(
                    {
                        "call_id": item.get("call_id"),
                        "name": item.get("name"),
                        "arguments": item.get("arguments"),
                    }
                )
            elif item_type == "web_search_call" and item.get("status") in {
                "completed",
                "succeeded",
            }:
                native_search_completed = True
            action = item.get("action")
            if isinstance(action, dict):
                for source in action.get("sources", []):
                    self._append_source(source, sources, source_urls)
        output_text = data.get("output_text")
        if not text_chunks and isinstance(output_text, str):
            text_chunks.append(output_text)
        if not text_chunks and not tool_calls:
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_output",
                "OpenAI response contains no output",
            )
        result_data: dict[str, Any] = {
            "text": "".join(text_chunks),
            "provider_response_id": data.get("id"),
            "status": data.get("status"),
        }
        if reasoning_chunks and interactive is None:
            result_data["reasoning"] = "".join(reasoning_chunks)
        if interactive is not None and interactive.expose_items:
            from .v2.agent_runtime.provider_items import InvalidStream, responses_items
            try:
                result_data["interactive_items"] = responses_items(data, mark_invalid_assistant=True)
            except (InvalidStream, TypeError):
                raise ProviderExecutionError("llm.provider_response_invalid", "provider items are invalid") from None
        if tool_calls:
            result_data["tool_calls"] = self._restore_native_tool_arguments(tool_calls, projections)
        if sources:
            result_data["web_sources"] = sources
        if (
            native_search_kind in {"openai_responses", "volcengine_responses"}
            and native_search_completed
        ):
            result_data["native_web_search"] = self._native_search_observation(
                native_search_kind,
                sources,
                evidence=True,
            )
        return {
            "data": result_data,
            "artifacts": [],
            "usage": self._usage(data.get("usage")),
        }

    def _validate_responses_status(
        self,
        data: dict[str, Any],
        *,
        native_search_kind: str | None,
    ) -> None:
        status = data.get("status", _MISSING)
        official_endpoint = (
            native_search_kind in {"openai_responses", "volcengine_responses"}
            or self.channel.base_url.rstrip("/").casefold()
            == OPENAI_BASE_URL.casefold()
        )
        if status is _MISSING:
            if official_endpoint:
                raise ProviderExecutionError(
                    "llm.provider_response_invalid.status",
                    "OpenAI response does not contain a completion status",
                )
            return
        if status == "completed":
            return
        if not isinstance(status, str) or status not in _RESPONSES_STATUS_ERRORS:
            raise ProviderExecutionError(
                "llm.provider_response_invalid.status",
                "OpenAI response contains an invalid completion status",
            )
        code, message = _RESPONSES_STATUS_ERRORS[status]
        raise ProviderExecutionError(code, message)

    def _ollama_chat(
        self,
        request: JobRequest,
        model: ModelSpec,
    ) -> dict[str, Any]:
        parameters = self._parameters(model, request)
        interactive = self._interactive_wire()
        if interactive is not None and interactive.output_limit is not None:
            parameters["num_predict"] = interactive.output_limit
        response_format = parameters.pop("response_format", None)
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "messages": self._ollama_messages(request.input.get("messages")),
            # The workbench remains non-streaming to callers, but the native
            # Ollama connection must stream internally so closing it actually
            # interrupts generation instead of waiting for the complete body.
            "stream": True,
        }
        for key in ("think", "keep_alive", "logprobs", "top_logprobs"):
            if key in parameters:
                payload[key] = parameters.pop(key)
        if parameters:
            payload["options"] = parameters
        if response_format is not None:
            payload["format"] = _ollama_response_format(response_format)
        if self._cancellation.is_set():
            raise self._cancelled_error()
        lease_key = _ollama_lease_key(
            self.channel.base_url,
            model.provider_model,
        )
        _acquire_ollama_lease(lease_key)
        with self._active_model_lock:
            self._active_ollama_model = model.provider_model
            self._active_ollama_key = lease_key
        try:
            data = self._request_ollama_stream("chat", payload)
        finally:
            with self._active_model_lock:
                lease_state, should_unload = _release_ollama_lease(lease_key)
                self._active_ollama_model = None
                self._active_ollama_key = None
                self._idle_ollama_model = model.provider_model
                self._idle_ollama_key = lease_key
            # Generation has stopped even when a deferred model unload still
            # needs to wait for another job sharing the same Ollama model.
            self._execution_finished.set()
            if should_unload:
                succeeded, diagnostic = self._unload_ollama_model(model.provider_model)
                _complete_ollama_unload(
                    lease_key,
                    lease_state,
                    succeeded=succeeded,
                    diagnostic=diagnostic,
                )
                if succeeded or self._cancellation.is_set():
                    with self._active_model_lock:
                        if self._idle_ollama_key == lease_key:
                            self._idle_ollama_model = None
                            self._idle_ollama_key = None
        message = data.get("message")
        if not isinstance(message, dict):
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_message",
                "Ollama response contains no message",
            )
        text = self._content_text(message.get("content"))
        result: dict[str, Any] = {
            "data": {
                "text": text,
                "finish_reason": data.get("done_reason"),
                "status": "completed" if data.get("done") else "incomplete",
            },
            "artifacts": [],
            "usage": {
                "input_tokens": data.get("prompt_eval_count"),
                "output_tokens": data.get("eval_count"),
                "total_tokens": self._sum_tokens(
                    data.get("prompt_eval_count"), data.get("eval_count")
                ),
                "provider_usage": {
                    key: data[key]
                    for key in (
                        "prompt_eval_count",
                        "eval_count",
                        "total_duration",
                    )
                    if key in data
                },
            },
        }
        thinking = message.get("thinking")
        if isinstance(thinking, str) and thinking and interactive is None:
            result["data"]["reasoning"] = thinking
        if interactive is not None and interactive.expose_items:
            from .v2.agent_runtime.provider_items import chat_items
            result["data"]["interactive_items"] = chat_items(text, thinking if isinstance(thinking, str) else "")
        return result

    def _request_ollama_stream(
        self,
        path: str,
        payload: dict[str, Any],
    ) -> dict[str, Any]:
        observation = ProviderWireObservation(
            getattr(self, "_wire_observer", None), method="POST", path=path, payload=payload,
        )
        interactive = self._interactive_wire()
        if observation.observer is not None and interactive is None and not observation.measure:
            observation.lines = []
        deadline = time.monotonic() + self._generation_timeout_seconds
        completed = threading.Event()
        timed_out = threading.Event()
        interrupt_watcher = threading.Thread(
            target=self._close_on_interrupt,
            args=(completed, deadline, timed_out),
            name="yichen-workbench-http-interrupt",
            daemon=True,
        )
        interrupt_watcher.start()
        content: list[str] = []
        thinking: list[str] = []
        final: dict[str, Any] | None = None
        first_ns = last_emit_ns = None
        live_text = ""
        physical_started = None
        from .v2.agent_runtime.provider_items import InvalidStream, ResponsesStream
        exchange = ModelHttpExchange("POST", json_payload=payload, native_ollama=True)
        try:
            stream_error: ProviderExecutionError | None = None
            url = self._url(path)
            timeout = self._request_timeout(wait_for_output=True)
            physical_started = time.monotonic_ns()
            if observation.measure:
                observation.started_ns = physical_started
            with self._client.stream("POST", url, json=payload, timeout=timeout, **exchange.options) as response:
                exchange.received(response.status_code)
                observation.status_code = response.status_code
                try:
                    if not response.is_success:
                        response.read()
                        observation.lines = None
                        observation.received(response.status_code, response.content)
                        raise self._http_error(response)
                    lines = (response.iter_lines() if interactive is None else
                             ResponsesStream.iter_lines(response.iter_bytes(), allow_unterminated=True))
                    for line in lines:
                        if observation.lines is not None:
                            observation.lines.append(line)
                        if self._cancellation.is_set():
                            raise self._cancelled_error()
                        if timed_out.is_set() or time.monotonic() >= deadline:
                            raise ProviderExecutionError(
                                _GENERATION_TIMEOUT_CODE,
                                _GENERATION_TIMEOUT_MESSAGE,
                                retryable=True,
                            )
                        if not line.strip():
                            continue
                        try:
                            chunk = json.loads(line)
                        except ValueError as error:
                            raise ProviderExecutionError(
                                "llm.provider_response_invalid.not_object",
                                "Ollama stream contains invalid JSON",
                            ) from error
                        if not isinstance(chunk, dict):
                            raise ProviderExecutionError(
                                "llm.provider_response_invalid.not_object",
                                "Ollama stream entries must be JSON objects",
                            )
                        if chunk.get("error"):
                            message = str(chunk["error"])
                            if _is_context_length_rejection(
                                chunk["error"],
                                message=message,
                                status_code=response.status_code,
                            ):
                                raise ProviderExecutionError(
                                    _CONTEXT_LENGTH_UNSUPPORTED_CODE,
                                    _CONTEXT_LENGTH_UNSUPPORTED_MESSAGE,
                                    retryable=False,
                                    status_code=response.status_code,
                                )
                            raise ProviderExecutionError(
                                "llm.provider_request_failed",
                                self._redact(message)[:500],
                                retryable=False,
                            )
                        message = chunk.get("message")
                        if isinstance(message, dict):
                            value = message.get("content")
                            thought = message.get("thinking")
                            if interactive is not None and (value or thought) and first_ns is None:
                                first_ns = time.monotonic_ns()
                            if isinstance(value, str) and value:
                                if interactive is not None and interactive.expose_items:
                                    if not content:
                                        observation.observer("interactive_item_added", {"index": 0, "item_type": "assistant_message"})
                                    now = time.monotonic_ns()
                                    if len(live_text) < 32 * 1024:
                                        live_text += value[:32 * 1024 - len(live_text)]
                                        if last_emit_ns is None or now - last_emit_ns >= 50_000_000:
                                            observation.observer("interactive_items", {0: {
                                                "item_type": "assistant_message", "text": live_text}})
                                            last_emit_ns = now
                                content.append(value)
                            if isinstance(thought, str) and thought:
                                if interactive is not None and interactive.expose_items and not thinking:
                                    observation.observer("interactive_item_added", {"index": 1, "item_type": "reasoning"})
                                thinking.append(thought)
                        final = chunk
                except ProviderExecutionError as error:
                    stream_error = error
                except InvalidStream:
                    stream_error = ProviderExecutionError("llm.provider_response_invalid.incomplete",
                                                          "Ollama stream is invalid or oversized")
            if stream_error is not None:
                raise stream_error
            if final is None or final.get("done") is not True:
                raise ProviderExecutionError(
                    "llm.provider_response_invalid.incomplete",
                    "Ollama stream ended before a terminal response",
                    retryable=True,
                )
            message = final.get("message")
            if not isinstance(message, dict):
                message = {}
            final["message"] = {
                **message,
                "content": "".join(content),
                "thinking": "".join(thinking),
            }
            return final
        except ProviderExecutionError:
            raise
        except (httpx.HTTPError, RuntimeError) as error:
            if self._cancellation.is_set():
                raise self._cancelled_error() from error
            if timed_out.is_set() or time.monotonic() >= deadline:
                raise ProviderExecutionError(
                    _GENERATION_TIMEOUT_CODE,
                    _GENERATION_TIMEOUT_MESSAGE,
                    retryable=True,
                ) from error
            raise ProviderExecutionError(
                "llm.provider_unreachable",
                self._redact(str(error))[:500],
                retryable=True,
            ) from error
        finally:
            if final is not None and final.get("done") is True:
                exchange.report(final, ollama=True)
            exchange.finish(sys.exception())
            ended = time.monotonic_ns() if physical_started is not None else None
            if observation.measure:
                observation.ended_ns = ended
                if final is not None and final.get("done") is True:
                    observation.reported_usage = {"input_tokens": final.get("prompt_eval_count"),
                        "output_tokens": final.get("eval_count")}
            completed.set()
            interrupt_watcher.join(timeout=0.5)
            if ended is not None and (interactive is not None or observation.measure):
                duration = None if final is None or final.get("done") is not True else final.get("eval_duration")
                observation.timings = {"elapsed_ms": (ended - physical_started) // 1_000_000,
                    "first_token_ms": None if first_ns is None else (first_ns - physical_started) // 1_000_000,
                    "decode_ms": duration // 1_000_000 if type(duration) is int and duration > 0 else None}
            observation.finish(sys.exception())

    def _unload_ollama_model(self, model: str) -> tuple[bool, str | None]:
        payload = {"model": model, "prompt": "", "keep_alive": 0}
        for attempt in range(3):
            try:
                with httpx.Client(
                    headers=self._headers,
                    timeout=httpx.Timeout(2.0),
                    transport=self._transport,
                    trust_env=self._trust_env,
                ) as client:
                    response = client.post(self._url("generate"), json=payload)
                    if response.is_success:
                        return True, None
            except (httpx.HTTPError, RuntimeError):
                if attempt == 2:
                    return False, "llm.ollama_unload_request_failed"
            if attempt < 2:
                time.sleep(0.2 * (attempt + 1))
        return False, "llm.ollama_unload_rejected"

    @staticmethod
    def _ollama_abort_result(
        state: _OllamaLeaseState,
    ) -> ProviderAbortResult:
        deadline = time.monotonic() + 7.0
        with _OLLAMA_LEASE_CONDITION:
            while state.unload_in_progress and time.monotonic() < deadline:
                _OLLAMA_LEASE_CONDITION.wait(
                    timeout=max(0.0, deadline - time.monotonic())
                )
            if state.unload_succeeded is True:
                return ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=True,
                    diagnostic="llm.ollama_abort_and_unload_completed",
                )
            if state.active_count > 0:
                return ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=False,
                    diagnostic="llm.ollama_unload_deferred_active_leases",
                )
            if state.unload_in_progress:
                return ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=False,
                    diagnostic="llm.ollama_unload_confirmation_timeout",
                )
            return ProviderAbortResult(
                provider_interrupted=True,
                resources_released=False,
                diagnostic=state.unload_diagnostic or "llm.ollama_unload_failed",
            )

    def _embedding(self, request: JobRequest, model: ModelSpec) -> dict[str, Any]:
        texts = request.input.get("texts")
        usage: dict[str, Any] | None
        if (
            self.channel.adapter == "ollama"
            and self.channel.options.get("api_variant", "native") == "native"
        ):
            data = self._request_json(
                "POST",
                "embed",
                {
                    "model": model.provider_model,
                    "input": texts,
                    **self._parameters(model, request),
                },
            )
            embeddings = data.get("embeddings")
            usage = {
                "input_tokens": data.get("prompt_eval_count"),
                "output_tokens": None,
                "total_tokens": data.get("prompt_eval_count"),
                "provider_usage": {
                    key: data[key]
                    for key in ("prompt_eval_count", "total_duration")
                    if key in data
                },
            }
        else:
            data = self._request_json(
                "POST",
                "embeddings",
                {
                    "model": model.provider_model,
                    "input": texts,
                    **self._parameters(model, request),
                },
            )
            records = data.get("data")
            embeddings = (
                [record.get("embedding") for record in records]
                if isinstance(records, list)
                else None
            )
            usage = self._usage(data.get("usage"))
        if not isinstance(embeddings, list) or not embeddings:
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_output",
                "embedding response contains no vectors",
            )
        return {
            "data": {"embeddings": embeddings},
            "artifacts": [],
            "usage": usage,
        }

    def _rerank(self, request: JobRequest, model: ModelSpec) -> dict[str, Any]:
        data = self._request_json(
            "POST",
            "rerank",
            {
                "model": model.provider_model,
                "query": request.input.get("query"),
                "documents": request.input.get("documents"),
                **self._parameters(model, request),
            },
        )
        results = data.get("results") or data.get("data")
        if not isinstance(results, list):
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_output",
                "rerank response contains no results",
            )
        return {
            "data": {"results": results},
            "artifacts": [],
            "usage": self._usage(data.get("usage")),
        }

    def _media_generation(
        self,
        request: JobRequest,
        model: ModelSpec,
        kind: AssetKind,
    ) -> dict[str, Any]:
        if self._asset_manager is None:
            raise ProviderExecutionError(
                "llm.asset_runtime_unavailable",
                "media generation requires the Workbench asset runtime",
            )
        option_key = (
            "image_generation_path"
            if kind is AssetKind.IMAGE
            else "video_generation_path"
        )
        default_path = (
            "images/generations" if kind is AssetKind.IMAGE else "videos/generations"
        )
        path = self.channel.options.get(option_key, default_path)
        if (
            not isinstance(path, str)
            or not path
            or path.startswith(("/", "http://", "https://"))
            or ".." in path.split("/")
        ):
            raise ProviderExecutionError(
                "llm.channel_invalid",
                f"{option_key} is invalid",
            )
        payload: dict[str, Any] = {
            "model": model.provider_model,
            "prompt": request.input["prompt"],
            **self._parameters(model, request),
        }
        asset_ids = request.input.get("asset_ids", [])
        if asset_ids:
            input_assets: list[str] = []
            for asset_id in asset_ids:
                part = self._asset_message_part(
                    asset_id,
                    asset_format="responses",
                )
                data_uri = part.get("image_url") or part.get("file_data")
                if not isinstance(data_uri, str):
                    raise ProviderExecutionError(
                        "llm.asset_input_unsupported",
                        "generation input asset cannot be encoded for this adapter",
                    )
                input_assets.append(data_uri)
            payload["input_assets"] = input_assets
        glm_video = kind is AssetKind.VIDEO and self.channel.adapter == "glm"
        deadline, interval = self._glm_video_policy() if glm_video else (None, None)
        data = self._request_json(
            "POST",
            path,
            payload,
            wait_for_output=True,
            maximum_response_bytes=_MEDIA_JSON_RESPONSE_LIMIT_BYTES,
            generation_deadline=deadline,
        )
        if glm_video and not (data.get("data") or data.get("artifacts") or data.get("videos")):
            data = self._poll_glm_video(data, deadline, interval)
        records = data.get("data") or data.get("artifacts") or data.get("videos")
        if not isinstance(records, list) or not records:
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_artifacts",
                "media generation response contains no artifacts",
            )
        if len(records) > MAX_OUTPUT_ARTIFACTS:
            raise ProviderExecutionError(
                "llm.provider_response_invalid.too_many_artifacts",
                "media generation response exceeds the artifact count limit",
            )
        artifacts: list[dict[str, object]] = []
        revised_prompts: list[str] = []
        remaining_bytes = MAX_TOTAL_OUTPUT_ARTIFACT_BYTES
        try:
            for index, record in enumerate(records):
                if not isinstance(record, dict):
                    raise ProviderExecutionError(
                        "llm.provider_artifact_invalid",
                        "provider artifact descriptor must be an object",
                    )
                mime_type = record.get("mime_type")
                if not isinstance(mime_type, str):
                    mime_type = "image/png" if kind is AssetKind.IMAGE else "video/mp4"
                display_name = record.get("display_name") or record.get("filename")
                if not isinstance(display_name, str):
                    extension = ".png" if kind is AssetKind.IMAGE else ".mp4"
                    display_name = f"generated-{index + 1}{extension}"
                artifact_id = f"generated-{kind.value}-{index + 1}"
                encoded = record.get("b64_json") or record.get("base64")
                if isinstance(encoded, str):
                    artifact = self._asset_manager.materialize_base64(
                        asset_id=artifact_id,
                        kind=kind,
                        mime_type=mime_type,
                        display_name=display_name,
                        encoded=encoded,
                        maximum_bytes=remaining_bytes,
                    )
                elif isinstance(record.get("url"), str):
                    artifact = self._download_artifact(
                        record["url"],
                        asset_id=artifact_id,
                        kind=kind,
                        mime_type=mime_type,
                        display_name=display_name,
                        maximum_bytes=min(kind.maximum_bytes, remaining_bytes),
                    )
                else:
                    raise AssetResolutionError(
                        "llm.provider_artifact_invalid",
                        "provider artifact contains neither base64 bytes nor a URL",
                    )
                artifacts.append(artifact)
                remaining_bytes -= int(artifact["size_bytes"])
                revised_prompt = record.get("revised_prompt")
                if isinstance(revised_prompt, str):
                    revised_prompts.append(revised_prompt)
            result_data: dict[str, object] = {
                "provider_response_id": data.get("id"),
                "status": data.get("status", "completed"),
            }
            if revised_prompts:
                result_data["revised_prompts"] = revised_prompts
            return self._asset_manager.private_output(
                data=result_data,
                artifacts=artifacts,
                usage=self._usage(data.get("usage")),
            )
        except AssetResolutionError as error:
            self._asset_manager.discard_outputs(artifacts)
            raise ProviderExecutionError(error.code, error.message) from error
        except Exception:
            self._asset_manager.discard_outputs(artifacts)
            raise

    def _glm_video_policy(self) -> tuple[float, float]:
        budget = self.channel.options.get("video_poll_timeout_seconds", 600)
        if type(budget) not in {int, float} or not math.isfinite(budget) or not 0 < budget <= 7200:
            raise ProviderExecutionError("llm.channel_invalid", "invalid GLM video timeout")
        interval = self.channel.options.get("video_poll_interval_seconds", 2)
        if type(interval) not in {int, float} or not math.isfinite(interval) or not 0.05 <= interval <= 30:
            raise ProviderExecutionError("llm.channel_invalid", "invalid GLM video polling interval")
        return time.monotonic() + min(budget, self._generation_timeout_seconds), float(interval)

    def _poll_glm_video(self, submission: dict[str, Any], deadline: float, interval: float) -> dict[str, Any]:
        task = submission.get("id") or submission.get("task_id")
        if not isinstance(task, str) or re.fullmatch(r"[A-Za-z0-9_-]{1,128}", task) is None:
            raise ProviderExecutionError("llm.provider_result_unknown", "GLM returned no valid video task identity")
        # Only this issued task is polled. An ambiguous poll or timeout does
        # not submit a second generation request.
        while time.monotonic() < deadline:
            try:
                status = self._request_json("GET", f"async-result/{task}", None,
                    wait_for_output=True, generation_deadline=deadline)
            except ProviderExecutionError as error:
                if error.code == "llm.request_cancelled":
                    raise
                raise ProviderExecutionError(
                    "llm.provider_result_unknown", "GLM video was submitted; its completion is not confirmed",
                ) from error
            state = status.get("task_status") or status.get("status")
            state = state.upper() if isinstance(state, str) else ""
            if state in {"SUCCESS", "SUCCEEDED", "COMPLETED"}:
                return {**status, "id": task, "status": "completed",
                        "data": status.get("video_result") or status.get("data")}
            if state in {"FAIL", "FAILED"}:
                raise ProviderExecutionError("llm.provider_generation_failed", "GLM reported video generation failure")
            if state not in {"PROCESSING", "PENDING", "RUNNING", "QUEUED", "SUBMITTED"}:
                break
            if self._cancellation.wait(min(interval, max(0, deadline - time.monotonic()))):
                raise self._cancelled_error()
        raise ProviderExecutionError("llm.provider_result_unknown", "GLM video was submitted; its completion is not confirmed")

    def _download_artifact(
        self,
        url: str,
        *,
        asset_id: str,
        kind: AssetKind,
        mime_type: str,
        display_name: str,
        maximum_bytes: int,
    ) -> dict[str, object]:
        if self._asset_manager is None or maximum_bytes <= 0:
            raise AssetResolutionError(
                "llm.provider_artifact_too_large",
                "provider artifact exceeds the Workbench byte limit",
            )
        parsed = urlsplit(url)
        base = urlsplit(self.channel.base_url)
        configured_hosts = self.channel.options.get("artifact_hosts", [])
        if not isinstance(configured_hosts, list) or any(
            not isinstance(host, str) or not host for host in configured_hosts
        ):
            raise ProviderExecutionError(
                "llm.channel_invalid",
                "artifact_hosts must be an array of host names",
            )
        allowed_hosts = {base.hostname, *configured_hosts}
        if (
            parsed.scheme not in {"http", "https"}
            or parsed.hostname not in allowed_hosts
            or parsed.username is not None
            or parsed.password is not None
            or parsed.fragment
            or (parsed.scheme != "https" and not _is_loopback_url(url))
        ):
            raise ProviderExecutionError(
                "llm.provider_artifact_url_rejected",
                "provider artifact URL is outside the configured host boundary",
            )
        owns_client = parsed.hostname != base.hostname
        client = (
            httpx.Client(
                headers={"Accept-Encoding": "identity"},
                timeout=self.runtime.request_timeout_seconds,
                trust_env=False,
            )
            if owns_client
            else self._client
        )
        try:
            stream_error: ProviderExecutionError | None = None
            artifact: dict[str, object] | None = None
            with client.stream("GET", url, follow_redirects=False) as response:
                try:
                    if not response.is_success:
                        raise self._http_error(
                            response,
                            self._read_error_response(response),
                        )
                    declared_size = response.headers.get("content-length")
                    if declared_size is not None and (
                        not declared_size.isdigit()
                        or int(declared_size) > maximum_bytes
                    ):
                        raise ProviderExecutionError(
                            "llm.provider_artifact_too_large",
                            "provider artifact exceeds the byte limit",
                        )
                    content_type = response.headers.get("content-type", "").split(
                        ";", 1
                    )
                    artifact = self._asset_manager.materialize_chunks(
                        asset_id=asset_id,
                        kind=kind,
                        mime_type=content_type[0] or mime_type,
                        display_name=display_name,
                        chunks=self._artifact_response_chunks(response),
                        maximum_bytes=maximum_bytes,
                    )
                except ProviderExecutionError as error:
                    stream_error = error
            if stream_error is not None:
                raise stream_error
            if artifact is None:
                raise ProviderExecutionError(
                    "llm.provider_artifact_invalid",
                    "provider artifact could not be materialized",
                )
            return artifact
        finally:
            if owns_client:
                client.close()

    def _artifact_response_chunks(
        self,
        response: httpx.Response,
    ) -> Iterator[bytes]:
        for chunk in response.iter_bytes():
            if self._cancellation.is_set():
                raise self._cancelled_error()
            yield chunk

    def _read_bounded_response(
        self,
        response: httpx.Response,
        *,
        maximum_bytes: int,
        deadline: float | None,
        timed_out: threading.Event,
    ) -> bytes:
        declared_size = response.headers.get("content-length")
        if declared_size is not None and declared_size.isdigit():
            if int(declared_size) > maximum_bytes:
                raise ProviderExecutionError(
                    "llm.provider_response_too_large",
                    "provider response exceeds the Workbench byte limit",
                )
        content = bytearray()
        for chunk in response.iter_bytes():
            if self._cancellation.is_set():
                raise self._cancelled_error()
            if timed_out.is_set() or (
                deadline is not None and time.monotonic() >= deadline
            ):
                raise ProviderExecutionError(
                    _GENERATION_TIMEOUT_CODE,
                    _GENERATION_TIMEOUT_MESSAGE,
                    retryable=True,
                )
            content.extend(chunk)
            if len(content) > maximum_bytes:
                raise ProviderExecutionError(
                    "llm.provider_response_too_large",
                    "provider response exceeds the Workbench byte limit",
                )
        return bytes(content)

    def _read_error_response(self, response: httpx.Response) -> bytes:
        content = bytearray()
        for chunk in response.iter_bytes():
            if self._cancellation.is_set():
                raise self._cancelled_error()
            remaining = _PROVIDER_ERROR_RESPONSE_LIMIT_BYTES - len(content)
            if remaining <= 0:
                break
            content.extend(chunk[:remaining])
            if len(chunk) > remaining:
                break
        return bytes(content)

    def _requested_native_web_search(self, request: JobRequest) -> str | None:
        requested = request.input.get(INTERNAL_NATIVE_WEB_SEARCH_KEY, _MISSING)
        if requested is _MISSING:
            return None
        supported = native_web_search_kind(self.channel)
        if (
            not isinstance(requested, str)
            or requested != supported
            or not getattr(self.channel, "native_web_search_enabled", False)
        ):
            raise ProviderExecutionError(
                "llm.request_invalid",
                "native web search control does not match the selected channel",
            )
        return requested

    def _volcengine_responses_url(self) -> str:
        parsed = urlsplit(self.channel.base_url)
        if parsed.scheme not in {"http", "https"} or not parsed.netloc:
            raise ProviderExecutionError(
                "llm.channel_invalid",
                "Volcengine native web search requires a valid channel URL",
            )
        return f"{self.channel.base_url.rstrip('/')}/responses"

    def _parameters(self, model: ModelSpec, request: JobRequest) -> dict[str, Any]:
        parameters = merged_provider_parameters(model, request)
        features = request.parameters.get("features", {})
        local_model = self.channel.adapter in {"ollama", LOCAL_LLAMA_ADAPTER}
        if isinstance(features, dict) and "thinking" in features:
            thinking = features["thinking"]
            if not isinstance(thinking, bool):
                raise ProviderExecutionError(
                    "llm.request_invalid",
                    "features.thinking must be a boolean",
                )
            if local_model:
                parameters["think"] = thinking
        if not local_model:
            # These are Ollama transport controls, not portable
            # Chat Completions or Responses parameters.
            parameters.pop("think", None)
            parameters.pop("keep_alive", None)
        for key in ("enable_search", "search_options", "web_search_options"):
            parameters.pop(key, None)
        return parameters

    def _adapt_openai_parameters(
        self, parameters: dict[str, Any], model: ModelSpec, *, responses: bool,
    ) -> dict[str, Any]:
        if self.channel.adapter != "openai":
            return parameters
        try:
            return adapt_chat_parameters(
                parameters, model=model.provider_model, responses=responses,
                has_tools=bool(parameters.get("tools")),
                official_model_rules=is_official_openai_url(self.channel.base_url),
            )
        except ValueError as error:
            raise ProviderExecutionError("llm.request_invalid", str(error)) from error

    def _prepare_openai_tools(
        self, parameters: dict[str, Any], model: ModelSpec, *, responses: bool,
    ) -> dict[str, ToolSchemaProjection]:
        tools = parameters.get("tools")
        if self.channel.adapter != "openai" or not isinstance(tools, list):
            return {}
        projections: dict[str, ToolSchemaProjection] = {}
        normalized = []
        for tool in tools:
            function = tool.get("function") if isinstance(tool, dict) else None
            if (
                isinstance(function, dict) and tool.get("type") == "function"
                and isinstance(function.get("parameters"), dict)
                and isinstance(function.get("name"), str)
                and (responses or function.get("strict") is True)
                and ("strict" not in function or isinstance(function["strict"], bool))
            ):
                projection = project_tool_schema(
                    function["parameters"], function.get("strict"), fine_tuned=(
                        is_official_openai_url(self.channel.base_url)
                        and model.provider_model.startswith("ft:")
                    ),
                )
                projections[function["name"]] = projection
                tool = {**tool, "function": {
                    **function, "parameters": projection.parameters, "strict": projection.strict,
                }}
            normalized.append(tool)
        parameters["tools"] = normalized
        return projections

    @staticmethod
    def _restore_native_tool_arguments(
        tool_calls: list[Any], projections: dict[str, ToolSchemaProjection],
    ) -> list[Any]:
        if not projections:
            return tool_calls
        normalized = []
        for call in tool_calls:
            function = call.get("function") if isinstance(call, dict) else None
            container = function if isinstance(function, dict) else call
            if not isinstance(container, dict) or container.get("name") not in projections:
                normalized.append(call)
                continue
            arguments = container.get("arguments")
            try:
                parsed = json.loads(arguments) if isinstance(arguments, str) else arguments
            except (ValueError, RecursionError):
                normalized.append(call)
                continue
            if not isinstance(parsed, dict):
                normalized.append(call)
                continue
            restored = projections[container["name"]].restore_arguments(parsed)
            if restored != parsed:
                container = {**container, "arguments": (
                    json.dumps(restored, ensure_ascii=False, separators=(",", ":"))
                    if isinstance(arguments, str) else restored
                )}
                call = {**call, "function": container} if isinstance(function, dict) else container
            normalized.append(call)
        return normalized

    def _request_json(
        self,
        method: str,
        path: str,
        payload: dict[str, Any] | None,
        *,
        wait_for_output: bool = False,
        maximum_response_bytes: int | None = None,
        generation_deadline: float | None = None,
        form_data: dict[str, Any] | None = None,
        files: dict[str, Any] | None = None,
        expected_binary: bool = False,
        interactive_sse: str | None = None,
    ) -> dict[str, Any] | bytes:
        response_limit = (
            maximum_response_bytes
            if maximum_response_bytes is not None
            else _json_response_limit(path)
        )
        deadline = None
        if wait_for_output:
            deadline = time.monotonic() + self._generation_timeout_seconds
            if generation_deadline is not None:
                deadline = min(deadline, generation_deadline)
        last_error: ProviderExecutionError | None = None
        # One submitted generation job is one physical provider call. The
        # owning workflow controls semantic retries and their idempotency keys.
        max_attempts = 1 if wait_for_output else self.runtime.max_retries + 1
        for attempt in range(max_attempts):
            if self._cancellation.is_set():
                raise self._cancelled_error()
            if deadline is not None and time.monotonic() >= deadline:
                raise ProviderExecutionError(
                    _GENERATION_TIMEOUT_CODE,
                    _GENERATION_TIMEOUT_MESSAGE,
                    retryable=True,
                )
            observation = ProviderWireObservation(
                getattr(self, "_wire_observer", None), method=method, path=path,
                payload=payload if form_data is None else form_data,
            )
            last_error = None
            completed = threading.Event()
            timed_out = threading.Event()
            interrupt_watcher = (
                threading.Thread(
                    target=self._close_on_interrupt,
                    args=(completed, deadline, timed_out),
                    name="yichen-workbench-http-interrupt",
                    daemon=True,
                )
                if wait_for_output
                else None
            )
            if interrupt_watcher is not None:
                interrupt_watcher.start()
            interactive = self._interactive_wire()
            physical_started = None
            responses_stream = None
            stream_result = None
            exchange = ModelHttpExchange(method, json_payload=payload if form_data is None else None,
                                         native_ollama=self.channel.adapter == "ollama")
            try:
                response_content: bytes
                stream_error: ProviderExecutionError | None = None
                body_arguments = {"json": payload}
                if form_data is not None:
                    body_arguments.update(data=form_data, files=files)
                url = self._url(path)
                timeout = self._request_timeout(wait_for_output=wait_for_output,
                        remaining_seconds=(deadline - time.monotonic()
                                           if deadline is not None and (interactive is not None or generation_deadline is not None)
                                           else None))
                if interactive is not None or observation.measure:
                    physical_started = time.monotonic_ns()
                    if observation.measure:
                        observation.started_ns = physical_started
                with self._client.stream(method, url, timeout=timeout, **body_arguments, **exchange.options) as streamed_response:
                    response = streamed_response
                    exchange.received(response.status_code)
                    observation.status_code = response.status_code
                    try:
                        if interactive_sse is not None and response.is_success:
                            from .v2.agent_runtime.provider_items import ChatStream, InvalidStream, ResponsesStream
                            media_type = response.headers.get("content-type", "").split(";", 1)[0].strip().lower()
                            if media_type != "text/event-stream":
                                raise ProviderExecutionError("llm.provider_response_invalid.content_type",
                                                             "interactive stream must use SSE")
                            def emit(items):
                                observation.observer("interactive_items", items)
                            def report_usage(usage):
                                interactive.terminal_usage = self._usage(usage)
                            def item_added(index, item):
                                observation.observer("interactive_item_added", {"index": index, **item})
                            def item_completed(index, item):
                                observation.observer("interactive_item_completed", {"index": index, **item})
                            assembly = ChatStream if interactive_sse == "chat" else ResponsesStream
                            completion = {"item_completed": item_completed} if assembly is ResponsesStream and interactive.expose_items else {}
                            responses_stream = assembly(emit=emit if interactive.expose_items else None,
                                report_usage=report_usage, item_added=item_added if interactive.expose_items else None, **completion)
                            try:
                                for line in ResponsesStream.iter_lines(response.iter_bytes()):
                                    if self._cancellation.is_set():
                                        raise self._cancelled_error()
                                    if timed_out.is_set() or time.monotonic() >= deadline:
                                        raise ProviderExecutionError(_GENERATION_TIMEOUT_CODE, _GENERATION_TIMEOUT_MESSAGE)
                                    responses_stream.feed(line)
                                stream_result = responses_stream.finish()
                            except InvalidStream:
                                raise ProviderExecutionError("llm.provider_response_invalid.incomplete",
                                                             "interactive stream is incomplete") from None
                            exchange.report(stream_result.get("usage"))
                            observation.body_complete = True
                        else:
                            response_content = (
                                self._read_bounded_response(
                                    streamed_response, maximum_bytes=response_limit, deadline=deadline, timed_out=timed_out,
                                ) if streamed_response.is_success else self._read_error_response(streamed_response)
                            )
                            if interactive is None:
                                observation.received(
                                    response.status_code, response_content, complete=(response.is_success or
                                        len(response_content) < _PROVIDER_ERROR_RESPONSE_LIMIT_BYTES),
                                )
                    except ProviderExecutionError as error:
                        # Let the response context close before the provider
                        # error escapes this generator-backed boundary.
                        stream_error = error
                if observation.measure:
                    observation.ended_ns = time.monotonic_ns()
                if stream_error is not None:
                    raise stream_error
                if timed_out.is_set() or (
                    deadline is not None and time.monotonic() >= deadline
                ):
                    raise ProviderExecutionError(
                        _GENERATION_TIMEOUT_CODE,
                        _GENERATION_TIMEOUT_MESSAGE,
                        retryable=True,
                    )
                if response.is_success:
                    if stream_result is not None:
                        return stream_result
                    if expected_binary:
                        return response_content
                    _require_json_content_type(response)
                    value = _decode_json_object(response_content)
                    if timed_out.is_set() or (
                        deadline is not None and time.monotonic() >= deadline
                    ):
                        raise ProviderExecutionError(
                            _GENERATION_TIMEOUT_CODE,
                            _GENERATION_TIMEOUT_MESSAGE,
                            retryable=True,
                        )
                    if not isinstance(value, dict):
                        raise ProviderExecutionError(
                            "llm.provider_response_invalid.not_object",
                            "provider response must be a JSON object",
                        )
                    exchange.report(value.get("usage"))
                    if value.get("done") is True and "usage" not in value:
                        exchange.report(value, ollama=True)
                    if observation.measure:
                        observation.reported_usage = self._usage(value.get("usage"))
                    return value
                last_error = self._http_error(response, response_content)
            except ProviderExecutionError:
                raise
            except (httpx.HTTPError, ValueError) as error:
                if self._cancellation.is_set():
                    raise self._cancelled_error() from error
                if timed_out.is_set() or (
                    deadline is not None and time.monotonic() >= deadline
                ):
                    raise ProviderExecutionError(
                        _GENERATION_TIMEOUT_CODE,
                        _GENERATION_TIMEOUT_MESSAGE,
                        retryable=True,
                    ) from error
                last_error = ProviderExecutionError(
                    "llm.provider_unreachable",
                    self._redact(str(error))[:500],
                    retryable=True,
                )
            except RuntimeError as error:
                if self._cancellation.is_set():
                    raise self._cancelled_error() from error
                if timed_out.is_set() or (
                    deadline is not None and time.monotonic() >= deadline
                ):
                    raise ProviderExecutionError(
                        _GENERATION_TIMEOUT_CODE,
                        _GENERATION_TIMEOUT_MESSAGE,
                        retryable=True,
                    ) from error
                raise
            finally:
                exchange.finish(sys.exception() or last_error)
                if physical_started is not None:
                    ended = observation.ended_ns if observation.ended_ns is not None else time.monotonic_ns()
                    if observation.measure:
                        observation.ended_ns = ended
                    elapsed = (ended - physical_started) // 1_000_000
                    observation.timings = ({"elapsed_ms": elapsed} if responses_stream is None
                                           else responses_stream.timings(physical_started, elapsed))
                completed.set()
                if interrupt_watcher is not None:
                    interrupt_watcher.join(timeout=0.5)
                observation.finish(sys.exception() or last_error)
            if last_error is None or not last_error.retryable:
                break
            if attempt + 1 < max_attempts:
                retry_delay = min(2.0, 0.25 * (2**attempt))
                if deadline is not None:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        raise ProviderExecutionError(
                            _GENERATION_TIMEOUT_CODE,
                            _GENERATION_TIMEOUT_MESSAGE,
                            retryable=True,
                        )
                    retry_delay = min(retry_delay, remaining)
                if self._cancellation.wait(retry_delay):
                    raise self._cancelled_error()
                if deadline is not None and time.monotonic() >= deadline:
                    raise ProviderExecutionError(
                        _GENERATION_TIMEOUT_CODE,
                        _GENERATION_TIMEOUT_MESSAGE,
                        retryable=True,
                    )
        assert last_error is not None
        raise last_error

    def _interactive_wire(self):
        observer = getattr(self, "_wire_observer", None)
        # The exact admitted current-runtime attempt installs this callback.
        # No JobRequest or renderer parameter can turn on the private path.
        return getattr(observer, "interactive", None)

    def _close_on_interrupt(
        self,
        completed: threading.Event,
        deadline: float | None,
        timed_out: threading.Event,
    ) -> None:
        while not completed.is_set():
            if self._cancellation.is_set():
                try:
                    self._client.close()
                except (httpx.HTTPError, RuntimeError):
                    pass
                return
            remaining = (
                max(0.0, deadline - time.monotonic()) if deadline is not None else 0.1
            )
            if deadline is not None and remaining == 0:
                timed_out.set()
                try:
                    self._client.close()
                except (httpx.HTTPError, RuntimeError):
                    pass
                return
            completed.wait(min(0.1, remaining))

    def _request_timeout(self, *, wait_for_output: bool, remaining_seconds: float | None = None) -> httpx.Timeout:
        bounded = self.runtime.request_timeout_seconds
        generation = self._generation_timeout_seconds
        if remaining_seconds is not None:
            remaining_seconds = max(0.001, remaining_seconds)
            bounded = min(bounded, remaining_seconds)
            generation = min(generation, remaining_seconds)
        return httpx.Timeout(
            connect=bounded,
            read=(generation if wait_for_output else bounded),
            write=bounded,
            pool=bounded,
        )

    @staticmethod
    def _cancelled_error() -> ProviderExecutionError:
        return ProviderExecutionError(
            "llm.request_cancelled",
            "the workbench request was cancelled",
        )

    def _http_error(
        self,
        response: httpx.Response,
        content: bytes | None = None,
    ) -> ProviderExecutionError:
        retryable = (
            response.status_code in {408, 409, 425, 429} or response.status_code >= 500
        )
        message = (
            response.text
            if content is None
            else content.decode("utf-8", errors="replace")
        )[:500]
        provider_error: object = None
        try:
            value = response.json() if content is None else json.loads(content)
            if isinstance(value, dict):
                error = value.get("error")
                if isinstance(error, dict):
                    provider_error = error
                    message = str(error.get("message") or message)
                elif error:
                    provider_error = error
                    message = str(error)
                message = str(value.get("message") or message)
        except ValueError:
            pass
        if os.environ.get("YICHEN_WORKBENCH_DEBUG"):
            print(
                f"[yichen-workbench] provider_request_failed "
                f"status={response.status_code} body={self._redact(message)!r}",
                file=sys.stderr,
            )
        context_length_unsupported = _is_context_length_rejection(
            provider_error,
            message=message,
            status_code=response.status_code,
        )
        return ProviderExecutionError(
            (
                _CONTEXT_LENGTH_UNSUPPORTED_CODE
                if context_length_unsupported
                else "llm.provider_request_failed"
            ),
            (
                _CONTEXT_LENGTH_UNSUPPORTED_MESSAGE
                if context_length_unsupported
                else self._redact(message)
            ),
            retryable=retryable,
            status_code=response.status_code,
        )

    def _url(self, path: str) -> str:
        if path.startswith(("https://", "http://")):
            return path
        return f"{self.channel.base_url.rstrip('/')}/{path.lstrip('/')}"

    def _redact(self, value: str) -> str:
        return (
            value.replace(self.channel.api_key, "[REDACTED]")
            if self.channel.api_key
            else value
        )

    @staticmethod
    def _chat_messages(
        value: Any,
        *,
        allow_tool_state: bool = False,
        asset_resolver: Callable[[str], dict[str, Any]] | None = None,
    ) -> list[dict[str, Any]]:
        if not isinstance(value, list) or not value:
            raise ProviderExecutionError("llm.request_invalid", "messages are required")
        messages: list[dict[str, Any]] = []
        allowed_roles = {"system", "user", "assistant"}
        if allow_tool_state:
            allowed_roles.add("tool")
        for item in value:
            if not isinstance(item, dict) or item.get("role") not in allowed_roles:
                raise ProviderExecutionError(
                    "llm.request_invalid", "message role is invalid"
                )
            if not allow_tool_state and {
                "function_call",
                "name",
                "tool_call_id",
                "tool_calls",
            } & set(item):
                raise ProviderExecutionError(
                    "llm.request_invalid",
                    "message tool state is reserved for the workbench",
                )
            if allow_tool_state and item.get("role") == "tool":
                tool_call_id = item.get("tool_call_id")
                content = item.get("content")
                if (
                    not isinstance(tool_call_id, str)
                    or not tool_call_id
                    or len(tool_call_id) > 128
                    or not isinstance(content, str)
                ):
                    raise ProviderExecutionError(
                        "llm.request_invalid", "internal tool result message is invalid"
                    )
                messages.append(
                    {
                        "role": "tool",
                        "tool_call_id": tool_call_id,
                        "content": content,
                    }
                )
                continue
            if allow_tool_state and "tool_calls" in item:
                tool_calls = item.get("tool_calls")
                if item.get("role") != "assistant" or not isinstance(tool_calls, list):
                    raise ProviderExecutionError(
                        "llm.request_invalid",
                        "internal assistant tool state is invalid",
                    )
                normalized_calls = [
                    ProviderClient._chat_tool_call(tool_call)
                    for tool_call in tool_calls
                ]
                content = item.get("content")
                if content is not None and not isinstance(content, str):
                    raise ProviderExecutionError(
                        "llm.request_invalid", "internal assistant content is invalid"
                    )
                messages.append(
                    {
                        "role": "assistant",
                        "content": content,
                        "tool_calls": normalized_calls,
                    }
                )
                continue
            content = item.get("content")
            if isinstance(content, str):
                normalized: Any = content
            elif isinstance(content, list):
                normalized_parts: list[dict[str, Any]] = []
                for part in content:
                    if not isinstance(part, dict):
                        raise ProviderExecutionError(
                            "llm.request_invalid", "message content is invalid"
                        )
                    part_type = part.get("type")
                    if part_type == "text" and isinstance(part.get("text"), str):
                        normalized_parts.append({"type": "text", "text": part["text"]})
                    elif part_type == "image_url" and isinstance(
                        part.get("image_url"), (str, dict)
                    ):
                        normalized_parts.append(dict(part))
                    elif part_type == "asset_ref" and isinstance(
                        part.get("asset_id"), str
                    ):
                        if asset_resolver is None:
                            raise ProviderExecutionError(
                                "llm.asset_manifest_missing",
                                "message asset_ref has no verified host binding",
                            )
                        normalized_parts.append(asset_resolver(part["asset_id"]))
                    else:
                        raise ProviderExecutionError(
                            "llm.request_invalid",
                            "workbench messages support text, image_url, and asset_ref parts",
                        )
                normalized = normalized_parts
            else:
                raise ProviderExecutionError(
                    "llm.request_invalid", "message content is required"
                )
            message = {"role": item["role"], "content": normalized}
            messages.append(message)
        return messages

    def _ollama_messages(self, value: Any) -> list[dict[str, Any]]:
        messages = self._chat_messages(
            value,
            asset_resolver=lambda asset_id: self._asset_message_part(
                asset_id,
                asset_format="chat_completions",
            ),
        )
        result: list[dict[str, Any]] = []
        for message in messages:
            content = message["content"]
            if isinstance(content, str):
                result.append(message)
                continue

            text_parts: list[str] = []
            images: list[str] = []
            for part in content:
                if part.get("type") == "text":
                    text_parts.append(part["text"])
                    continue
                if part.get("type") != "image_url":
                    raise ProviderExecutionError(
                        "llm.asset_input_unsupported",
                        "native Ollama chat supports only image asset inputs",
                    )
                image = part.get("image_url")
                data_uri = image.get("url") if isinstance(image, dict) else image
                if not isinstance(data_uri, str):
                    raise ProviderExecutionError(
                        "llm.asset_input_unsupported",
                        "native Ollama images must use base64 data URIs",
                    )
                header, separator, encoded = data_uri.partition(",")
                if (
                    separator != ","
                    or not header.startswith("data:image/")
                    or not header.endswith(";base64")
                    or not encoded
                ):
                    raise ProviderExecutionError(
                        "llm.asset_input_unsupported",
                        "native Ollama images must use base64 data URIs",
                    )
                images.append(encoded)

            normalized: dict[str, Any] = {
                "role": message["role"],
                "content": "\n".join(text_parts),
            }
            if images:
                normalized["images"] = images
            result.append(normalized)
        return result

    @staticmethod
    def _chat_tool_call(value: Any) -> dict[str, Any]:
        function = value.get("function") if isinstance(value, dict) else None
        if (
            not isinstance(value, dict)
            or value.get("type") != "function"
            or not isinstance(value.get("id"), str)
            or not value["id"]
            or len(value["id"]) > 128
            or not isinstance(function, dict)
            or not isinstance(function.get("name"), str)
            or not function["name"]
            or not isinstance(function.get("arguments"), str)
        ):
            raise ProviderExecutionError(
                "llm.request_invalid", "internal native tool call is invalid"
            )
        return {
            "id": value["id"],
            "type": "function",
            "function": {
                "name": function["name"],
                "arguments": function["arguments"],
            },
        }

    @staticmethod
    def _responses_input(
        value: Any,
        *,
        allow_tool_state: bool = False,
        preserve_assistant_phase: bool = False,
        protocol_material: dict | None = None,
        asset_resolver: Callable[[str], dict[str, Any]] | None = None,
    ) -> list[dict[str, Any]]:
        messages = ProviderClient._chat_messages(
            value,
            allow_tool_state=allow_tool_state,
            asset_resolver=asset_resolver,
        )
        result: list[dict[str, Any]] = []
        for index, message in enumerate(messages):
            if protocol_material is not None:
                from .v2.agent_runtime.provider_items import PRIVATE_ITEM_ID
                material = protocol_material.get(value[index].get(PRIVATE_ITEM_ID), {})
                result.extend(material.get("responses_reasoning", ()))
            if message["role"] == "tool":
                result.append(
                    {
                        "type": "function_call_output",
                        "call_id": message["tool_call_id"],
                        "output": message["content"],
                    }
                )
                continue
            content = message["content"]
            if content is not None:
                parts = (
                    [{"type": "input_text", "text": content}]
                    if isinstance(content, str)
                    else [ProviderClient._responses_part(part) for part in content]
                )
                phase = (value[index].get("phase") if preserve_assistant_phase and message["role"] == "assistant" else None)
                result.append({"role": message["role"], "content": parts,
                               **({"phase": phase} if phase in ("commentary", "final_answer") else {})})
            for tool_call in message.get("tool_calls", []):
                function = tool_call["function"]
                result.append(
                    {
                        "type": "function_call",
                        "call_id": tool_call["id"],
                        "name": function["name"],
                        "arguments": function["arguments"],
                    }
                )
        return result

    @staticmethod
    def _responses_tools(value: Any) -> list[dict[str, Any]]:
        if not isinstance(value, list) or not value:
            raise ProviderExecutionError(
                "llm.request_invalid", "internal native tools are invalid"
            )
        tools: list[dict[str, Any]] = []
        for item in value:
            function = item.get("function") if isinstance(item, dict) else None
            if (
                not isinstance(item, dict)
                or item.get("type") != "function"
                or not isinstance(function, dict)
                or not isinstance(function.get("name"), str)
                or not function["name"]
                or len(function["name"]) > 64
                or not isinstance(function.get("description"), str)
                or not isinstance(function.get("parameters"), dict)
            ):
                raise ProviderExecutionError(
                    "llm.request_invalid", "internal native tool schema is invalid"
                )
            tool = {
                "type": "function",
                "name": function["name"],
                "description": function["description"],
                "parameters": function["parameters"],
            }
            strict = function.get("strict", _MISSING)
            if strict is not _MISSING:
                if not isinstance(strict, bool):
                    raise ProviderExecutionError(
                        "llm.request_invalid",
                        "internal native tool strict mode is invalid",
                    )
                tool["strict"] = strict
            tools.append(tool)
        return tools

    @staticmethod
    def _responses_part(part: dict[str, Any]) -> dict[str, Any]:
        if part.get("type") == "text":
            return {"type": "input_text", "text": part.get("text", "")}
        if part.get("type") in {"input_image", "input_file"}:
            return part
        image = part.get("image_url")
        url = image.get("url") if isinstance(image, dict) else image
        return {"type": "input_image", "image_url": url}

    def _asset_message_part(
        self,
        asset_id: str,
        *,
        asset_format: str,
    ) -> dict[str, Any]:
        asset = self._resolved_assets.get(asset_id)
        if asset is None or self._asset_manager is None:
            raise ProviderExecutionError(
                "llm.asset_manifest_missing",
                "message asset_ref has no verified host binding",
            )
        maximum_bytes = self.channel.options.get(
            "max_inline_asset_bytes",
            20 * 1_048_576,
        )
        if (
            isinstance(maximum_bytes, bool)
            or not isinstance(maximum_bytes, int)
            or not 1 <= maximum_bytes <= 64 * 1_048_576
        ):
            raise ProviderExecutionError(
                "llm.channel_invalid",
                "max_inline_asset_bytes is invalid",
            )
        try:
            data_uri = self._asset_manager.data_uri(
                asset,
                maximum_bytes=maximum_bytes,
            )
        except AssetResolutionError as error:
            raise ProviderExecutionError(error.code, error.message) from error
        if asset_format == "responses":
            if asset.kind is AssetKind.IMAGE:
                return {"type": "input_image", "image_url": data_uri}
            return {
                "type": "input_file",
                "filename": asset.display_name,
                "file_data": data_uri,
            }
        if asset.kind is AssetKind.IMAGE:
            return {"type": "image_url", "image_url": {"url": data_uri}}
        if asset.kind is AssetKind.AUDIO:
            audio_format = {
                "audio/wav": "wav",
                "audio/mpeg": "mp3",
                "audio/mp3": "mp3",
            }.get(asset.mime_type)
            if audio_format is None:
                raise ProviderExecutionError(
                    "llm.asset_input_unsupported",
                    "chat-completions audio supports WAV or MP3 assets",
                )
            return {
                "type": "input_audio",
                "input_audio": {
                    "data": data_uri.split(",", 1)[1],
                    "format": audio_format,
                },
            }
        if asset.kind is AssetKind.VIDEO:
            return {"type": "video_url", "video_url": {"url": data_uri}}
        return {
            "type": "file",
            "file": {
                "filename": asset.display_name,
                "file_data": data_uri,
            },
        }

    @staticmethod
    def _responses_format(value: Any) -> dict[str, Any]:
        if isinstance(value, dict):
            return value
        if value in {"json", "json_object"}:
            return {"type": "json_object"}
        return {"type": str(value)}

    @staticmethod
    def _content_text(value: Any) -> str:
        if isinstance(value, str):
            return value
        if isinstance(value, list):
            return "".join(
                str(item.get("text") or "") for item in value if isinstance(item, dict)
            )
        return ""

    @staticmethod
    def _usage(value: Any) -> dict[str, Any] | None:
        if not isinstance(value, dict):
            return None
        input_tokens = value.get("input_tokens", value.get("prompt_tokens"))
        output_tokens = value.get("output_tokens", value.get("completion_tokens"))
        return {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "total_tokens": value.get(
                "total_tokens",
                ProviderClient._sum_tokens(input_tokens, output_tokens),
            ),
            "provider_usage": value,
        }

    @staticmethod
    def _sum_tokens(left: Any, right: Any) -> int | None:
        return (
            left + right if isinstance(left, int) and isinstance(right, int) else None
        )

    @staticmethod
    def _append_source(
        value: Any,
        output: list[dict[str, str]],
        seen: set[str],
    ) -> None:
        if not isinstance(value, dict):
            return
        url = value.get("url")
        if not isinstance(url, str) or not url or url in seen:
            return
        title = value.get("title")
        output.append({"url": url, "title": title if isinstance(title, str) else ""})
        seen.add(url)

    @staticmethod
    def _native_search_observation(
        provider: str,
        sources: Any,
        *,
        evidence: bool,
        empty_is_success: bool = False,
    ) -> dict[str, Any]:
        normalized = (
            [
                {"url": item["url"], "title": item.get("title", "")}
                for item in sources
                if isinstance(item, dict)
                and isinstance(item.get("url"), str)
                and item["url"]
            ]
            if isinstance(sources, list)
            else []
        )
        return {
            "status": (
                "succeeded"
                if evidence and (normalized or empty_is_success)
                else "no_results"
            ),
            "provider": provider,
            "sources": normalized,
            "result_count": len(normalized),
        }

    @classmethod
    def _glm_web_search_sources(
        cls,
        response: dict[str, Any],
        choice: dict[str, Any],
        message: dict[str, Any],
    ) -> tuple[bool, list[dict[str, str]]]:
        evidence = False
        candidates: list[Any] = []
        for container in (message, choice, response):
            if "web_search" not in container:
                continue
            evidence = True
            cls._collect_glm_search_candidates(container.get("web_search"), candidates)
        sources: list[dict[str, str]] = []
        seen: set[str] = set()
        for candidate in candidates:
            if not isinstance(candidate, dict):
                continue
            source = dict(candidate)
            if "url" not in source and isinstance(source.get("link"), str):
                source["url"] = source["link"]
            cls._append_source(source, sources, seen)
        return evidence, sources

    @classmethod
    def _collect_glm_search_candidates(
        cls,
        value: Any,
        output: list[Any],
    ) -> None:
        if isinstance(value, list):
            for item in value:
                if isinstance(item, dict) and isinstance(
                    item.get("url", item.get("link")), str
                ):
                    output.append(item)
                elif isinstance(item, (dict, list)):
                    cls._collect_glm_search_candidates(item, output)
            return
        if not isinstance(value, dict):
            return
        if isinstance(value.get("url", value.get("link")), str):
            output.append(value)
        for key in ("search_result", "search_results", "results", "sources"):
            nested = value.get(key)
            if isinstance(nested, (dict, list)):
                cls._collect_glm_search_candidates(nested, output)

    @classmethod
    def _append_qwen_sources(
        cls,
        response: dict[str, Any],
        choice: dict[str, Any],
        message: dict[str, Any],
        output: dict[str, Any],
    ) -> None:
        search_info = (
            message.get("search_info")
            or choice.get("search_info")
            or response.get("search_info")
        )
        sources: list[dict[str, str]] = []
        seen: set[str] = set()
        candidates: list[Any] = []
        if isinstance(search_info, dict):
            for key in ("search_results", "search_result", "results", "sources"):
                value = search_info.get(key)
                if isinstance(value, list):
                    candidates.extend(value)
        for container in (message, choice, response):
            value = container.get("citations")
            if isinstance(value, list):
                candidates.extend(value)
        for candidate in candidates:
            cls._append_source(candidate, sources, seen)
        if sources:
            output["web_sources"] = sources


def merged_provider_parameters(
    model: ModelSpec,
    request: JobRequest,
) -> dict[str, Any]:
    """Merge parameters without inventing an output limit for CHAT requests."""

    parameters = dict(model.default_parameters)
    control_keys = {
        "continuation",
        "features",
        INTERNAL_AGENT_DEADLINE_KEY,
        INTERNAL_RUN_STAGE_KEY,
        "provider_options",
        "timeout_ms",
        "tool_budget",
    }
    for key, value in request.parameters.items():
        if key not in control_keys and value is None:
            parameters.pop(key, None)
    direct = {
        key: value
        for key, value in request.parameters.items()
        if key not in control_keys and value is not None
    }
    parameters.update(direct)
    options = request.parameters.get("provider_options", {})
    if not isinstance(options, dict):
        raise ProviderExecutionError(
            "llm.request_invalid", "provider_options must be an object"
        )
    parameters.update(options)
    parameters.pop("timeout_ms", None)
    for key in _PROVIDER_USAGE_PARAMETER_KEYS:
        parameters.pop(key, None)
    stream = parameters.pop("stream", False)
    if stream is not False:
        raise ProviderExecutionError(
            "llm.streaming_not_supported",
            "the workbench currently accepts non-streaming requests only",
        )
    if request.operation is Operation.CHAT:
        for key in _OUTPUT_TOKEN_PARAMETER_KEYS:
            parameters.pop(key, None)
    return parameters


def _ollama_response_format(response_format: Any) -> Any:
    if isinstance(response_format, str):
        return "json" if response_format in {"json", "json_object"} else response_format
    if not isinstance(response_format, dict):
        return response_format
    response_type = response_format.get("type")
    if response_type == "json_object":
        return "json"
    if response_type == "json_schema":
        json_schema = response_format.get("json_schema")
        if not isinstance(json_schema, dict) or not isinstance(
            json_schema.get("schema"), dict
        ):
            raise ProviderExecutionError(
                "llm.request_invalid",
                "Ollama json_schema response_format must contain json_schema.schema",
            )
        return dict(json_schema["schema"])
    return dict(response_format)


def _request_generation_timeout_seconds(
    request: JobRequest,
    default_seconds: float,
) -> float:
    value = request.parameters.get("timeout_ms")
    if value is None:
        return default_seconds
    maximum_timeout_ms = MAX_AGENT_SESSION_TIMEOUT_SECONDS * 1_000
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ProviderExecutionError(
            "llm.request_invalid",
            f"timeout_ms must be a number from 5000 through {maximum_timeout_ms}",
        )
    timeout_ms = float(value)
    if (
        not math.isfinite(timeout_ms)
        or timeout_ms < 5_000
        or timeout_ms > maximum_timeout_ms
    ):
        raise ProviderExecutionError(
            "llm.request_invalid",
            f"timeout_ms must be a number from 5000 through {maximum_timeout_ms}",
        )
    return timeout_ms / 1_000.0


def _is_context_length_rejection(
    provider_error: object,
    *,
    message: str,
    status_code: int,
) -> bool:
    """Recognize an explicit provider length rejection without route metadata."""

    # Ollama may report a native stream error inside an otherwise successful
    # HTTP 200 response.
    if status_code not in {200, 400, 413, 422}:
        return False
    identifiers: list[str] = []
    if isinstance(provider_error, dict):
        for key in ("code", "type", "param"):
            value = provider_error.get(key)
            if isinstance(value, str):
                identifiers.append(value.casefold().replace("-", "_"))
    elif isinstance(provider_error, str):
        identifiers.append(provider_error.casefold().replace("-", "_"))
    explicit_markers = (
        "context_length",
        "context_window",
        "input_length",
        "input_too_long",
        "prompt_too_long",
        "too_many_tokens",
        "tokens_too_long",
    )
    if any(marker in value for value in identifiers for marker in explicit_markers):
        return True
    normalized = " ".join(message.casefold().replace("_", " ").split())
    exceeds = any(marker in normalized for marker in ("exceed", "too long", "too many"))
    return exceeds and (
        "context length" in normalized
        or "context window" in normalized
        or "input token" in normalized
        or "prompt token" in normalized
    )


def _is_loopback_url(value: str) -> bool:
    hostname = urlsplit(value).hostname
    if hostname is None:
        return False
    if hostname.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(hostname).is_loopback
    except ValueError:
        return False
