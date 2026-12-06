from __future__ import annotations

import json
import ipaddress
import re
from datetime import datetime, timezone
from enum import StrEnum
from typing import Annotated, Any, Literal
from urllib.parse import urlparse
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field, model_serializer, model_validator


PROVIDER_REQUEST_RESERVED_KEYS = {
    "artifact_policy",
    "audio_format",
    "dimensions",
    "documents",
    "duration_seconds",
    "file",
    "input",
    "max_output_tokens",
    "max_tokens",
    "messages",
    "model",
    "prompt",
    "quality",
    "query",
    "response_format",
    "size",
    "stop",
    "stream",
    "temperature",
    "text",
    "tool_choice",
    "tools",
    "top_p",
    "voice",
}

MODEL_DEFAULT_RESERVED_KEYS = {
    "documents",
    "file",
    "input",
    "messages",
    "model",
    "prompt",
    "query",
    "stream",
    "tool_choice",
    "tools",
}

BEARER_ONLY_ADAPTERS = {"deepseek", "glm", "openai", "qwen"}
NO_AUTH_ONLY_ADAPTERS = {"local_placeholder", "local_speech", "gpt_sovits_minimal"}
OPENAI_API_VARIANTS = {"openai_chat_completions", "responses"}
OFFICIAL_OPENAI_BASE_URL = "https://api.openai.com/v1"
VOLCENGINE_CODING_OPENAI_BASE_URL = (
    "https://ark.cn-beijing.volces.com/api/coding/v3"
)
OFFICIAL_CREDENTIAL_ENV_BY_ADAPTER = {
    "deepseek": {"DEEPSEEK_API_KEY"},
    "glm": {"ZHIPUAI_API_KEY"},
    "ollama": {"OLLAMA_API_KEY"},
    "openai": {"OPENAI_API_KEY"},
    "qwen": {"DASHSCOPE_API_KEY"},
}
IDENTIFIER_PATTERN = r"^[\x21-\x7e]+$"
ADAPTER_PATTERN = r"^[a-z0-9_]+(?:\.[a-z0-9_]+)*$"


def _normalized_configuration_key(value: object) -> str:
    if not isinstance(value, str):
        return ""
    snake_case = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", value)
    return re.sub(r"[^a-z0-9]+", "_", snake_case.lower()).strip("_")


def _credential_like_configuration_key(value: object) -> bool:
    normalized = _normalized_configuration_key(value)
    if normalized in {
        "api_key",
        "api_token",
        "apikey",
        "access_token",
        "auth_token",
        "authorization",
        "bearer_token",
        "client_secret",
        "credential",
        "credentials",
        "function_key",
        "password",
        "private_key",
        "refresh_token",
        "secret",
        "secret_key",
        "subscription_key",
        "token",
    }:
        return True
    return normalized.endswith(
        (
            "_api_key",
            "_api_token",
            "_access_token",
            "_auth_token",
            "_bearer_token",
            "_client_token",
            "_client_secret",
            "_credential",
            "_credentials",
            "_csrf_token",
            "_function_key",
            "_id_token",
            "_password",
            "_private_key",
            "_refresh_token",
            "_secret",
            "_secret_key",
            "_session_token",
            "_subscription_key",
        )
    )


def _credential_like_header_name(value: object) -> bool:
    normalized = _normalized_configuration_key(value)
    return _credential_like_configuration_key(value) or any(
        part
        in {
            "authorization",
            "credential",
            "credentials",
            "key",
            "password",
            "secret",
            "token",
        }
        for part in normalized.split("_")
    )


def _contains_plaintext_credential_field(value: object) -> bool:
    if isinstance(value, dict):
        return any(
            _credential_like_configuration_key(key)
            or _contains_plaintext_credential_field(item)
            for key, item in value.items()
        )
    if isinstance(value, (list, tuple, set)):
        return any(_contains_plaintext_credential_field(item) for item in value)
    return False


def utc_now() -> datetime:
    return datetime.now(timezone.utc)


class Operation(StrEnum):
    CHAT = "chat"
    IMAGE_UNDERSTANDING = "image_understanding"
    EMBEDDING = "embedding"
    RERANK = "rerank"
    IMAGE_GENERATION = "image_generation"
    VIDEO_GENERATION = "video_generation"
    SPEECH_TO_TEXT = "speech_to_text"
    TEXT_TO_SPEECH = "text_to_speech"
    OCR = "ocr"


CHANNEL_ROLE_OPERATIONS = {
    "chat": Operation.CHAT,
    "vision": Operation.IMAGE_UNDERSTANDING,
    "tts": Operation.TEXT_TO_SPEECH,
    "stt": Operation.SPEECH_TO_TEXT,
    "embedding": Operation.EMBEDDING,
    "rerank": Operation.RERANK,
    "image_generation": Operation.IMAGE_GENERATION,
    "video_generation": Operation.VIDEO_GENERATION,
}
PROTOCOL_ONLY_OPERATIONS = frozenset(
    {Operation.IMAGE_GENERATION, Operation.VIDEO_GENERATION}
)
MANAGED_LOCAL_SPEECH_MODELS = {
    "sensevoice_zh_int8": Operation.SPEECH_TO_TEXT,
    "vits_aishell3_zh_int8": Operation.TEXT_TO_SPEECH,
}


class EventType(StrEnum):
    TASK_STARTED = "task.started"
    STREAM_STARTED = "stream.started"
    STREAM_ITEM_ADDED = "stream.item_added"
    STREAM_DELTA = "stream.delta"
    STREAM_RESET = "stream.reset"
    TASK_PROGRESS = "task.progress"
    TASK_COMPLETED = "task.completed"
    TASK_FAILED = "task.failed"


class TaskStatus(StrEnum):
    QUEUED = "queued"
    RUNNING = "running"
    COMPLETED = "completed"
    FAILED = "failed"
    CANCELLED = "cancelled"


class MediaSourceType(StrEnum):
    PROVIDER_FILE = "provider_file"
    URL = "url"
    LOCAL_PATH = "local_path"
    BASE64 = "base64"


class ArtifactPolicy(StrEnum):
    AUTO = "auto"
    REFERENCE = "reference"
    DOWNLOAD = "download"
    INLINE = "inline"


class ToolChoiceMode(StrEnum):
    AUTO = "auto"
    NONE = "none"
    REQUIRED = "required"
    NAMED = "named"


class MediaSource(BaseModel):
    kind: MediaSourceType
    value: str
    mime_type: str | None = None
    temporary: bool = False
    provider: str | None = None


class MediaAsset(BaseModel):
    asset_id: str = Field(default_factory=lambda: uuid4().hex)
    media_type: Literal["image", "audio", "video", "file"]
    sources: list[MediaSource] = Field(min_length=1)
    filename: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)


class ContentPart(BaseModel):
    type: Literal["text", "image", "audio", "video", "file"]
    text: str | None = None
    media: MediaAsset | None = None

    @model_validator(mode="after")
    def validate_content(self) -> "ContentPart":
        if self.type == "text" and self.text is None:
            raise ValueError("text content requires text")
        if self.type != "text" and self.media is None:
            raise ValueError(f"{self.type} content requires media")
        return self


class ToolDefinition(BaseModel):
    model_config = ConfigDict(extra="forbid")

    name: str = Field(min_length=1)
    description: str = ""
    parameters: dict[str, Any] = Field(
        default_factory=lambda: {"type": "object", "properties": {}}
    )
    strict: bool | None = None

    @model_validator(mode="after")
    def validate_parameters(self) -> "ToolDefinition":
        if self.parameters.get("type") != "object":
            raise ValueError("tool parameters must use an object JSON schema")
        try:
            json.dumps(self.parameters, ensure_ascii=False)
        except (TypeError, ValueError) as exc:
            raise ValueError("tool parameters must be JSON serializable") from exc
        return self


class ToolChoice(BaseModel):
    model_config = ConfigDict(extra="forbid")

    mode: ToolChoiceMode = ToolChoiceMode.AUTO
    name: str | None = None

    @model_validator(mode="after")
    def validate_choice(self) -> "ToolChoice":
        if self.mode == ToolChoiceMode.NAMED and not self.name:
            raise ValueError("named tool choice requires name")
        if self.mode != ToolChoiceMode.NAMED and self.name is not None:
            raise ValueError("tool choice name is valid only for named mode")
        return self


class ToolCall(BaseModel):
    model_config = ConfigDict(extra="forbid")

    call_id: str = Field(min_length=1)
    name: str = Field(min_length=1)
    arguments: dict[str, Any] = Field(default_factory=dict)
    provider_item_id: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_json_fields(self) -> "ToolCall":
        try:
            json.dumps(
                {
                    "arguments": self.arguments,
                    "metadata": self.metadata,
                },
                ensure_ascii=False,
            )
        except (TypeError, ValueError) as exc:
            raise ValueError("tool call fields must be JSON serializable") from exc
        return self


class ChatMessage(BaseModel):
    model_config = ConfigDict(extra="forbid")

    role: Literal["system", "user", "assistant", "tool"]
    content: list[ContentPart] = Field(default_factory=list)
    tool_calls: list[ToolCall] = Field(default_factory=list)
    tool_call_id: str | None = None
    # Local provenance for context selection; provider adapters omit this field.
    context_source_information_id: str | None = Field(default=None, min_length=1)

    @model_serializer(mode="wrap")
    def serialize_context_provenance(self, handler: Any) -> dict[str, Any]:
        values = handler(self)
        if self.context_source_information_id is None:
            values.pop("context_source_information_id", None)
        return values

    @model_validator(mode="after")
    def validate_message(self) -> "ChatMessage":
        if self.role in {"system", "user"}:
            if not self.content:
                raise ValueError(f"{self.role} message requires content")
            if self.tool_calls or self.tool_call_id is not None:
                raise ValueError(f"{self.role} message cannot include tool fields")
        elif self.role == "assistant":
            if not self.content and not self.tool_calls:
                raise ValueError("assistant message requires content or tool calls")
            if self.tool_call_id is not None:
                raise ValueError("assistant message cannot include tool_call_id")
        else:
            if not self.tool_call_id:
                raise ValueError("tool message requires tool_call_id")
            if not self.content:
                raise ValueError("tool message requires content")
            if self.tool_calls:
                raise ValueError("tool message cannot include tool_calls")
            if any(part.type != "text" for part in self.content):
                raise ValueError("tool message supports text content only")

        call_ids = [call.call_id for call in self.tool_calls]
        if len(call_ids) != len(set(call_ids)):
            raise ValueError("assistant message contains duplicate tool call IDs")
        return self


class TextOutputItem(BaseModel):
    kind: Literal["text"] = "text"
    text: str


class ReasoningOutputItem(BaseModel):
    kind: Literal["reasoning"] = "reasoning"
    text: str


class ToolCallOutputItem(BaseModel):
    kind: Literal["tool_call"] = "tool_call"
    tool_call: ToolCall


ChatOutputItem = Annotated[
    TextOutputItem | ReasoningOutputItem | ToolCallOutputItem,
    Field(discriminator="kind"),
]


class ChatOutput(BaseModel):
    model_config = ConfigDict(extra="forbid")

    items: list[ChatOutputItem] = Field(min_length=1)
    finish_reason: str | None = None
    provider_response_id: str | None = None
    status: str | None = None
    provider_metadata: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_provider_metadata(self) -> "ChatOutput":
        try:
            json.dumps(self.provider_metadata, ensure_ascii=False)
        except (TypeError, ValueError) as exc:
            raise ValueError("provider metadata must be JSON serializable") from exc
        return self

    def to_event_data(self) -> dict[str, Any]:
        data = self.model_dump(mode="json")
        text = "".join(
            item.text for item in self.items if isinstance(item, TextOutputItem)
        )
        reasoning = "".join(
            item.text for item in self.items if isinstance(item, ReasoningOutputItem)
        )
        tool_calls = [
            item.tool_call.model_dump(mode="json")
            for item in self.items
            if isinstance(item, ToolCallOutputItem)
        ]
        data["text"] = text
        if reasoning:
            data["reasoning"] = reasoning
        if tool_calls:
            data["tool_calls"] = tool_calls
        return data


class LLMInput(BaseModel):
    messages: list[ChatMessage] | None = None
    texts: list[str] | None = None
    query: str | None = None
    documents: list[str] | None = None
    prompt: str | None = None
    media: MediaAsset | None = None
    text: str | None = None


class LLMRoute(BaseModel):
    channel_id: str = Field(min_length=1)
    model_id: str = Field(min_length=1)


class LLMParameters(BaseModel):
    temperature: float | None = None
    top_p: float | None = None
    max_tokens: int | None = Field(default=None, gt=0)
    stop: str | list[str] | None = None
    dimensions: int | None = Field(default=None, gt=0)
    response_format: str | dict[str, Any] | None = None
    voice: str | None = None
    audio_format: str | None = None
    size: str | None = None
    quality: str | None = None
    duration_seconds: int | None = Field(default=None, gt=0)
    artifact_policy: ArtifactPolicy = ArtifactPolicy.AUTO
    provider_options: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_response_format(self) -> "LLMParameters":
        value = self.response_format
        if value is None:
            return self
        if isinstance(value, str):
            if value not in {"text", "json", "json_object"}:
                raise ValueError("response_format string is unsupported")
            return self
        try:
            encoded = json.dumps(value, ensure_ascii=False, separators=(",", ":"))
        except (TypeError, ValueError) as exc:
            raise ValueError("response_format must be JSON serializable") from exc
        if len(encoded.encode("utf-8")) > 65_536:
            raise ValueError("response_format exceeds the schema limit")
        format_type = value.get("type")
        if format_type == "json_object":
            if set(value) != {"type"}:
                raise ValueError("json_object response_format has unknown fields")
            return self
        if format_type == "json_schema":
            if not {"type", "name", "strict", "schema"}.issuperset(value):
                raise ValueError("json_schema response_format has unknown fields")
            if set(value) != {"type", "name", "strict", "schema"}:
                raise ValueError("json_schema response_format is incomplete")
            if (
                not isinstance(value["name"], str)
                or not value["name"].strip()
                or len(value["name"]) > 64
                or not isinstance(value["strict"], bool)
                or not isinstance(value["schema"], dict)
            ):
                raise ValueError("json_schema response_format is invalid")
            return self
        raise ValueError("response_format object type is unsupported")


class LLMRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: str = "1.0"
    request_id: str = Field(default_factory=lambda: uuid4().hex)
    trace_id: str | None = None
    reply_to: Any = None
    route: LLMRoute
    operation: Operation
    stream: bool = False
    input: LLMInput
    parameters: LLMParameters = Field(default_factory=LLMParameters)
    tools: list[ToolDefinition] = Field(default_factory=list)
    tool_choice: ToolChoice = Field(default_factory=ToolChoice)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_request(self) -> "LLMRequest":
        try:
            json.dumps(self.reply_to, ensure_ascii=False)
        except (TypeError, ValueError) as exc:
            raise ValueError("reply_to must be JSON serializable") from exc

        if self.stream and self.operation != Operation.CHAT:
            raise ValueError("streaming is supported only for chat")
        reserved_options = PROVIDER_REQUEST_RESERVED_KEYS & set(
            self.parameters.provider_options
        )
        if reserved_options:
            names = ", ".join(sorted(reserved_options))
            raise ValueError(
                f"provider_options cannot override first-class fields: {names}"
            )
        if self.tools and self.operation != Operation.CHAT:
            raise ValueError("tools are supported only for chat")
        tool_names = [tool.name for tool in self.tools]
        if len(tool_names) != len(set(tool_names)):
            raise ValueError("tool names must be unique")
        if self.tool_choice.mode != ToolChoiceMode.AUTO and not self.tools:
            raise ValueError("non-auto tool choice requires tools")
        if (
            self.tool_choice.mode == ToolChoiceMode.NAMED
            and self.tool_choice.name not in tool_names
        ):
            raise ValueError("named tool choice must reference a supplied tool")

        required: dict[Operation, bool] = {
            Operation.CHAT: bool(self.input.messages),
            Operation.IMAGE_UNDERSTANDING: bool(self.input.messages),
            Operation.EMBEDDING: bool(self.input.texts),
            Operation.RERANK: bool(self.input.query and self.input.documents),
            Operation.IMAGE_GENERATION: bool(self.input.prompt),
            Operation.VIDEO_GENERATION: bool(self.input.prompt),
            Operation.SPEECH_TO_TEXT: self.input.media is not None,
            Operation.TEXT_TO_SPEECH: bool(self.input.text),
            Operation.OCR: self.input.media is not None and self.input.media.media_type == "image",
        }
        if not required[self.operation]:
            raise ValueError(f"missing input for operation {self.operation}")
        return self


class ModelSpec(BaseModel):
    model_id: str = Field(
        min_length=1,
        max_length=128,
        pattern=IDENTIFIER_PATTERN,
    )
    provider_model: str = Field(min_length=1)
    operations: set[Operation] = Field(min_length=1)
    capabilities: set[str] = Field(default_factory=set)
    default_parameters: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def prevent_route_override(self) -> "ModelSpec":
        reserved = MODEL_DEFAULT_RESERVED_KEYS & set(self.default_parameters)
        if reserved:
            names = ", ".join(sorted(reserved))
            raise ValueError(
                f"model defaults cannot override route or input fields: {names}"
            )
        if _contains_plaintext_credential_field(self.default_parameters):
            raise ValueError("model defaults cannot contain plaintext credentials")
        return self


class ChannelConfig(BaseModel):
    channel_id: str = Field(
        min_length=1,
        max_length=128,
        pattern=IDENTIFIER_PATTERN,
    )
    provider_id: str = Field(
        min_length=1,
        max_length=128,
        pattern=IDENTIFIER_PATTERN,
    )
    adapter: str = Field(
        min_length=1,
        max_length=124,
        pattern=ADAPTER_PATTERN,
    )
    channel_role: Literal[
        "chat", "vision", "tts", "stt", "embedding", "rerank",
        "image_generation", "video_generation",
    ] = "chat"
    enabled: bool = False
    base_url: str = ""
    auth_kind: Literal["none", "bearer"] = "none"
    native_web_search_enabled: bool = False
    activation_explicit: bool = False
    # Direct API keys are the default desktop configuration path. credential_ref is
    # retained only so existing env-based installations continue to load.
    api_key: str = Field(default="", max_length=8192, repr=False)
    credential_ref: str = Field(default="", exclude_if=lambda value: not value)
    max_concurrent: int = Field(default=1, ge=1, le=32)
    headers: dict[str, str] = Field(default_factory=dict)
    models: list[ModelSpec] = Field(default_factory=list, max_length=128)
    options: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def unique_models(self) -> "ChannelConfig":
        if self.adapter == "furnace_ocr" or any(Operation.OCR in model.operations for model in self.models):
            raise ValueError("OCR routes are issued only by the internal model owner")
        if self.adapter == "llama_cpp":
            if (
                self.channel_id != "yichen_local"
                or self.provider_id != "yichen_local"
                or self.channel_role != "chat"
                or self.base_url != "local://llama.cpp"
            ):
                raise ValueError("llama_cpp requires the managed yichen_local chat identity")
            if (
                self.auth_kind != "none"
                or self.api_key
                or self.credential_ref
                or self.headers
                or self.max_concurrent != 1
                or self.native_web_search_enabled
            ):
                raise ValueError("llama_cpp requires one local worker without credentials, headers, or native web search")
            if len(self.models) != 1 or any(
                model.model_id != "qwen3_5_0_8b_q8_0"
                or model.provider_model != "qwen3_5_0_8b_q8_0"
                or model.operations != {Operation.CHAT}
                for model in self.models
            ):
                raise ValueError("llama_cpp accepts only the bundled qwen3_5_0_8b_q8_0 chat model")
        if self.adapter == "gpt_sovits_minimal":
            from .local_deploy.sovits_contract import ChannelOptions

            if self.channel_role != "tts" or self.base_url or self.headers or self.max_concurrent != 1:
                raise ValueError("GPT-SoVITS requires one local TTS worker without remote connection fields")
            if any(model.operations != {Operation.TEXT_TO_SPEECH} for model in self.models):
                raise ValueError("GPT-SoVITS accepts only text_to_speech models")
            self.options = ChannelOptions.model_validate(self.options).model_dump(mode="json", exclude_none=True)
        if self.adapter in BEARER_ONLY_ADAPTERS and self.auth_kind != "bearer":
            raise ValueError(f"adapter {self.adapter} requires bearer authentication")
        if self.adapter in NO_AUTH_ONLY_ADAPTERS and self.auth_kind != "none":
            raise ValueError(f"adapter {self.adapter} does not accept credentials")
        if self.auth_kind == "none" and (self.credential_ref or self.api_key):
            raise ValueError("credentials require a non-none auth_kind")
        if self.adapter == "openai":
            options = dict(self.options)
            api_variant = options.get("api_variant")
            if api_variant is not None and (
                not isinstance(api_variant, str)
                or api_variant not in OPENAI_API_VARIANTS
            ):
                raise ValueError(
                    "openai api_variant must be responses or "
                    "openai_chat_completions"
                )
            normalized_base_url = self.base_url.rstrip("/").lower()
            if normalized_base_url == VOLCENGINE_CODING_OPENAI_BASE_URL:
                options["api_variant"] = "openai_chat_completions"
            elif api_variant is None:
                options["api_variant"] = (
                    "responses"
                    if normalized_base_url == OFFICIAL_OPENAI_BASE_URL
                    else "openai_chat_completions"
                )
            self.options = options
        if self.api_key and (
            self.api_key != self.api_key.strip()
            or any(character.isspace() for character in self.api_key)
        ):
            raise ValueError("api_key cannot contain whitespace")
        if (
            self.credential_ref
            and re.fullmatch(
                r"env:[A-Za-z_][A-Za-z0-9_]*",
                self.credential_ref,
            )
            is None
        ):
            raise ValueError(
                "credential_ref must identify an environment variable as env:NAME"
            )
        if self.credential_ref:
            environment_name = self.credential_ref.removeprefix("env:")
            allowed_names = OFFICIAL_CREDENTIAL_ENV_BY_ADAPTER.get(
                self.adapter,
                set(),
            )
            adapter_prefix = (
                "YICHEN_LLM_"
                + re.sub(
                    r"[^A-Za-z0-9]",
                    "_",
                    self.adapter.upper(),
                )
                + "_"
            )
            if (
                environment_name not in allowed_names
                and not environment_name.startswith(adapter_prefix)
            ):
                raise ValueError(
                    "credential_ref must use the adapter's official environment "
                    f"variable or the {adapter_prefix} namespace"
                )
        if self.base_url and not (
            self.adapter == "llama_cpp" and self.base_url == "local://llama.cpp"
        ):
            parsed_url = urlparse(self.base_url)
            if (
                parsed_url.scheme not in {"http", "https", "ws", "wss"}
                or not parsed_url.hostname
                or parsed_url.username is not None
                or parsed_url.password is not None
                or bool(parsed_url.query)
                or bool(parsed_url.fragment)
            ):
                raise ValueError(
                    "base_url must be an HTTP(S)/WS(S) URL without userinfo, query, "
                    "or fragment"
                )
            if (
                self.auth_kind == "bearer"
                and parsed_url.scheme in {"http", "ws"}
                and not _is_loopback_hostname(parsed_url.hostname)
            ):
                raise ValueError(
                    "bearer credentials require HTTPS/WSS unless base_url is loopback"
                )
        if self.enabled and not self.models:
            raise ValueError(
                f"enabled channel {self.channel_id} must define at least one model"
            )
        if self.adapter == "local_placeholder":
            for model in self.models:
                expected_operation = MANAGED_LOCAL_SPEECH_MODELS.get(model.model_id)
                if (
                    expected_operation is None
                    or model.operations != {expected_operation}
                ):
                    raise ValueError(
                        "local_placeholder is the managed local speech channel and "
                        "accepts only the bundled SenseVoice or VITS model"
                    )
        if self.enabled and self.options.get("configuration_state") in {
            "missing_model",
            "unavailable",
        }:
            raise ValueError(
                f"channel {self.channel_id} is not available for activation"
            )
        ids = [model.model_id for model in self.models]
        if len(ids) != len(set(ids)):
            raise ValueError(f"duplicate model_id in channel {self.channel_id}")
        reserved_headers = {
            "authorization",
            "api-key",
            "proxy-authorization",
            "host",
            "content-length",
            "transfer-encoding",
            "x-api-key",
        }
        invalid_headers = sorted(
            name
            for name in self.headers
            if name.strip().lower() in reserved_headers
            or _credential_like_header_name(name)
        )
        if invalid_headers:
            raise ValueError(
                "channel headers cannot override transport credentials or framing: "
                + ", ".join(invalid_headers)
            )
        if any(not name.strip() for name in self.headers):
            raise ValueError("channel header names cannot be empty")
        if _contains_plaintext_credential_field(self.options):
            raise ValueError("channel options cannot contain plaintext credentials")
        return self


def _is_loopback_hostname(hostname: str) -> bool:
    if hostname.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(hostname).is_loopback
    except ValueError:
        return False


class RejectedModelSummary(BaseModel):
    model_id: str | None = Field(default=None, max_length=256)
    provider_model: str | None = Field(default=None, max_length=256)
    operations: list[str] = Field(default_factory=list, max_length=128)
    capabilities: list[str] = Field(default_factory=list, max_length=128)


class RejectedChannelSummary(BaseModel):
    channel_id: str | None = Field(default=None, max_length=128)
    provider_id: str | None = Field(default=None, max_length=128)
    adapter: str | None = Field(default=None, max_length=124)
    enabled: Literal[False] = False
    base_url: str = Field(default="", max_length=2048)
    auth_kind: Literal["none", "bearer"] | None = None
    max_concurrent: int | None = Field(default=None, ge=1, le=32)
    models: list[RejectedModelSummary] = Field(default_factory=list, max_length=128)


class RejectedChannelRecord(BaseModel):
    reason: Literal[
        "channel_not_an_object",
        "channel_id_missing",
        "channel_id_invalid_unicode",
        "channel_id_duplicate",
        "channel_config_invalid",
        "channel_id_collision",
    ]
    channel: RejectedChannelSummary | None


class ChannelsConfig(BaseModel):
    schema_version: str = "1.0"
    channels: list[ChannelConfig]
    catalog_revision: int = Field(default=1, ge=1)
    credential_generations: dict[str, int] = Field(default_factory=dict)
    channel_generations: dict[str, int] = Field(default_factory=dict)
    # Unlike the public definition generation, this epoch survives ordinary edits.
    channel_authority_generations: dict[str, int] = Field(default_factory=dict, exclude_if=lambda value: not value)
    management_receipts: dict[str, dict[str, Any]] = Field(default_factory=dict, max_length=128)
    migration_records: dict[str, dict[str, Any]] = Field(default_factory=dict, max_length=16)
    rejected_channels: list[RejectedChannelRecord] = Field(
        default_factory=list,
        max_length=256,
        exclude_if=lambda value: not value,
    )

    @model_validator(mode="after")
    def unique_channels(self) -> "ChannelsConfig":
        ids = [channel.channel_id for channel in self.channels]
        if len(ids) != len(set(ids)):
            raise ValueError("duplicate channel_id")
        if any(generation < 0 for generations in (self.credential_generations, self.channel_generations)
               for generation in generations.values()):
            raise ValueError("invalid channel credential generation")
        return self


class RetrySettings(BaseModel):
    timeout_seconds: float = Field(default=600, gt=0, le=1800)
    timeout_is_hard_ceiling: bool = False
    timeout_is_fixed_budget: bool = False
    total_timeout_seconds: float | None = Field(default=None, gt=0, le=86_400)
    max_retries: int = Field(default=2, ge=0)
    retry_interval_seconds: float = Field(default=2, ge=0)
    max_reconnects: int = Field(default=1, ge=0)


class MediaSettings(BaseModel):
    allowed_local_roots: list[str] = Field(
        default_factory=lambda: ["./uploads", "./artifacts"]
    )
    max_inline_bytes: int = Field(default=5 * 1024 * 1024, gt=0)
    artifact_dir: str = "./artifacts"
    download_timeout_seconds: float = Field(default=60, gt=0)


class RuntimeConfig(BaseModel):
    schema_version: str = "1.0"
    worker_threads: int = Field(default=8, ge=1)
    input_queue_size: int = Field(default=1000, ge=1)
    output_queue_size: int = Field(default=0, ge=0)
    coordinator_interval_seconds: float = Field(default=0.02, gt=0)
    blocked_task_seconds: float = Field(default=120, gt=0)
    recovery_snapshot_path: str = "./runtime_state/llm_recovery.json"
    retry: RetrySettings = Field(default_factory=RetrySettings)
    media: MediaSettings = Field(default_factory=MediaSettings)


class DebugConfig(BaseModel):
    schema_version: str = "1.0"
    level: Literal["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"] = "INFO"
    console: bool = True
    jsonl_path: str | None = "./logs/llm_core.jsonl"
    include_prompt_content: bool = False


class ErrorInfo(BaseModel):
    code: str
    module: str
    message: str
    retryable: bool = False
    details: dict[str, Any] = Field(default_factory=dict)


class UsageInfo(BaseModel):
    input_tokens: int | None = None
    output_tokens: int | None = None
    total_tokens: int | None = None
    provider_usage: dict[str, Any] = Field(default_factory=dict)


class TimingInfo(BaseModel):
    submitted_at: datetime
    started_at: datetime | None = None
    first_event_at: datetime | None = None
    completed_at: datetime | None = None
    queue_seconds: float | None = None
    total_seconds: float | None = None


class LLMEvent(BaseModel):
    schema_version: str = "1.0"
    event_type: EventType
    task_id: str
    request_id: str
    trace_id: str | None = None
    reply_to: Any = None
    route: LLMRoute
    operation: Operation
    sequence: int = Field(ge=1)
    attempt: int = Field(ge=1)
    timestamp: datetime = Field(default_factory=utc_now)
    data: dict[str, Any] = Field(default_factory=dict)
    artifacts: list[MediaAsset] = Field(default_factory=list)
    usage: UsageInfo | None = None
    timing: TimingInfo
    error: ErrorInfo | None = None


class TaskRecord(BaseModel):
    task_id: str = Field(default_factory=lambda: uuid4().hex)
    request: LLMRequest
    generation: int = 1
    status: TaskStatus = TaskStatus.QUEUED
    attempt: int = 1
    sequence: int = 0
    submitted_at: datetime = Field(default_factory=utc_now)
    started_at: datetime | None = None
    first_event_at: datetime | None = None
    provider_state: dict[str, Any] = Field(default_factory=dict)
    private_owner: bool = Field(default=False, exclude=True)
