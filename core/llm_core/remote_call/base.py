from __future__ import annotations

import json
import os
from abc import ABC, abstractmethod
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any, Callable, Iterable

from ..artifacts import ArtifactManager
from ..contracts import (
    ChannelConfig,
    ChatMessage,
    ErrorInfo,
    LLMRequest,
    MediaAsset,
    Operation,
    RuntimeConfig,
    UsageInfo,
)


_PRIVATE_INVOCATION = ContextVar("furnace_private_invocation", default=False)
_APPROVAL_REVIEW = ContextVar("furnace_approval_review", default=False)
_DESIGN_PREVIEW_TOOLS: ContextVar[frozenset[str]] = ContextVar("furnace_design_preview_tools", default=frozenset())
_NATIVE_CHAT_STREAM = ContextVar("beichen_native_chat_stream", default=False)
_TOOL_CONTINUATION: ContextVar[DeepSeekToolContinuation | None] = ContextVar("run_tool_continuation", default=None)

if TYPE_CHECKING:
    from .providers.deepseek.continuation import DeepSeekToolContinuation


@contextmanager
def private_model_invocation(private: bool, *, approval_review: bool = False, design_preview_tools: frozenset[str] = frozenset()):
    token = _PRIVATE_INVOCATION.set(private)
    review_token = _APPROVAL_REVIEW.set(private and approval_review)
    preview_token = _DESIGN_PREVIEW_TOOLS.set(design_preview_tools if private and not approval_review else frozenset())
    try:
        yield
    finally:
        _DESIGN_PREVIEW_TOOLS.reset(preview_token)
        _APPROVAL_REVIEW.reset(review_token)
        _PRIVATE_INVOCATION.reset(token)


def is_private_model_invocation() -> bool:
    return _PRIVATE_INVOCATION.get()


def private_design_preview_tools() -> frozenset[str]:
    return _DESIGN_PREVIEW_TOOLS.get()


@contextmanager
def own_native_chat_stream(enabled: bool):
    token = _NATIVE_CHAT_STREAM.set(enabled)
    try:
        yield
    finally:
        _NATIVE_CHAT_STREAM.reset(token)


def is_native_chat_stream() -> bool:
    return _NATIVE_CHAT_STREAM.get()


def uses_assembled_chat_stream() -> bool:
    return is_private_model_invocation() or is_native_chat_stream()


def chat_model_defaults(defaults: dict[str, Any]) -> dict[str, Any]:
    # An approval's fixed prompt, output mode and lack of tools/history must
    # survive the adapter's ordinary merge of provider-specific defaults.
    return {} if _APPROVAL_REVIEW.get() else defaults


@contextmanager
def own_tool_continuation(continuation: DeepSeekToolContinuation | None):
    token = _TOOL_CONTINUATION.set(continuation)
    try:
        yield
    finally:
        _TOOL_CONTINUATION.reset(token)


def current_tool_continuation() -> DeepSeekToolContinuation | None:
    return _TOOL_CONTINUATION.get()


@dataclass(slots=True)
class ProviderEvent:
    kind: str
    data: dict[str, Any] = field(default_factory=dict)
    artifacts: list[MediaAsset] = field(default_factory=list)
    usage: UsageInfo | None = None


@dataclass(slots=True)
class ProviderResult:
    data: dict[str, Any] = field(default_factory=dict)
    artifacts: list[MediaAsset] = field(default_factory=list)
    usage: UsageInfo | None = None


class ProviderError(RuntimeError):
    def __init__(
        self,
        error: ErrorInfo,
        *,
        status_code: int | None = None,
        retry_after: float | None = None,
    ) -> None:
        super().__init__(error.message)
        self.error = error
        self.status_code = status_code
        self.retry_after = retry_after


class ProviderAdapter(ABC):
    provider_id: str
    operations: frozenset[Operation] | None = None
    streams_tools = False

    def __init__(
        self,
        channel: ChannelConfig,
        runtime: RuntimeConfig,
        artifacts: ArtifactManager,
    ) -> None:
        self.channel = channel
        self.runtime = runtime
        self.artifacts = artifacts

    @abstractmethod
    def execute(
        self,
        request: LLMRequest,
        progress: Callable[[ProviderEvent], None] | None = None,
        resume_state: dict[str, Any] | None = None,
    ) -> ProviderResult:
        raise NotImplementedError

    def stream(self, request: LLMRequest) -> Iterable[ProviderEvent]:
        raise ProviderError(
            ErrorInfo(
                code="MSG-002",
                module="MSG",
                message=f"{self.provider_id} adapter does not support streaming",
            )
        )

    @abstractmethod
    def reconnect(self) -> None:
        raise NotImplementedError

    @abstractmethod
    def close(self) -> None:
        raise NotImplementedError

    def health(self) -> dict[str, Any]:
        if self.channel.auth_kind == "none":
            return {
                "provider_id": self.provider_id,
                "channel_id": self.channel.channel_id,
                "status": "ready",
            }
        try:
            credential = self._credential_value(required=False)
        except ProviderError as exc:
            return {
                "provider_id": self.provider_id,
                "channel_id": self.channel.channel_id,
                "status": "unconfigured",
                "error": exc.error.message,
            }
        if credential is None:
            return {
                "provider_id": self.provider_id,
                "channel_id": self.channel.channel_id,
                "status": "unconfigured",
            }
        return {
            "provider_id": self.provider_id,
            "channel_id": self.channel.channel_id,
            "status": "ready",
        }

    def supports(self, operation: Operation) -> bool:
        return ((self.operations is None or operation in self.operations)
                and any(operation in model.operations for model in self.channel.models))

    def _require_api_key(
        self,
        *,
        repeated_prefixes: tuple[str, ...] = (),
    ) -> None:
        self._credential_value(required=True, repeated_prefixes=repeated_prefixes)

    def _credential_value(
        self,
        *,
        required: bool,
        repeated_prefixes: tuple[str, ...] = (),
    ) -> str | None:
        value = self.channel.api_key
        if not value and self.channel.credential_ref:
            scheme, separator, location = self.channel.credential_ref.partition(":")
            if separator != ":" or not location:
                raise self._credential_error("credential_ref must use scheme:location")
            if scheme != "env":
                raise self._credential_error(
                    f"unsupported credential_ref scheme: {scheme}"
                )
            value = os.environ.get(location, "")
        if not value:
            if not required:
                return None
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-001",
                    module="REMOTE",
                    message=(
                        f"channel {self.channel.channel_id} credential is not available"
                    ),
                )
            )
        if value != value.strip() or any(character.isspace() for character in value):
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-001",
                    module="REMOTE",
                    message=(
                        f"channel {self.channel.channel_id} credential contains whitespace"
                    ),
                )
            )
        if any(value.count(prefix) > 1 for prefix in repeated_prefixes):
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-001",
                    module="REMOTE",
                    message=(
                        f"channel {self.channel.channel_id} credential appears to "
                        "contain multiple concatenated values"
                    ),
                )
            )
        return value

    def _bearer_headers(
        self,
        *,
        required: bool = True,
        include_json_content_type: bool = False,
    ) -> dict[str, str]:
        headers = dict(self.channel.headers)
        value = self._credential_value(required=required)
        if value:
            headers["Authorization"] = f"Bearer {value}"
        if include_json_content_type:
            headers["Content-Type"] = "application/json"
        return headers

    def _bearer_authorization_headers(
        self,
        *,
        repeated_prefixes: tuple[str, ...] = (),
    ) -> dict[str, str]:
        value = self._credential_value(
            required=True,
            repeated_prefixes=repeated_prefixes,
        )
        assert value is not None
        return {"Authorization": f"Bearer {value}"}

    def _credential_error(self, message: str) -> ProviderError:
        return ProviderError(
            ErrorInfo(
                code="REMOTE-001",
                module="REMOTE",
                message=f"channel {self.channel.channel_id}: {message}",
            )
        )


def parse_tool_arguments(value: Any, *, provider_id: str, finish_reason: str | None = None) -> dict[str, Any]:
    if isinstance(value, dict):
        return value
    private = is_private_model_invocation()
    diagnostic = {"diagnostic_response_stage": "chat_tool_arguments"} if private else {}
    if private and isinstance(value, str):
        diagnostic["diagnostic_argument_chars"] = len(value)
    if private and finish_reason in ("length", "tool_calls", "stop", "content_filter", "insufficient_system_resource"):
        diagnostic["diagnostic_provider_finish_reason"] = finish_reason
    if isinstance(value, str):
        try:
            parsed = json.loads(value, object_pairs_hook=_unique_fields, parse_constant=_invalid_number)
        except (ValueError, RecursionError) as exc:
            if private:
                if isinstance(exc, json.JSONDecodeError):
                    failure = {
                        "Unterminated string starting at": "unterminated_string",
                        "Extra data": "trailing_data",
                        "Expecting property name enclosed in double quotes": "invalid_property",
                        "Expecting ':' delimiter": "expected_separator",
                        "Expecting ',' delimiter": "expected_separator",
                    }.get(exc.msg, "invalid_json")
                    if exc.msg.startswith("Invalid \\"):
                        failure = "invalid_escape"
                    elif exc.msg.startswith("Invalid control character"):
                        failure = "unescaped_control"
                    elif exc.msg == "Expecting value" and exc.pos == len(value):
                        failure = "missing_value"
                elif isinstance(exc, _InvalidArgumentJSON):
                    failure = exc.kind
                else:
                    failure = "nesting_limit" if isinstance(exc, RecursionError) else "invalid_json"
                diagnostic["diagnostic_argument_failure"] = failure
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message=f"{provider_id} returned invalid tool arguments",
                    details={"position": getattr(exc, "pos", None), **diagnostic},
                )
            ) from exc
        if isinstance(parsed, dict):
            return parsed
    if private:
        diagnostic["diagnostic_argument_failure"] = "not_object"
    raise ProviderError(
        ErrorInfo(
            code="REMOTE-006",
            module="REMOTE",
            message=f"{provider_id} tool arguments must be a JSON object",
            details=diagnostic,
        )
    )


class _InvalidArgumentJSON(ValueError):
    def __init__(self, kind: str, message: str) -> None:
        super().__init__(message)
        self.kind = kind


def _unique_fields(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise _InvalidArgumentJSON("duplicate_key", "duplicate tool argument field")
        result[key] = value
    return result


def _invalid_number(_: str):
    raise _InvalidArgumentJSON("nonfinite_number", "nonfinite tool argument")


def tool_message_text(message: ChatMessage) -> str:
    return "".join(part.text or "" for part in message.content)


def dynamic_http_timeout_seconds(
    request: Any,
    default_seconds: float,
    *,
    hard_ceiling: bool = False,
    fixed_budget: bool = False,
) -> float:
    """Estimate a per-invocation HTTP timeout from request size and output budget.

    Existing callers keep the historical expandable timeout. Runtimes with a
    strict outer budget can opt in to treating ``default_seconds`` as a hard
    ceiling.
    """
    if fixed_budget:
        return min(1800.0, float(default_seconds))
    parameters = getattr(request, "parameters", None)
    max_tokens = 4096
    if isinstance(parameters, dict):
        raw = parameters.get("max_tokens") or parameters.get("max_output_tokens")
        if isinstance(raw, int) and raw > 0:
            max_tokens = raw
    elif parameters is not None:
        raw = getattr(parameters, "max_tokens", None) or getattr(
            parameters, "max_output_tokens", None
        )
        if isinstance(raw, int) and raw > 0:
            max_tokens = raw
    prompt_chars = 0
    input_value = getattr(request, "input", None)
    messages = getattr(input_value, "messages", None)
    if isinstance(messages, list):
        for message in messages:
            content = getattr(message, "content", None)
            if isinstance(content, list):
                for part in content:
                    text = getattr(part, "text", None)
                    if isinstance(text, str):
                        prompt_chars += len(text)
            elif isinstance(content, str):
                prompt_chars += len(content)
    estimate = 120.0 + prompt_chars / 500.0 + max_tokens / 20.0
    if hard_ceiling:
        return min(1800.0, float(default_seconds), estimate)
    return min(1800.0, max(float(default_seconds), estimate))
