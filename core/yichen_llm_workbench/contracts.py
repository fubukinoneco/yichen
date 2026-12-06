from __future__ import annotations

import ipaddress
import json
import re
import time
import warnings
from enum import StrEnum
from typing import Any, Literal
from urllib.parse import urlparse

from pydantic import BaseModel, ConfigDict, Field, ValidationInfo, model_validator
from pydantic_core import PydanticCustomError


IDENTIFIER_PATTERN = r"^[\x21-\x7e]+$"
DEFINITION_FINGERPRINT_PATTERN = r"^[0-9a-f]{64}$"
CONTROLLED_CAPABILITIES = frozenset(
    {
        "audio_input",
        "cpu",
        "file_input",
        "local",
        "reasoning",
        "resource_classification",
        "resource_stage2_indexing",
        "resource_stage3_knowledge",
        "streaming",
        "structured_output",
        "tool_calling",
        "video_input",
        "vision_input",
        "web_search",
    }
)
MAX_REQUIRED_CAPABILITIES = len(CONTROLLED_CAPABILITIES)
SUPPORTED_WORKBENCH_FEATURES = frozenset({"thinking", "web_search"})
MAX_ROUTE_CATALOG_ENTRIES = 4_096
MAX_ROUTE_CATALOG_BYTES = 1_048_576
MAX_ASSET_BINDINGS = 16
MAX_IMAGE_ASSET_BYTES = 20 * 1_048_576
MAX_FILE_ASSET_BYTES = 64 * 1_048_576
MAX_AUDIO_ASSET_BYTES = 128 * 1_048_576
MAX_VIDEO_ASSET_BYTES = 512 * 1_048_576
MAX_TOTAL_INPUT_ASSET_BYTES = 512 * 1_048_576
MAX_OUTPUT_ARTIFACTS = 8
MAX_TOTAL_OUTPUT_ARTIFACT_BYTES = 1_024 * 1_048_576
RESOLVED_ASSET_BINDINGS_KEY = "_resolved_asset_bindings"
RESOLVED_ARTIFACTS_KEY = "_resolved_artifacts"
MAX_WORKBENCH_BASE_PROMPT_CHARS = 16_384
DEFAULT_WORKBENCH_TOOL_CALL_LIMIT = 64
MAX_WORKBENCH_TOOL_CALL_LIMIT = 64
MAX_PACKAGE_TOOL_CALLS = 256
DEFAULT_AGENT_SESSION_TIMEOUT_SECONDS = 300
MAX_AGENT_SESSION_TIMEOUT_SECONDS = 7_200
DEFAULT_MAX_PROTOCOL_CORRECTIONS = 3
MAX_PROTOCOL_CORRECTIONS = 8
MAX_STAGE_ATTEMPTS = 3
LEGACY_DEFAULT_WORKBENCH_BASE_PROMPTS = frozenset(
    {
        (
            "You are the YiChen LLM Workbench execution engine. Complete only the "
            "current task using the supplied context and registered tools. Be concise, "
            "evidence-based, and explicit about uncertainty. Do not invent tool results, "
            "hidden context, files, skills, agents, or actions."
        )
    }
)
DEFAULT_WORKBENCH_BASE_PROMPT = (
    "Use the supplied context and registered tools to complete the current task "
    "autonomously. Verify evidence when required, state material uncertainty, and "
    "never invent context, tool results, sources, files, or actions."
)
LOCAL_LLAMA_ADAPTER = "llama_cpp"
SYSTEM_LOCAL_CHANNEL_ID = "yichen_local"
SYSTEM_LOCAL_CHANNEL_PREFIX = f"{SYSTEM_LOCAL_CHANNEL_ID}_builtin"
SYSTEM_LOCAL_PROVIDER_ID = "yichen_local"
SYSTEM_LOCAL_BASE_URL = "local://llama.cpp"
SUPPORTED_ADAPTERS = frozenset(
    {"ollama", "openai", "deepseek", "qwen", "glm", "volcengine", LOCAL_LLAMA_ADAPTER}
)
DEFAULT_ADAPTERS = frozenset(
    {"ollama", "openai", "deepseek", "qwen", "glm", "volcengine", LOCAL_LLAMA_ADAPTER}
)
BEARER_REQUIRED_ADAPTERS = frozenset(
    {"openai", "deepseek", "qwen", "glm", "volcengine"}
)
OPENAI_API_VARIANTS = frozenset({"openai_chat_completions", "responses"})
OPENAI_BASE_URL = "https://api.openai.com/v1"
QWEN_OPENAI_BASE_URL = "https://dashscope.aliyuncs.com/compatible-mode/v1"
GLM_OPENAI_BASE_URL = "https://open.bigmodel.cn/api/paas/v4"
VOLCENGINE_ONLINE_OPENAI_BASE_URL = "https://ark.cn-beijing.volces.com/api/v3"
VOLCENGINE_CODING_OPENAI_BASE_URL = "https://ark.cn-beijing.volces.com/api/coding/v3"
WORKBENCH_MODEL_ROLES = frozenset(
    {
        "chat",
        "vision",
        "embedding",
        "rerank",
        "image_generation",
        "video_generation",
        "speech_to_text",
        "text_to_speech",
    }
)
WORKBENCH_ROLE_OPERATIONS = {
    "chat": "chat",
    "vision": "chat",
    "embedding": "embedding",
    "rerank": "rerank",
    "image_generation": "image_generation",
    "video_generation": "video_generation",
    "speech_to_text": "speech_to_text",
    "text_to_speech": "text_to_speech",
}
WORKBENCH_CHANNEL_ROLES = frozenset(WORKBENCH_MODEL_ROLES)
RESERVED_HEADERS = frozenset(
    {
        "authorization",
        "api-key",
        "content-length",
        "host",
        "proxy-authorization",
        "transfer-encoding",
        "x-api-key",
    }
)
SECRET_KEY_PARTS = frozenset(
    {
        "authorization",
        "credential",
        "key",
        "password",
        "secret",
        "token",
    }
)
INTERNAL_NATIVE_TOOL_STATE_KEY = "_workbench_native_tool_state"
INTERNAL_NATIVE_WEB_SEARCH_KEY = "_workbench_native_web_search"
INTERNAL_RUN_STAGE_KEY = "_workbench_run_stage"
INTERNAL_AGENT_DEADLINE_KEY = "_workbench_agent_deadline_unix_ms"
WORKBENCH_RESERVED_CONTROL_MARKERS = frozenset(
    {
        "WORKBENCH_PROTOCOL_CORRECTION",
        "WORKBENCH_TOOL_RESULT",
        "yichen-workbench-fixed-tools.v2",
        "yichen-workbench-dynamic-tools.v3",
    }
)
WORKBENCH_CALLER_TOOL_KEYS = frozenset(
    {
        INTERNAL_NATIVE_WEB_SEARCH_KEY,
        INTERNAL_NATIVE_TOOL_STATE_KEY,
        "allowed_tools",
        "enabled_tools",
        "function_call",
        "functions",
        "tool_calls",
        "tool_call_id",
        "tool_definitions",
        "tool_prompt",
        "tool_protocol",
        "tool_registry",
        "parallel_tool_calls",
        "tool_choice",
        "tools",
    }
)
MODEL_RESERVED_KEYS = (
    frozenset(
        {
            INTERNAL_AGENT_DEADLINE_KEY,
            INTERNAL_RUN_STAGE_KEY,
            "documents",
            "enable_search",
            "input",
            "messages",
            "model",
            "prompt",
            "query",
            "search_options",
            "stream",
            "web_search_options",
        }
    )
    | WORKBENCH_CALLER_TOOL_KEYS
)
MODEL_DEFAULT_OPERATIONAL_KEYS = frozenset(
    {
        "agent_session_timeout_seconds",
        "completed_job_ttl_seconds",
        "continuation",
        "default_tool_call_limit",
        "features",
        "generation_read_timeout_seconds",
        "max_active_jobs",
        "max_attempts",
        "max_concurrent",
        "max_protocol_corrections",
        "max_result_bytes",
        "max_retries",
        "planner_max_attempts",
        "provider_options",
        "provider_turn_timeout_seconds",
        "queue_capacity",
        "request_timeout_seconds",
        "retries",
        "reviewer_max_attempts",
        "timeout_ms",
        "tool_budget",
        "worker_max_attempts",
        "worker_threads",
    }
)
WORKBENCH_CALLER_SCHEDULING_KEYS = MODEL_DEFAULT_OPERATIONAL_KEYS - {
    "continuation",
    "features",
    "provider_options",
    "tool_budget",
}
PROVIDER_RESERVED_KEYS = (
    MODEL_RESERVED_KEYS
    | WORKBENCH_CALLER_SCHEDULING_KEYS
    | {
        "max_tokens",
        "max_output_tokens",
        "response_format",
        "temperature",
        "top_p",
    }
)


class Operation(StrEnum):
    CHAT = "chat"
    IMAGE_UNDERSTANDING = "image_understanding"
    EMBEDDING = "embedding"
    RERANK = "rerank"
    IMAGE_GENERATION = "image_generation"
    VIDEO_GENERATION = "video_generation"
    SPEECH_TO_TEXT = "speech_to_text"
    TEXT_TO_SPEECH = "text_to_speech"


class AssetKind(StrEnum):
    IMAGE = "image"
    AUDIO = "audio"
    VIDEO = "video"
    FILE = "file"

    @property
    def required_capability(self) -> str:
        return {
            AssetKind.IMAGE: "vision_input",
            AssetKind.AUDIO: "audio_input",
            AssetKind.VIDEO: "video_input",
            AssetKind.FILE: "file_input",
        }[self]

    @property
    def maximum_bytes(self) -> int:
        return {
            AssetKind.IMAGE: MAX_IMAGE_ASSET_BYTES,
            AssetKind.AUDIO: MAX_AUDIO_ASSET_BYTES,
            AssetKind.VIDEO: MAX_VIDEO_ASSET_BYTES,
            AssetKind.FILE: MAX_FILE_ASSET_BYTES,
        }[self]


class AssetHandle(BaseModel):
    model_config = ConfigDict(extra="forbid")

    handle_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    kind: AssetKind
    mime_type: str = Field(min_length=3, max_length=127)
    display_name: str = Field(min_length=1, max_length=256)
    size_bytes: int = Field(gt=0)
    sha256: str = Field(min_length=64, max_length=64, pattern=r"^[0-9a-f]{64}$")
    expires_at_unix_ms: int = Field(gt=0)

    @model_validator(mode="after")
    def validate_metadata(self) -> "AssetHandle":
        _validate_asset_metadata(
            self.kind,
            self.mime_type,
            self.display_name,
            self.size_bytes,
        )
        return self


class AssetBinding(BaseModel):
    model_config = ConfigDict(extra="forbid")

    asset_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    handle: AssetHandle


class AssetReferencePart(BaseModel):
    model_config = ConfigDict(extra="forbid")

    type: Literal["asset_ref"]
    asset_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)


class ResolvedAssetBinding(BaseModel):
    """Trusted sidecar-only manifest entry; never serialized to public poll data."""

    model_config = ConfigDict(extra="forbid")

    asset_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    handle_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    kind: AssetKind
    mime_type: str = Field(min_length=3, max_length=127)
    display_name: str = Field(min_length=1, max_length=256)
    size_bytes: int = Field(gt=0)
    sha256: str = Field(min_length=64, max_length=64, pattern=r"^[0-9a-f]{64}$")
    sandbox_path: str = Field(min_length=1, max_length=32_768)

    @model_validator(mode="after")
    def validate_metadata(self) -> "ResolvedAssetBinding":
        _validate_asset_metadata(
            self.kind,
            self.mime_type,
            self.display_name,
            self.size_bytes,
        )
        if "\x00" in self.sandbox_path:
            raise ValueError("resolved asset path is invalid")
        return self


class ResolvedOutputArtifact(BaseModel):
    """Private sidecar-to-host artifact descriptor."""

    model_config = ConfigDict(extra="forbid")

    asset_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    kind: AssetKind
    mime_type: str = Field(min_length=3, max_length=127)
    display_name: str = Field(min_length=1, max_length=256)
    size_bytes: int = Field(gt=0)
    sha256: str = Field(min_length=64, max_length=64, pattern=r"^[0-9a-f]{64}$")
    sandbox_path: str = Field(min_length=1, max_length=32_768)

    @model_validator(mode="after")
    def validate_metadata(self) -> "ResolvedOutputArtifact":
        _validate_asset_metadata(
            self.kind,
            self.mime_type,
            self.display_name,
            self.size_bytes,
        )
        if "\x00" in self.sandbox_path:
            raise ValueError("resolved artifact path is invalid")
        return self


class WebSearchBackend(StrEnum):
    LOCAL_NO_API = "local_no_api"
    DEEPSEEK_API = "deepseek_api"


class WebSearchProvider(StrEnum):
    SO360_HTML = "so360_html"
    DEEPSEEK_API = "deepseek_api"


RETIRED_WEB_SEARCH_BACKENDS = frozenset(
    {"brave_api", "baidu_html", "bing_rss", "duckduckgo_html", "duckduckgo_lightweight"}
)
WEB_SEARCH_RETIREMENT_NOTICE = (
    "Retired web search backend was reset to 360; its credential was not reused."
)


class WebSearchSafeSearch(StrEnum):
    OFF = "off"
    MODERATE = "moderate"
    STRICT = "strict"


class WebSearchTimeRange(StrEnum):
    DAY = "day"
    WEEK = "week"
    MONTH = "month"
    YEAR = "year"


def _normalized_key(value: object) -> str:
    if not isinstance(value, str):
        return ""
    snake = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", value)
    return re.sub(r"[^a-z0-9]+", "_", snake.lower()).strip("_")


def _looks_secret(value: object) -> bool:
    if isinstance(value, dict):
        for key, item in value.items():
            normalized = _normalized_key(key)
            if any(part in SECRET_KEY_PARTS for part in normalized.split("_")):
                return True
            if _looks_secret(item):
                return True
    elif isinstance(value, (list, tuple, set)):
        return any(_looks_secret(item) for item in value)
    return False


def _is_loopback(hostname: str) -> bool:
    if hostname.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(hostname).is_loopback
    except ValueError:
        return False


def _validate_asset_metadata(
    kind: AssetKind,
    mime_type: str,
    display_name: str,
    size_bytes: int,
) -> None:
    if (
        mime_type != mime_type.strip()
        or "/" not in mime_type
        or any(character.isspace() or ord(character) < 32 for character in mime_type)
        or not mime_type.isascii()
    ):
        raise ValueError("asset mime_type is invalid")
    kind_matches = {
        AssetKind.IMAGE: mime_type.startswith("image/"),
        AssetKind.AUDIO: mime_type.startswith("audio/"),
        AssetKind.VIDEO: mime_type.startswith("video/"),
        AssetKind.FILE: not mime_type.startswith(("image/", "audio/", "video/")),
    }[kind]
    if not kind_matches:
        raise ValueError("asset mime_type does not match kind")
    if (
        display_name != display_name.strip()
        or len(display_name.encode("utf-8")) > 256
        or any(character in "/\\" or ord(character) < 32 for character in display_name)
    ):
        raise ValueError(
            "asset display_name must be a bounded file name without path components"
        )
    if isinstance(size_bytes, bool) or size_bytes > kind.maximum_bytes:
        raise ValueError("asset size exceeds the kind limit")


class ModelSpec(BaseModel):
    model_config = ConfigDict(extra="forbid")

    model_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    provider_model: str = Field(min_length=1, max_length=256)
    operations: set[Operation] = Field(min_length=1)
    capabilities: set[str] = Field(default_factory=set, max_length=64)
    default_parameters: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_defaults(self) -> "ModelSpec":
        reserved = (MODEL_RESERVED_KEYS | MODEL_DEFAULT_OPERATIONAL_KEYS) & set(
            self.default_parameters
        )
        if reserved:
            raise PydanticCustomError(
                "provider_model_invalid",
                "model defaults cannot override request fields: "
                + ", ".join(sorted(reserved))
            )
        if _looks_secret(self.default_parameters):
            raise PydanticCustomError(
                "provider_model_invalid", "model defaults cannot contain credentials"
            )
        for key, minimum, maximum in (
            ("temperature", 0.0, 2.0),
            ("top_p", 0.0, 1.0),
        ):
            value = self.default_parameters.get(key)
            if value is not None and (
                isinstance(value, bool)
                or not isinstance(value, (int, float))
                or not minimum <= value <= maximum
            ):
                raise PydanticCustomError(
                    "provider_model_invalid", f"model default {key} is out of range"
                )
        for key in ("max_tokens", "max_output_tokens"):
            value = self.default_parameters.get(key)
            if value is not None and (
                isinstance(value, bool)
                or not isinstance(value, int)
                or not 1 <= value <= 1_048_576
            ):
                raise PydanticCustomError(
                    "provider_model_invalid", f"model default {key} is out of range"
                )
        json.dumps(self.default_parameters, ensure_ascii=False, allow_nan=False)
        return self


def _native_web_search_kind_values(
    *,
    provider_id: str,
    adapter: str,
    channel_role: str,
    base_url: str,
    options: dict[str, Any],
) -> str | None:
    if channel_role != "chat":
        return None
    parsed = urlparse(base_url)
    host = (parsed.hostname or "").lower()
    normalized_base_url = base_url.rstrip("/").lower()
    variant = options.get("api_variant")
    if variant is None:
        if adapter == "openai":
            variant = (
                "responses"
                if base_url.rstrip("/").lower() == OPENAI_BASE_URL
                else "openai_chat_completions"
            )
        elif adapter in {"qwen", "glm", "volcengine"}:
            variant = "openai_chat_completions"
    identity = (provider_id, adapter, host, variant)
    if (
        identity == ("openai", "openai", "api.openai.com", "responses")
        and normalized_base_url == OPENAI_BASE_URL
    ):
        return "openai_responses"
    if (
        identity
        == (
            "qwen",
            "qwen",
            "dashscope.aliyuncs.com",
            "openai_chat_completions",
        )
        and normalized_base_url == QWEN_OPENAI_BASE_URL
    ):
        return "qwen_chat"
    if (
        identity
        == (
            "glm",
            "glm",
            "open.bigmodel.cn",
            "openai_chat_completions",
        )
        and normalized_base_url == GLM_OPENAI_BASE_URL
    ):
        return "glm_chat"
    if (
        identity
        == (
            "volcengine",
            "volcengine",
            "ark.cn-beijing.volces.com",
            "openai_chat_completions",
        )
        and normalized_base_url == VOLCENGINE_ONLINE_OPENAI_BASE_URL
    ):
        return "volcengine_responses"
    return None


class ChannelConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    channel_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    provider_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    adapter: str = Field(min_length=1, max_length=64, pattern=r"^[a-z0-9_]+$")
    channel_role: Literal[
        "chat",
        "vision",
        "embedding",
        "rerank",
        "image_generation",
        "video_generation",
        "speech_to_text",
        "text_to_speech",
    ] = "chat"
    system_managed: bool = False
    enabled: bool = False
    native_web_search_enabled: bool = Field(default=False, strict=True)
    base_url: str = Field(default="", max_length=2048)
    auth_kind: Literal["none", "bearer"] = "none"
    api_key: str = Field(default="", max_length=8192, repr=False)
    max_concurrent: int = Field(default=1, ge=1, le=32)
    headers: dict[str, str] = Field(default_factory=dict)
    models: list[ModelSpec] = Field(default_factory=list, max_length=128)
    options: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="before")
    @classmethod
    def default_native_web_search(cls, value: Any) -> Any:
        if not isinstance(value, dict) or "native_web_search_enabled" in value:
            return value
        normalized = dict(value)
        normalized["native_web_search_enabled"] = (
            _native_web_search_kind_values(
                provider_id=str(normalized.get("provider_id") or ""),
                adapter=str(normalized.get("adapter") or ""),
                channel_role=str(normalized.get("channel_role") or "chat"),
                base_url=str(normalized.get("base_url") or ""),
                options=(
                    normalized.get("options")
                    if isinstance(normalized.get("options"), dict)
                    else {}
                ),
            )
            is not None
        )
        return normalized

    @model_validator(mode="after")
    def validate_channel(self) -> "ChannelConfig":
        if self.adapter not in SUPPORTED_ADAPTERS:
            raise PydanticCustomError(
                "provider_adapter_unsupported", "LLM workbench adapter is not supported"
            )
        if self.channel_role not in WORKBENCH_CHANNEL_ROLES:
            raise PydanticCustomError(
                "provider_channel_invalid", "LLM workbench channel_role is not supported"
            )
        if self.adapter == LOCAL_LLAMA_ADAPTER:
            if self.channel_role != "chat":
                raise PydanticCustomError(
                    "provider_channel_invalid", "local llama.cpp channels must use chat role"
                )
            if not self.system_managed:
                raise PydanticCustomError(
                    "provider_channel_invalid", "local llama.cpp channels must be system managed"
                )
            if (
                (
                    self.channel_id != SYSTEM_LOCAL_CHANNEL_ID
                    and not self.channel_id.startswith(SYSTEM_LOCAL_CHANNEL_PREFIX)
                )
                or self.provider_id != SYSTEM_LOCAL_PROVIDER_ID
                or self.base_url != SYSTEM_LOCAL_BASE_URL
            ):
                raise PydanticCustomError(
                    "provider_channel_invalid", "local llama.cpp channel identity is invalid"
                )
            if (
                not self.enabled
                or self.auth_kind != "none"
                or self.api_key
                or self.max_concurrent != 1
                or self.headers
            ):
                raise PydanticCustomError(
                    "provider_channel_invalid", "local llama.cpp channel policy is invalid"
                )
        elif self.system_managed:
            raise PydanticCustomError(
                "provider_channel_invalid", "only the built-in local channel may be system managed"
            )
        if self.adapter in BEARER_REQUIRED_ADAPTERS and self.auth_kind != "bearer":
            raise PydanticCustomError(
                "provider_authentication_invalid", f"adapter {self.adapter} requires bearer authentication"
            )
        if self.auth_kind == "none" and self.api_key:
            raise PydanticCustomError(
                "provider_authentication_invalid", "API Key requires bearer authentication"
            )
        if self.api_key and (
            self.api_key != self.api_key.strip()
            or any(character.isspace() for character in self.api_key)
        ):
            raise PydanticCustomError(
                "provider_credential_invalid", "API Key cannot contain whitespace"
            )
        if not self.base_url:
            raise PydanticCustomError("provider_base_url_invalid", "base_url is required")
        parsed = urlparse(self.base_url)
        if self.adapter != LOCAL_LLAMA_ADAPTER:
            if (
                parsed.scheme not in {"http", "https"}
                or not parsed.hostname
                or parsed.username is not None
                or parsed.password is not None
                or parsed.query
                or parsed.fragment
            ):
                raise PydanticCustomError(
                    "provider_base_url_invalid",
                    "base_url must be HTTP(S) without credentials, query, or fragment"
                )
            if (
                self.auth_kind == "bearer"
                and parsed.scheme != "https"
                and not _is_loopback(parsed.hostname)
            ):
                raise PydanticCustomError(
                    "provider_base_url_insecure",
                    "API Keys require HTTPS unless the endpoint is loopback"
                )
        if self.enabled and not self.models:
            raise PydanticCustomError(
                "provider_models_required", "enabled channels must define at least one model"
            )
        if self.enabled and self.auth_kind == "bearer" and not self.api_key:
            raise PydanticCustomError(
                "provider_credential_required", "enabled bearer channels require an API Key"
            )
        if self.native_web_search_enabled and native_web_search_kind(self) is None:
            raise PydanticCustomError(
                "provider_channel_invalid",
                "native_web_search_enabled requires a supported official chat channel"
            )
        for model in self.models:
            if (
                self.channel_role == "vision"
                and "vision_input" not in model.capabilities
            ):
                raise PydanticCustomError(
                    "provider_model_invalid",
                    f"vision channel model {model.model_id} requires vision_input"
                )
        model_ids = [model.model_id for model in self.models]
        if len(model_ids) != len(set(model_ids)):
            raise PydanticCustomError(
                "provider_models_duplicate", "model_id must be unique within a channel"
            )
        invalid_headers = sorted(
            name
            for name in self.headers
            if not name.strip()
            or name.strip().lower() in RESERVED_HEADERS
            or any(
                part in SECRET_KEY_PARTS for part in _normalized_key(name).split("_")
            )
        )
        if invalid_headers:
            raise PydanticCustomError(
                "provider_channel_invalid",
                "channel headers cannot contain credentials or framing headers: "
                + ", ".join(invalid_headers)
            )
        if self.adapter == "openai":
            options = dict(self.options)
            api_variant = options.get("api_variant")
            if api_variant is not None and (
                not isinstance(api_variant, str)
                or api_variant not in OPENAI_API_VARIANTS
            ):
                raise PydanticCustomError(
                    "provider_channel_invalid",
                    "OpenAI api_variant must be openai_chat_completions or responses"
                )
            normalized_base_url = self.base_url.rstrip("/").lower()
            if normalized_base_url == VOLCENGINE_CODING_OPENAI_BASE_URL:
                options["api_variant"] = "openai_chat_completions"
            elif api_variant is None:
                options["api_variant"] = (
                    "responses"
                    if normalized_base_url == OPENAI_BASE_URL
                    else "openai_chat_completions"
                )
            self.options = options
        if _looks_secret(self.options):
            raise PydanticCustomError(
                "provider_channel_invalid", "channel options cannot contain credentials"
            )
        json.dumps(self.options, ensure_ascii=False, allow_nan=False)
        return self

    @property
    def credential_ready(self) -> bool:
        return self.auth_kind == "none" or bool(self.api_key)


def native_web_search_kind(channel: ChannelConfig) -> str | None:
    """Return the integrated provider-native search contract for a channel."""
    return _native_web_search_kind_values(
        provider_id=channel.provider_id,
        adapter=channel.adapter,
        channel_role=channel.channel_role,
        base_url=channel.base_url,
        options=channel.options,
    )


class ChannelsConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal["1.0"] = "1.0"
    channels: list[ChannelConfig] = Field(default_factory=list, max_length=256)

    @model_validator(mode="after")
    def validate_unique_channels(self) -> "ChannelsConfig":
        channel_ids = [channel.channel_id for channel in self.channels]
        if len(channel_ids) != len(set(channel_ids)):
            raise ValueError("channel_id must be unique")
        return self


class RuntimeConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal["1.0"] = "1.0"
    worker_threads: int = Field(default=8, ge=1, le=64, strict=True)
    max_active_jobs: int = Field(default=5, ge=1, le=64, strict=True)
    queue_capacity: int = Field(default=256, ge=1, le=10_000, strict=True)
    request_timeout_seconds: float = Field(default=120, gt=0, le=600)
    generation_read_timeout_seconds: float = Field(default=1800, gt=0, le=7200)
    max_retries: int = Field(default=1, ge=0, le=5, strict=True)
    completed_job_ttl_seconds: int = Field(default=900, ge=60, le=86_400)
    max_result_bytes: int = Field(default=1_048_576, ge=1024, le=16_777_216)

    @model_validator(mode="before")
    @classmethod
    def validate_runtime_scalar_types(cls, value: Any) -> Any:
        if not isinstance(value, dict):
            return value
        integer_fields = {
            "worker_threads",
            "max_active_jobs",
            "queue_capacity",
            "max_retries",
            "completed_job_ttl_seconds",
            "max_result_bytes",
        }
        for field_name in integer_fields & set(value):
            field_value = value[field_name]
            if isinstance(field_value, bool) or not isinstance(field_value, int):
                raise ValueError(f"{field_name} must be an integer")
        for field_name in {
            "request_timeout_seconds",
            "generation_read_timeout_seconds",
        } & set(value):
            field_value = value[field_name]
            if isinstance(field_value, bool) or not isinstance(
                field_value,
                (int, float),
            ):
                raise ValueError(f"{field_name} must be a number")
        return value


class WorkbenchExecutionPolicy(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    @model_validator(mode="before")
    @classmethod
    def migrate_legacy_provider_turn_timeout(cls, value: Any) -> Any:
        if not isinstance(value, dict) or "provider_turn_timeout_seconds" not in value:
            return value
        migrated = dict(value)
        migrated.pop("provider_turn_timeout_seconds", None)
        if migrated.get("agent_session_timeout_seconds") == 600:
            migrated["agent_session_timeout_seconds"] = (
                DEFAULT_AGENT_SESSION_TIMEOUT_SECONDS
            )
        return migrated

    agent_session_timeout_seconds: int = Field(
        default=DEFAULT_AGENT_SESSION_TIMEOUT_SECONDS,
        ge=30,
        le=MAX_AGENT_SESSION_TIMEOUT_SECONDS,
        strict=True,
    )
    max_protocol_corrections: int = Field(
        default=DEFAULT_MAX_PROTOCOL_CORRECTIONS,
        ge=1,
        le=MAX_PROTOCOL_CORRECTIONS,
        strict=True,
    )
    planner_max_attempts: int = Field(
        default=2,
        ge=1,
        le=MAX_STAGE_ATTEMPTS,
        strict=True,
    )
    worker_max_attempts: int = Field(
        default=2,
        ge=1,
        le=MAX_STAGE_ATTEMPTS,
        strict=True,
    )
    reviewer_max_attempts: int = Field(
        default=2,
        ge=1,
        le=MAX_STAGE_ATTEMPTS,
        strict=True,
    )


class WorkbenchSettingsConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal["1.0"] = "1.0"
    default_chat_route: dict[str, str] | None = None
    roles: dict[str, dict[str, str] | None] = Field(default_factory=dict)
    default_tool_call_limit: int = Field(
        default=DEFAULT_WORKBENCH_TOOL_CALL_LIMIT,
        ge=1,
        le=MAX_WORKBENCH_TOOL_CALL_LIMIT,
        strict=True,
    )
    execution_policy: WorkbenchExecutionPolicy = Field(
        default_factory=WorkbenchExecutionPolicy
    )
    base_prompt: str = Field(
        default=DEFAULT_WORKBENCH_BASE_PROMPT,
        min_length=1,
        max_length=MAX_WORKBENCH_BASE_PROMPT_CHARS,
        strict=True,
    )

    @model_validator(mode="after")
    def validate_route_shape(self) -> "WorkbenchSettingsConfig":
        normalized_prompt = self.base_prompt.replace("\r\n", "\n").replace("\r", "\n")
        normalized_prompt = normalized_prompt.strip()
        if not normalized_prompt:
            raise ValueError("base_prompt cannot be blank")
        if len(normalized_prompt) > MAX_WORKBENCH_BASE_PROMPT_CHARS:
            raise ValueError("base_prompt exceeds the workbench limit")
        if any(
            (ord(character) < 32 and character not in {"\n", "\t"})
            or 127 <= ord(character) <= 159
            for character in normalized_prompt
        ):
            raise ValueError("base_prompt contains control characters")
        if (
            "WORKBENCH_" in normalized_prompt
            or "yichen-workbench-" in normalized_prompt
            or any(
                marker in normalized_prompt
                for marker in WORKBENCH_RESERVED_CONTROL_MARKERS
            )
        ):
            raise ValueError("base_prompt contains workbench control markers")
        self.base_prompt = normalized_prompt
        unknown_roles = set(self.roles) - WORKBENCH_MODEL_ROLES
        if unknown_roles:
            raise ValueError(
                "roles contains unsupported model roles: "
                + ", ".join(sorted(unknown_roles))
            )
        for role, route in self.roles.items():
            if route is None:
                continue
            if set(route) != {"channel_id", "model_id"}:
                raise ValueError(f"{role} route has an invalid shape")
            for value in route.values():
                if (
                    not isinstance(value, str)
                    or re.fullmatch(IDENTIFIER_PATTERN, value) is None
                ):
                    raise ValueError(f"{role} route contains an invalid identifier")
        for route in (self.default_chat_route,):
            if route is None:
                continue
            if set(route) != {"channel_id", "model_id"}:
                raise ValueError("default_chat_route has an invalid shape")
            for value in route.values():
                if (
                    not isinstance(value, str)
                    or re.fullmatch(IDENTIFIER_PATTERN, value) is None
                ):
                    raise ValueError(
                        "default_chat_route contains an invalid identifier"
                    )
        return self


class WebSearchSettingsConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal["1.0"] = "1.0"
    backend: WebSearchBackend = WebSearchBackend.LOCAL_NO_API
    api_key: str = Field(default="", max_length=8192, repr=False)
    default_limit: int = Field(default=8, ge=1, le=20)
    default_region: str = Field(default="cn-zh", min_length=2, max_length=17)
    default_safesearch: WebSearchSafeSearch = WebSearchSafeSearch.MODERATE
    default_time_range: WebSearchTimeRange | None = None
    request_timeout_seconds: float = Field(default=15.0, ge=2.0, le=60.0)

    @model_validator(mode="before")
    @classmethod
    def migrate_legacy_backend(cls, value: Any) -> Any:
        if not isinstance(value, dict):
            return value
        if not isinstance(value.get("backend"), str) or value["backend"] not in RETIRED_WEB_SEARCH_BACKENDS:
            return value
        migrated = dict(value)
        migrated["backend"] = WebSearchBackend.LOCAL_NO_API.value
        migrated["api_key"] = ""
        warnings.warn(WEB_SEARCH_RETIREMENT_NOTICE, RuntimeWarning, stacklevel=2)
        return migrated

    @model_validator(mode="after")
    def validate_search_settings(self) -> "WebSearchSettingsConfig":
        self.default_region = _normalized_search_region(self.default_region)
        if self.api_key and (
            self.api_key != self.api_key.strip()
            or any(character.isspace() for character in self.api_key)
        ):
            raise ValueError("web search API Key cannot contain whitespace")
        if self.backend is WebSearchBackend.DEEPSEEK_API and not self.api_key:
            raise ValueError("DeepSeek Search requires an API Key")
        return self


class WebSearchRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    query: str = Field(min_length=1, max_length=512)
    limit: int | None = Field(default=None, ge=1, le=20)
    region: str | None = Field(default=None, min_length=2, max_length=17)
    safesearch: WebSearchSafeSearch | None = None
    time_range: WebSearchTimeRange | None = None

    @model_validator(mode="after")
    def validate_search_request(self) -> "WebSearchRequest":
        self.query = self.query.strip()
        if not self.query or any(
            ord(character) < 32 and character not in {"\t", "\n", "\r"}
            for character in self.query
        ):
            raise ValueError("web search query is invalid")
        if self.region is not None:
            self.region = _normalized_search_region(self.region)
        return self


class WebSearchResultItem(BaseModel):
    model_config = ConfigDict(extra="forbid")

    rank: int = Field(ge=1, le=20)
    title: str = Field(min_length=1, max_length=512)
    url: str = Field(min_length=1, max_length=2048)
    snippet: str = Field(default="", max_length=4096)
    published_at: str | None = Field(default=None, max_length=128)


class WebSearchResult(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal["1.0"] = "1.0"
    backend: WebSearchBackend
    provider: WebSearchProvider
    query: str = Field(min_length=1, max_length=512)
    results: list[WebSearchResultItem] = Field(default_factory=list, max_length=20)
    retrieved_at_unix_ms: int = Field(gt=0)
    truncated: bool = False


class RouteRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    channel_id: str | None = Field(default=None, max_length=128)
    model_id: str | None = Field(default=None, max_length=128)
    definition_fingerprint: str | None = Field(default=None, max_length=64)
    operation: Operation
    required_capabilities: list[str] = Field(
        default_factory=list,
        max_length=MAX_REQUIRED_CAPABILITIES,
    )

    @model_validator(mode="after")
    def validate_route(self) -> "RouteRequest":
        self.required_capabilities = _normalized_required_capabilities(
            self.required_capabilities
        )
        if (self.channel_id is None) != (self.model_id is None):
            raise ValueError("channel_id and model_id must be supplied together")
        if self.channel_id is None:
            if self.definition_fingerprint is not None:
                raise ValueError("default routes cannot carry a definition fingerprint")
            if self.operation is not Operation.CHAT:
                raise ValueError("only chat requests may use the default route")
        if self.channel_id is not None:
            if re.fullmatch(IDENTIFIER_PATTERN, self.channel_id) is None:
                raise ValueError("channel_id is invalid")
            if re.fullmatch(IDENTIFIER_PATTERN, self.model_id or "") is None:
                raise ValueError("model_id is invalid")
            if (
                self.definition_fingerprint is not None
                and re.fullmatch(
                    DEFINITION_FINGERPRINT_PATTERN, self.definition_fingerprint
                )
                is None
            ):
                raise ValueError("definition_fingerprint is invalid")
        return self


class JobRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    job_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    step_id: str = Field(min_length=1, max_length=128, pattern=IDENTIFIER_PATTERN)
    channel_id: str | None = Field(default=None, max_length=128)
    model_id: str | None = Field(default=None, max_length=128)
    definition_fingerprint: str | None = Field(default=None, max_length=64)
    operation: Operation
    required_capabilities: list[str] = Field(
        default_factory=list,
        max_length=MAX_REQUIRED_CAPABILITIES,
    )
    input: dict[str, Any]
    parameters: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_job(self, info: ValidationInfo) -> "JobRequest":
        self.required_capabilities = _normalized_required_capabilities(
            self.required_capabilities
        )
        if (self.channel_id is None) != (self.model_id is None):
            raise ValueError("channel_id and model_id must be supplied together")
        if self.channel_id is None:
            if self.definition_fingerprint is not None:
                raise ValueError("default routes cannot carry a definition fingerprint")
            if self.operation is not Operation.CHAT:
                raise ValueError("only chat requests may use the default route")
        if self.channel_id is not None:
            if re.fullmatch(IDENTIFIER_PATTERN, self.channel_id) is None:
                raise ValueError("channel_id is invalid")
            if re.fullmatch(IDENTIFIER_PATTERN, self.model_id or "") is None:
                raise ValueError("model_id is invalid")
            if (
                self.definition_fingerprint is not None
                and re.fullmatch(
                    DEFINITION_FINGERPRINT_PATTERN, self.definition_fingerprint
                )
                is None
            ):
                raise ValueError("definition_fingerprint is invalid")
        required = {
            Operation.CHAT: bool(self.input.get("messages")),
            Operation.IMAGE_UNDERSTANDING: bool(self.input.get("messages")),
            Operation.EMBEDDING: bool(self.input.get("texts")),
            Operation.RERANK: bool(
                self.input.get("query") and self.input.get("documents")
            ),
            Operation.IMAGE_GENERATION: bool(self.input.get("prompt")),
            Operation.VIDEO_GENERATION: bool(self.input.get("prompt")),
            Operation.SPEECH_TO_TEXT: bool(self.input.get("asset_id")),
            Operation.TEXT_TO_SPEECH: bool(self.input.get("text")),
        }
        if not required[self.operation]:
            raise ValueError(f"input is incomplete for {self.operation.value}")
        referenced_assets: set[str] = set()
        if self.operation in {Operation.CHAT, Operation.IMAGE_UNDERSTANDING}:
            referenced_assets = self._validate_external_chat_input()
        elif self.operation is Operation.SPEECH_TO_TEXT:
            asset_id = self.input.get("asset_id")
            if (
                not isinstance(asset_id, str)
                or re.fullmatch(IDENTIFIER_PATTERN, asset_id) is None
                or len(asset_id) > 128
            ):
                raise ValueError("speech_to_text asset_id is invalid")
            referenced_assets.add(asset_id)
        elif self.operation in {
            Operation.IMAGE_GENERATION,
            Operation.VIDEO_GENERATION,
        }:
            prompt = self.input.get("prompt")
            if not isinstance(prompt, str) or not prompt.strip():
                raise ValueError("media generation prompt is invalid")
            asset_ids = self.input.get("asset_ids", [])
            if not isinstance(asset_ids, list) or len(asset_ids) > MAX_ASSET_BINDINGS:
                raise ValueError("asset_ids must be a bounded array")
            for asset_id in asset_ids:
                if (
                    not isinstance(asset_id, str)
                    or re.fullmatch(IDENTIFIER_PATTERN, asset_id) is None
                    or len(asset_id) > 128
                    or asset_id in referenced_assets
                ):
                    raise ValueError("asset_ids contains an invalid or duplicated id")
                referenced_assets.add(asset_id)
        elif self.operation is Operation.TEXT_TO_SPEECH:
            text = self.input.get("text")
            if not isinstance(text, str) or not text.strip():
                raise ValueError("text_to_speech text is invalid")
        self._validate_input_asset_bindings(referenced_assets, info)
        features = self.parameters.get("features", {})
        if (
            not isinstance(features, dict)
            or set(features) - SUPPORTED_WORKBENCH_FEATURES
            or any(not isinstance(value, bool) for value in features.values())
        ):
            raise ValueError(
                "features must contain supported boolean workbench features"
            )
        provider_options = self.parameters.get("provider_options", {})
        if not isinstance(provider_options, dict):
            raise ValueError("provider_options must be an object")
        reserved = PROVIDER_RESERVED_KEYS & set(provider_options)
        if reserved:
            raise ValueError(
                "provider_options cannot override request fields: "
                + ", ".join(sorted(reserved))
            )
        forbidden_parameters = (
            MODEL_RESERVED_KEYS | WORKBENCH_CALLER_SCHEDULING_KEYS
        ) & set(self.parameters)
        if forbidden_parameters:
            raise ValueError(
                "workbench callers cannot submit tool controls or scheduling controls: "
                + ", ".join(sorted(forbidden_parameters))
            )
        tool_budget = self.parameters.get("tool_budget")
        package_direct = bool(self.input.get("tool_packages")) or bool(
            info.context and info.context.get("package_direct") is True
        )
        maximum_tool_budget = (
            MAX_PACKAGE_TOOL_CALLS if package_direct else MAX_WORKBENCH_TOOL_CALL_LIMIT
        )
        if tool_budget is not None and (
            isinstance(tool_budget, bool)
            or not isinstance(tool_budget, int)
            or not 1 <= tool_budget <= maximum_tool_budget
        ):
            raise ValueError(
                f"tool_budget must be an integer from 1 through {maximum_tool_budget}"
            )
        continuation = self.parameters.get("continuation")
        if continuation is not None:
            if (
                not isinstance(continuation, dict)
                or set(continuation) != {"parent_step_id"}
                or not isinstance(continuation.get("parent_step_id"), str)
                or re.fullmatch(
                    IDENTIFIER_PATTERN,
                    continuation["parent_step_id"],
                )
                is None
                or len(continuation["parent_step_id"]) > 128
            ):
                raise ValueError("continuation must contain one valid parent_step_id")
            if continuation["parent_step_id"] == self.step_id:
                raise ValueError("continuation cannot reference the current step")
        json.dumps(
            {"input": self.input, "parameters": self.parameters},
            ensure_ascii=False,
            allow_nan=False,
        )
        return self

    def _validate_external_chat_input(self) -> set[str]:
        forbidden_input = WORKBENCH_CALLER_TOOL_KEYS & set(self.input)
        if forbidden_input:
            raise ValueError(
                "workbench callers cannot submit tool controls: "
                + ", ".join(sorted(forbidden_input))
            )
        messages = self.input.get("messages")
        if not isinstance(messages, list):
            raise ValueError("chat messages must be an array")
        referenced_assets: set[str] = set()
        for message in messages:
            if not isinstance(message, dict):
                raise ValueError("chat messages must be objects")
            if message.get("role") not in {"system", "user", "assistant"}:
                raise ValueError("external chat message role is invalid")
            forbidden_message = {
                "function_call",
                "name",
                "tool_call_id",
                "tool_calls",
            } & set(message)
            if forbidden_message:
                raise ValueError(
                    "external chat messages cannot carry tool state: "
                    + ", ".join(sorted(forbidden_message))
                )
            if _contains_workbench_control_marker(message.get("content")):
                raise ValueError(
                    "external chat messages cannot contain workbench control markers"
                )
            content = message.get("content")
            if isinstance(content, list):
                for part in content:
                    if not isinstance(part, dict):
                        raise ValueError("chat message content part is invalid")
                    part_type = part.get("type")
                    if part_type == "text" and isinstance(part.get("text"), str):
                        continue
                    if part_type != "asset_ref":
                        raise ValueError(
                            "public media input must use a host-issued asset_ref binding"
                        )
                    if message.get("role") != "user":
                        raise ValueError("asset_ref is allowed only in user messages")
                    try:
                        reference = AssetReferencePart.model_validate(part)
                    except Exception as error:
                        raise ValueError("chat asset_ref is invalid") from error
                    referenced_assets.add(reference.asset_id)
            elif not isinstance(content, str):
                raise ValueError("chat message content is required")
        task_files = self.input.get("task_files", [])
        if not isinstance(task_files, list) or len(task_files) > 64:
            raise ValueError("task_files must be an array with at most 64 entries")
        seen_file_ids: set[str] = set()
        total_chars = 0
        for task_file in task_files:
            if not isinstance(task_file, dict) or set(task_file) - {
                "file_id",
                "name",
                "media_type",
                "content",
            }:
                raise ValueError("task_files contains an invalid entry")
            file_id = task_file.get("file_id")
            name = task_file.get("name")
            content = task_file.get("content")
            media_type = task_file.get("media_type", "text/plain")
            if (
                not isinstance(file_id, str)
                or not file_id
                or len(file_id) > 128
                or re.fullmatch(IDENTIFIER_PATTERN, file_id) is None
                or file_id in seen_file_ids
            ):
                raise ValueError("task file id is invalid or duplicated")
            if not isinstance(name, str) or not name or len(name) > 256:
                raise ValueError("task file name is invalid")
            if (
                not isinstance(media_type, str)
                or not media_type
                or len(media_type) > 128
            ):
                raise ValueError("task file media_type is invalid")
            if not isinstance(content, str):
                raise ValueError("task file content must be text")
            total_chars += len(content)
            if len(content) > 1_048_576 or total_chars > 8_388_608:
                raise ValueError("task file content exceeds the workbench limit")
            seen_file_ids.add(file_id)
        tool_packages = self.input.get("tool_packages", [])
        if not isinstance(tool_packages, list) or len(tool_packages) > 16:
            raise ValueError("tool_packages must be an array with at most 16 entries")
        from .tool_package import ToolPackageRef

        seen_package_ids: set[str] = set()
        for index, tool_package in enumerate(tool_packages):
            try:
                ref = ToolPackageRef.model_validate(tool_package)
            except Exception as error:
                raise ValueError(
                    f"tool_packages[{index}] is not a valid package reference"
                ) from error
            if ref.package_id in seen_package_ids:
                raise ValueError(
                    "tool_packages contains a duplicated package reference"
                )
            seen_package_ids.add(ref.package_id)
        return referenced_assets

    def _validate_input_asset_bindings(
        self,
        referenced_assets: set[str],
        info: ValidationInfo,
    ) -> None:
        raw_bindings = self.input.get("asset_bindings", [])
        raw_resolved = self.input.get(RESOLVED_ASSET_BINDINGS_KEY)
        trusted_resolved_assets = bool(
            raw_resolved is not None
            and info.context
            and info.context.get("allow_resolved_assets") is True
        )
        if not isinstance(raw_bindings, list) or len(raw_bindings) > MAX_ASSET_BINDINGS:
            raise ValueError("asset_bindings must be an array with at most 16 entries")
        bindings: dict[str, AssetBinding] = {}
        handle_ids: set[str] = set()
        total_bytes = 0
        for index, raw_binding in enumerate(raw_bindings):
            if not isinstance(raw_binding, dict):
                raise ValueError(f"asset_bindings[{index}] is invalid")
            raw_handle = raw_binding.get("handle")
            if (
                not isinstance(raw_handle, dict)
                or isinstance(raw_handle.get("size_bytes"), bool)
                or isinstance(raw_handle.get("expires_at_unix_ms"), bool)
            ):
                raise ValueError(
                    f"asset_bindings[{index}] has invalid numeric metadata"
                )
            try:
                binding = AssetBinding.model_validate(raw_binding)
            except Exception as error:
                raise ValueError(f"asset_bindings[{index}] is invalid") from error
            if binding.asset_id in bindings or binding.handle.handle_id in handle_ids:
                raise ValueError("asset_bindings contains duplicated identifiers")
            bindings[binding.asset_id] = binding
            handle_ids.add(binding.handle.handle_id)
            total_bytes += binding.handle.size_bytes
            if not trusted_resolved_assets and binding.handle.expires_at_unix_ms <= int(
                time.time() * 1000
            ):
                raise ValueError("asset binding handle has expired")
        if total_bytes > MAX_TOTAL_INPUT_ASSET_BYTES:
            raise ValueError("asset_bindings exceeds the total byte limit")
        if set(bindings) != referenced_assets:
            raise ValueError("every asset binding must be referenced exactly by input")
        inferred_capabilities = {
            binding.handle.kind.required_capability for binding in bindings.values()
        }
        self.required_capabilities = sorted(
            set(self.required_capabilities) | inferred_capabilities
        )
        for binding in bindings.values():
            if (
                self.operation is Operation.SPEECH_TO_TEXT
                and binding.handle.kind
                not in {
                    AssetKind.AUDIO,
                    AssetKind.VIDEO,
                }
            ):
                raise ValueError("speech_to_text requires an audio or video asset")

        if raw_resolved is None:
            return
        if not (info.context and info.context.get("allow_resolved_assets") is True):
            raise ValueError("callers cannot submit host-resolved asset paths")
        if not isinstance(raw_resolved, list) or len(raw_resolved) != len(bindings):
            raise ValueError("resolved asset manifest does not match public bindings")
        resolved_by_id: dict[str, ResolvedAssetBinding] = {}
        for index, raw_entry in enumerate(raw_resolved):
            if not isinstance(raw_entry, dict) or isinstance(
                raw_entry.get("size_bytes"), bool
            ):
                raise ValueError(f"resolved asset binding {index} is invalid")
            try:
                entry = ResolvedAssetBinding.model_validate(raw_entry)
            except Exception as error:
                raise ValueError(
                    f"resolved asset binding {index} is invalid"
                ) from error
            if entry.asset_id in resolved_by_id:
                raise ValueError("resolved asset manifest contains duplicated ids")
            resolved_by_id[entry.asset_id] = entry
        if set(resolved_by_id) != set(bindings):
            raise ValueError("resolved asset manifest does not match public bindings")
        for asset_id, entry in resolved_by_id.items():
            handle = bindings[asset_id].handle
            if (
                entry.handle_id != handle.handle_id
                or entry.kind is not handle.kind
                or entry.mime_type != handle.mime_type
                or entry.display_name != handle.display_name
                or entry.size_bytes != handle.size_bytes
                or entry.sha256 != handle.sha256
            ):
                raise ValueError("resolved asset metadata differs from host handle")

    @property
    def key(self) -> str:
        return f"{self.job_id}\0{self.step_id}"


def _contains_workbench_control_marker(value: Any) -> bool:
    if isinstance(value, str):
        return any(marker in value for marker in WORKBENCH_RESERVED_CONTROL_MARKERS)
    if isinstance(value, list):
        return any(
            isinstance(part, dict)
            and _contains_workbench_control_marker(part.get("text"))
            for part in value
        )
    return False


def _normalized_required_capabilities(values: list[str]) -> list[str]:
    normalized = sorted(set(values))
    if normalized != values:
        raise ValueError("required_capabilities must be sorted and unique")
    for value in normalized:
        if not value or len(value) > 64 or re.fullmatch(r"^[a-z0-9_]+$", value) is None:
            raise ValueError("required_capabilities contains an invalid identifier")
    return normalized


def _normalized_search_region(value: str) -> str:
    normalized = value.strip().lower()
    if re.fullmatch(r"[a-z0-9]{2,8}(?:-[a-z0-9]{2,8})?", normalized) is None:
        raise ValueError("web search region is invalid")
    return normalized
