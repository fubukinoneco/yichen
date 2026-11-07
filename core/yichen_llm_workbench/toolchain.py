from __future__ import annotations

import hashlib
import json
import math
import queue
import re
import threading
import time
from collections.abc import Mapping
from dataclasses import dataclass, field, replace
from types import MappingProxyType
from typing import Any, Callable, Literal, Protocol
from urllib.parse import urlsplit

from .contracts import (
    ChannelConfig,
    DEFAULT_WORKBENCH_BASE_PROMPT,
    DEFAULT_WORKBENCH_TOOL_CALL_LIMIT,
    INTERNAL_NATIVE_WEB_SEARCH_KEY,
    INTERNAL_NATIVE_TOOL_STATE_KEY,
    INTERNAL_AGENT_DEADLINE_KEY,
    INTERNAL_RUN_STAGE_KEY,
    JobRequest,
    LOCAL_LLAMA_ADAPTER,
    ModelSpec,
    Operation,
    WebSearchRequest,
    WorkbenchExecutionPolicy,
    WorkbenchSettingsConfig,
    native_web_search_kind,
)
from .execution_transcript import ExecutionEventSink, ExecutionTranscriptRecorder
from .providers import ProviderExecutionError
from .search import WebSearchError, WebSearchService
from .tool_package import (
    MAX_PACKAGES_PER_REQUEST,
    TOOL_PACKAGE_ID_PATTERN,
    ToolArgumentValidationError,
    ToolPackageManifest,
    ToolPackageRef,
    ToolPackageTool,
    package_tool_completion_satisfied,
    package_tool_declares_run_completion,
    validate_package_tool_arguments,
)


TOOL_PROTOCOL_VERSION = "yichen-workbench-dynamic-tools.v4"
TOOL_REQUEST_MARKER = "WORKBENCH_TOOL_REQUEST"
TASK_COMPLETE_MARKER = "WORKBENCH_TASK_COMPLETE"
MAX_NATIVE_TOOL_CALLS_PER_TURN = 1
MIN_PROVIDER_REQUEST_TIMEOUT_MS = 5_000
WEB_SEARCH_CONTRACT_VERSION = "yichen-workbench-web-search.v1"
LOCAL_MODEL_ADAPTERS = frozenset({"ollama", LOCAL_LLAMA_ADAPTER})
REMOTE_CHAT_COMPLETIONS_ADAPTERS = frozenset(
    {"openai", "deepseek", "qwen", "glm", "volcengine"}
)
MAX_TOOL_CALLS_PER_STEP = 64
MAX_PACKAGE_TOOL_CALLS = 256
MAX_RESEARCH_STEPS = 3
MAX_SESSION_SNAPSHOTS = 256
MAX_SESSION_BYTES = 524_288
MAX_TOOL_RESULT_BYTES = 65_536
MAX_ARTIFACTS = 16
MAX_ARTIFACT_BYTES = 262_144
MAX_TOTAL_ARTIFACT_BYTES = 524_288
MAX_TOOL_SCHEMA_BYTES = 8_192
MAX_REGISTERED_TOOLS = 32
MAX_TOOL_CATALOG_BYTES = 65_536
_EPHEMERAL_NATIVE_REPAIR_KEY = "_workbench_ephemeral_native_repair"
_OPEN_NATIVE_REJECTION_KEY = "_workbench_open_native_rejection"
_CURRENT_TASK_MESSAGE_KEY = "_workbench_current_task_message"
_CONTINUATION_HINT_MESSAGE_KEY = "_workbench_continuation_hint_message"
_NATIVE_REPAIR_PROTOCOL = "yichen.workbench.native_tool_repair.v1"
_NATIVE_REJECTION_MARKER = "WORKBENCH_TOOL_REJECTION"


class _InvalidModelJson(ValueError):
    pass


class _NonFiniteJsonConstant(_InvalidModelJson):
    pass


class _DuplicateJsonKey(_InvalidModelJson):
    pass


class _JsonNestingTooDeep(_InvalidModelJson):
    pass


def _reject_nonfinite_json_constant(_value: str) -> Any:
    raise _NonFiniteJsonConstant("non-finite JSON constants are forbidden")


def _parse_finite_json_float(value: str) -> float:
    parsed = float(value)
    if not math.isfinite(parsed):
        raise _NonFiniteJsonConstant("non-finite JSON numbers are forbidden")
    return parsed


def _unique_json_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    value: dict[str, Any] = {}
    for key, item in pairs:
        if key in value:
            raise _DuplicateJsonKey("duplicate JSON object keys are forbidden")
        value[key] = item
    return value


_STRICT_JSON_DECODER = json.JSONDecoder(
    parse_constant=_reject_nonfinite_json_constant,
    parse_float=_parse_finite_json_float,
    object_pairs_hook=_unique_json_object,
)


def _strict_json_loads(value: str) -> Any:
    stripped = value.strip()
    if not stripped:
        raise _InvalidModelJson("empty JSON is forbidden")
    try:
        parsed, end = _STRICT_JSON_DECODER.raw_decode(stripped)
    except RecursionError as error:
        raise _JsonNestingTooDeep("JSON nesting is too deep") from error
    if stripped[end:].strip():
        raise _InvalidModelJson("trailing JSON content is forbidden")
    return parsed


def _validate_model_json_value(value: Any) -> None:
    pending: list[tuple[Any, int]] = [(value, 0)]
    seen_containers: set[int] = set()
    while pending:
        item, depth = pending.pop()
        if item is None or isinstance(item, (bool, int, str)):
            continue
        if isinstance(item, float):
            if not math.isfinite(item):
                raise _NonFiniteJsonConstant("non-finite JSON numbers are forbidden")
            continue
        if not isinstance(item, (list, dict)):
            raise _InvalidModelJson("model arguments contain a non-JSON value")
        if depth >= 128:
            raise _JsonNestingTooDeep(
                "model arguments exceed the JSON nesting limit"
            )
        identity = id(item)
        if identity in seen_containers:
            raise _InvalidModelJson("cyclic or aliased JSON containers are forbidden")
        seen_containers.add(identity)
        if isinstance(item, list):
            pending.extend((child, depth + 1) for child in item)
            continue
        for key, child in item.items():
            if not isinstance(key, str):
                raise _InvalidModelJson("JSON object keys must be strings")
            pending.append((child, depth + 1))


def _model_json_error_reason(error: BaseException) -> str:
    if isinstance(error, _NonFiniteJsonConstant):
        return "nonfinite_json_constant"
    if isinstance(error, _DuplicateJsonKey):
        return "duplicate_json_key"
    if isinstance(error, (_JsonNestingTooDeep, RecursionError)):
        return "json_nesting_too_deep"
    return "invalid_json"


def _native_arguments_error_reason(error: BaseException) -> str:
    reason = _model_json_error_reason(error)
    return {
        "nonfinite_json_constant": "arguments_json_nonfinite",
        "duplicate_json_key": "arguments_json_duplicate_key",
        "json_nesting_too_deep": "arguments_json_nesting_too_deep",
        "invalid_json": "arguments_json_invalid",
    }[reason]


ToolArgumentValidator = Callable[[dict[str, Any]], Any]
ToolHandler = Callable[[Any, "WorkbenchToolContext"], "ToolExecutionResult"]
ToolAvailability = Callable[["WorkbenchToolContext"], bool]
_ToolBusinessCorrection = tuple[dict[str, Any], str]


def _native_tools_supported(channel: ChannelConfig) -> bool:
    return channel.adapter in REMOTE_CHAT_COMPLETIONS_ADAPTERS


def _provider_rejected_native_tool_interface(error: ProviderExecutionError) -> bool:
    if (
        error.code != "llm.provider_request_failed"
        or error.status_code not in {400, 404, 405, 422}
    ):
        return False
    return re.search(
        r"\b(?:tools?|tool_calls?|tool_choice|functions?|function_calls?|"
        r"function_calling|parallel_tool_calls)\b",
        error.message,
        flags=re.IGNORECASE,
    ) is not None


def _native_function_name_is_safe(value: Any) -> bool:
    """Return whether a tool name is safe on the provider-native wire.

    Tool packages intentionally support a broader, stable manifest namespace.
    Native providers do not consistently accept dotted or longer names, so the
    caller must fall back to the text protocol before exposing such a catalog.
    """

    return (
        isinstance(value, str)
        and re.fullmatch(r"[a-z][a-z0-9_-]{0,63}", value) is not None
    )


def _detached_json(value: Any) -> Any:
    if isinstance(value, Mapping):
        return {str(key): _detached_json(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_detached_json(item) for item in value]
    return value


def _native_tool_definitions(
    registry_snapshot: Any,
    package_tools: list[tuple[str, ToolPackageTool]],
) -> list[dict[str, Any]] | None:
    names = [tool.name for tool in registry_snapshot.tools]
    names.extend(tool.name for _package_id, tool in package_tools)
    if any(not _native_function_name_is_safe(name) for name in names):
        return None
    definitions: list[dict[str, Any]] = []
    for tool in registry_snapshot.tools:
        definitions.append(
            {
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": _detached_json(tool.argument_schema),
                },
            }
        )
    for _package_id, tool in package_tools:
        definitions.append(
            {
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": _detached_json(tool.argument_schema),
                },
            }
        )
    return definitions


def _native_call_to_tool_request(call: Any) -> dict[str, Any]:
    if not isinstance(call, dict):
        raise ProviderExecutionError(
            "llm.tool_request_invalid",
            "provider returned a malformed native tool call",
            protocol_correction_details=({"reason_code": "native_call_not_object"},),
        )
    function = call.get("function")
    if isinstance(function, dict):
        name = function.get("name") or call.get("name") or call.get("tool")
        arguments = (
            call.get("arguments") if "arguments" in call else function.get("arguments")
        )
    else:
        name = call.get("name") or call.get("tool")
        arguments = call.get("arguments")
    call_id = call.get("call_id") or call.get("id")
    if not _native_function_name_is_safe(name):
        raise ProviderExecutionError(
            "llm.tool_request_invalid",
            "provider returned a native tool call without a valid function name",
            protocol_correction_details=({"reason_code": "native_tool_name_invalid"},),
        )
    if not isinstance(call_id, str) or not call_id or len(call_id) > 128:
        raise ProviderExecutionError(
            "llm.tool_request_invalid",
            "provider returned a native tool call without a valid call id",
            protocol_correction_details=(
                {
                    "reason_code": "native_call_id_invalid",
                    "tool_name": _safe_tool_name(name),
                },
            ),
        )
    if isinstance(arguments, str):
        try:
            arguments = _strict_json_loads(arguments)
        except (ValueError, RecursionError) as error:
            raise ProviderExecutionError(
                "llm.tool_arguments_invalid",
                "native tool arguments were not valid JSON",
                protocol_correction_details=(
                    {
                        "reason_code": _native_arguments_error_reason(error),
                        "tool_name": _safe_tool_name(name),
                    },
                ),
            ) from None
    if not isinstance(arguments, dict):
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "native tool arguments must be one JSON object",
            protocol_correction_details=(
                {
                    "reason_code": "arguments_object_required",
                    "tool_name": _safe_tool_name(name),
                },
            ),
        )
    try:
        _validate_model_json_value(arguments)
    except _InvalidModelJson as error:
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "native tool arguments were not canonical finite JSON",
            protocol_correction_details=(
                {
                    "reason_code": _native_arguments_error_reason(error),
                    "tool_name": _safe_tool_name(name),
                },
            ),
        ) from None
    return {
        "call_id": call_id,
        "tool": name,
        "arguments": arguments,
    }


def _freeze_json(value: Any) -> Any:
    if isinstance(value, dict):
        return MappingProxyType(
            {str(key): _freeze_json(item) for key, item in value.items()}
        )
    if isinstance(value, list):
        return tuple(_freeze_json(item) for item in value)
    return value


class ToolchainProvider(Protocol):
    def execute(self, request: JobRequest, model: ModelSpec) -> dict[str, Any]: ...


class ResourceStage1HostToolGatewayError(RuntimeError):
    """One safe, host-originated failure from a Stage 1 fixed tool."""

    def __init__(self, code: str, *, retryable: bool) -> None:
        super().__init__(code)
        self.code = code
        self.retryable = retryable


class TrustedToolExposureProvider(Protocol):
    """Resolve host-authorized tool groups for one opaque Workbench job."""

    def active_exposure_scopes(self, job_id: str) -> tuple[str, ...]: ...


class ToolPackageResolver(Protocol):
    """Resolve caller-supplied logical package references."""

    def resolve_tool_packages(
        self,
        refs: tuple[ToolPackageRef, ...],
    ) -> tuple[ToolPackageManifest, ...]: ...


class PackageHostToolGateway(TrustedToolExposureProvider, Protocol):
    """Host callback gateway selected by a package tool's ``host_operation``."""

    def is_available(self, job_id: str) -> bool: ...

    def execute_package_tool(
        self,
        *,
        job_id: str,
        handler_ref: str,
        arguments: Any,
        timeout_ms: int,
    ) -> dict[str, Any]: ...


@dataclass(frozen=True, slots=True)
class ToolExecutionResult:
    result: dict[str, Any]
    status: str = "succeeded"
    query: str | None = None
    source_ids: tuple[str, ...] = ()
    result_count: int | None = None
    error_code: str | None = None


@dataclass(frozen=True, slots=True)
class RegisteredTool:
    """One trusted Workbench-owned tool registration."""

    name: str
    version: str
    description: str
    argument_schema: Mapping[str, Any]
    validate_arguments: ToolArgumentValidator
    handler: ToolHandler
    available_when: ToolAvailability
    availability_key: str
    origin: str
    authorization: str
    sandbox: str
    effect_scope: Literal["read_only", "workbench_state"]
    max_calls_per_step: int
    timeout_ms: int
    max_result_bytes: int
    provided_capabilities: tuple[str, ...] = ()
    exposure_scope: str | None = None
    exposure_planning_hint: str | None = None
    activation_instruction: str | None = None
    activation_when: ToolAvailability | None = None
    activation_key: str | None = None

    def __post_init__(self) -> None:
        if re.fullmatch(r"[a-z][a-z0-9_]{0,63}", self.name) is None:
            raise ValueError("registered tool name is invalid")
        if re.fullmatch(r"[1-9][0-9]*(?:\.[0-9]+){1,2}", self.version) is None:
            raise ValueError("registered tool version is invalid")
        if (
            not self.description
            or self.description != self.description.strip()
            or len(self.description) > 1_024
            or any(
                marker in self.description
                for marker in ("WORKBENCH_", TOOL_PROTOCOL_VERSION)
            )
        ):
            raise ValueError("registered tool description is invalid")
        if (
            not isinstance(self.argument_schema, Mapping)
            or self.argument_schema.get("type") != "object"
            or not isinstance(self.argument_schema.get("properties"), Mapping)
            or self.argument_schema.get("additionalProperties") is not False
        ):
            raise ValueError("registered tool argument schema must be a closed object")
        try:
            encoded_schema = json.dumps(
                _detached_json(self.argument_schema),
                ensure_ascii=True,
                sort_keys=True,
                separators=(",", ":"),
                allow_nan=False,
            ).encode("utf-8")
        except (TypeError, ValueError) as error:
            raise ValueError("registered tool argument schema is invalid") from error
        if len(encoded_schema) > MAX_TOOL_SCHEMA_BYTES:
            raise ValueError("registered tool argument schema is too large")
        if not callable(self.validate_arguments) or not callable(self.handler):
            raise ValueError("registered tool validator and handler must be callable")
        if not callable(self.available_when):
            raise ValueError("registered tool availability must be callable")
        for label, value in (
            ("availability_key", self.availability_key),
            ("origin", self.origin),
            ("authorization", self.authorization),
            ("sandbox", self.sandbox),
        ):
            if (
                not value
                or len(value) > 128
                or re.fullmatch(r"[a-z][a-z0-9_.-]*", value) is None
            ):
                raise ValueError(f"registered tool {label} is invalid")
        if self.effect_scope not in {"read_only", "workbench_state"}:
            raise ValueError(
                "registered tools may not own external effects; use a managed "
                "tool-package host gateway"
            )
        if not 1 <= self.max_calls_per_step <= MAX_PACKAGE_TOOL_CALLS:
            raise ValueError("registered tool call budget is invalid")
        if not 1 <= self.timeout_ms <= 600_000:
            raise ValueError("registered tool timeout is invalid")
        if not 1 <= self.max_result_bytes <= MAX_TOOL_RESULT_BYTES:
            raise ValueError("registered tool result budget is invalid")
        normalized_capabilities = tuple(sorted(set(self.provided_capabilities)))
        if normalized_capabilities != self.provided_capabilities or any(
            not capability
            or len(capability) > 64
            or re.fullmatch(r"[a-z0-9_]+", capability) is None
            for capability in normalized_capabilities
        ):
            raise ValueError("registered tool provided capabilities are invalid")
        if self.exposure_scope is not None and (
            not self.exposure_scope
            or len(self.exposure_scope) > 128
            or re.fullmatch(r"[a-z][a-z0-9_.-]*", self.exposure_scope) is None
        ):
            raise ValueError("registered tool exposure scope is invalid")
        if self.exposure_planning_hint is not None and (
            self.exposure_scope is None
            or not self.exposure_planning_hint
            or self.exposure_planning_hint != self.exposure_planning_hint.strip()
            or len(self.exposure_planning_hint) > 2_048
            or any(
                marker in self.exposure_planning_hint
                for marker in ("WORKBENCH_", TOOL_PROTOCOL_VERSION)
            )
        ):
            raise ValueError("registered tool exposure planning hint is invalid")
        if self.activation_instruction is not None and (
            not self.activation_instruction
            or self.activation_instruction != self.activation_instruction.strip()
            or len(self.activation_instruction) > 2_048
            or any(
                marker in self.activation_instruction
                for marker in ("WORKBENCH_", TOOL_PROTOCOL_VERSION)
            )
        ):
            raise ValueError("registered tool activation instruction is invalid")
        activation_fields = (
            self.activation_instruction,
            self.activation_when,
            self.activation_key,
        )
        if any(value is not None for value in activation_fields):
            if (
                self.activation_instruction is None
                or not callable(self.activation_when)
                or self.activation_key is None
                or len(self.activation_key) > 128
                or re.fullmatch(r"[a-z][a-z0-9_.-]*", self.activation_key) is None
            ):
                raise ValueError("registered tool activation metadata is incomplete")

    def catalog_record(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "version": self.version,
            "description": self.description,
            "argument_schema": _detached_json(self.argument_schema),
            "availability_key": self.availability_key,
            "origin": self.origin,
            "authorization": self.authorization,
            "sandbox": self.sandbox,
            "effect_scope": self.effect_scope,
            "max_calls_per_step": self.max_calls_per_step,
            "timeout_ms": self.timeout_ms,
            "max_result_bytes": self.max_result_bytes,
            "provided_capabilities": list(self.provided_capabilities),
            "exposure_scope": self.exposure_scope,
            "exposure_planning_hint": self.exposure_planning_hint,
            "activation_instruction": self.activation_instruction,
            "activation_key": self.activation_key,
        }


@dataclass(frozen=True, slots=True)
class ToolRegistrySnapshot:
    registry_digest: str
    digest: str
    tools: tuple[RegisteredTool, ...]

    def by_name(self) -> dict[str, RegisteredTool]:
        return {tool.name: tool for tool in self.tools}


@dataclass(frozen=True, slots=True)
class WorkbenchExecutionProfile:
    base_prompt: str
    default_tool_call_limit: int
    execution_policy: WorkbenchExecutionPolicy
    registry_digest: str
    tool_protocol: str
    fingerprint: str


class WorkbenchToolRegistry:
    """Startup-only registry; public Workbench requests cannot reach it."""

    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._tools: dict[str, RegisteredTool] = {}
        self._digest: str | None = None

    def register(self, tool: RegisteredTool) -> None:
        canonical_schema = json.loads(
            json.dumps(
                _detached_json(tool.argument_schema),
                ensure_ascii=True,
                sort_keys=True,
                separators=(",", ":"),
                allow_nan=False,
            )
        )
        stored = replace(
            tool,
            argument_schema=_freeze_json(canonical_schema),
        )
        with self._lock:
            if self._digest is not None:
                raise RuntimeError("workbench tool registry is frozen")
            if stored.name in self._tools:
                raise ValueError(f"registered tool is duplicated: {stored.name}")
            scope_hints = {
                registered.exposure_planning_hint
                for registered in self._tools.values()
                if registered.exposure_scope == stored.exposure_scope
                and registered.exposure_planning_hint is not None
            }
            if (
                stored.exposure_planning_hint is not None
                and scope_hints
                and stored.exposure_planning_hint not in scope_hints
            ):
                raise ValueError(
                    "registered tools in one exposure scope must share one planning hint"
                )
            if len(self._tools) >= MAX_REGISTERED_TOOLS:
                raise ValueError("workbench tool registry reached its tool limit")
            self._tools[stored.name] = stored

    def freeze(self) -> str:
        with self._lock:
            if self._digest is None:
                catalog = [
                    self._tools[name].catalog_record() for name in sorted(self._tools)
                ]
                encoded = json.dumps(
                    catalog,
                    ensure_ascii=True,
                    sort_keys=True,
                    separators=(",", ":"),
                    allow_nan=False,
                ).encode("utf-8")
                if len(encoded) > MAX_TOOL_CATALOG_BYTES:
                    raise ValueError("workbench tool registry catalog is too large")
                self._digest = hashlib.sha256(encoded).hexdigest()
            return self._digest

    @property
    def digest(self) -> str:
        with self._lock:
            if self._digest is None:
                raise RuntimeError("workbench tool registry is not frozen")
            return self._digest

    @property
    def provided_capabilities(self) -> frozenset[str]:
        with self._lock:
            if self._digest is None:
                raise RuntimeError("workbench tool registry is not frozen")
            return frozenset(
                capability
                for tool in self._tools.values()
                for capability in tool.provided_capabilities
            )

    def snapshot(
        self,
        context: "WorkbenchToolContext",
    ) -> ToolRegistrySnapshot:
        with self._lock:
            if self._digest is None:
                raise RuntimeError("workbench tool registry is not frozen")
            digest = self._digest
            tools = tuple(self._tools[name] for name in sorted(self._tools))
        available = tuple(tool for tool in tools if self.is_available(tool, context))
        snapshot_bytes = json.dumps(
            {
                "registry_digest": digest,
                "tools": [tool.catalog_record() for tool in available],
            },
            ensure_ascii=True,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
        return ToolRegistrySnapshot(
            registry_digest=digest,
            digest=hashlib.sha256(snapshot_bytes).hexdigest(),
            tools=available,
        )

    @staticmethod
    def is_available(
        tool: RegisteredTool,
        context: "WorkbenchToolContext",
    ) -> bool:
        if (
            tool.exposure_scope is not None
            and tool.exposure_scope not in context.active_exposure_scopes
        ):
            return False
        return bool(tool.available_when(context))

    def activation_instructions(
        self,
        context: "WorkbenchToolContext",
    ) -> tuple[str, ...]:
        with self._lock:
            if self._digest is None:
                raise RuntimeError("workbench tool registry is not frozen")
            tools = tuple(self._tools[name] for name in sorted(self._tools))
        return tuple(
            tool.activation_instruction
            for tool in tools
            if tool.activation_instruction is not None
            and tool.activation_when is not None
            and (
                tool.exposure_scope is None
                or tool.exposure_scope in context.active_exposure_scopes
            )
            and tool.activation_when(context)
        )

    def exposure_planning_hints(
        self,
        context: "WorkbenchToolContext",
    ) -> tuple[str, ...]:
        with self._lock:
            if self._digest is None:
                raise RuntimeError("workbench tool registry is not frozen")
            tools = tuple(self._tools[name] for name in sorted(self._tools))
        hints_by_scope: dict[str, str] = {}
        for tool in tools:
            scope = tool.exposure_scope
            hint = tool.exposure_planning_hint
            if (
                scope is None
                or hint is None
                or scope not in context.active_exposure_scopes
            ):
                continue
            hints_by_scope[scope] = hint
        return tuple(hints_by_scope[scope] for scope in sorted(hints_by_scope))

    def catalog_payload(self) -> dict[str, Any]:
        """Return detached metadata only; handlers and registry mutation stay private."""

        with self._lock:
            if self._digest is None:
                raise RuntimeError("workbench tool registry is not frozen")
            digest = self._digest
            catalog = [
                self._tools[name].catalog_record() for name in sorted(self._tools)
            ]
        return {
            "schema_version": "1.0",
            "protocol": TOOL_PROTOCOL_VERSION,
            "digest": digest,
            "tools": json.loads(
                json.dumps(
                    catalog,
                    ensure_ascii=True,
                    sort_keys=True,
                    separators=(",", ":"),
                    allow_nan=False,
                )
            ),
        }


@dataclass(slots=True)
class _SessionSnapshot:
    job_id: str
    step_id: str
    route_signature: tuple[str, str, str | None]
    execution_profile: WorkbenchExecutionProfile
    required_capabilities: tuple[str, ...]
    features: dict[str, bool]
    search_transport: Literal["not_requested", "workbench_local", "provider_native"]
    native_web_search_kind: str | None
    system_messages: tuple[str, ...]
    messages: list[dict[str, Any]]
    task_files: dict[str, dict[str, str]]
    tool_package_refs: tuple[ToolPackageRef, ...]
    sources: dict[str, dict[str, str]]
    receipts: list[dict[str, Any]]
    artifacts: dict[str, dict[str, Any]]
    depth: int
    tool_budget: int | None = None
    text_tool_protocol: bool = False
    deadline_at_monotonic: float | None = None
    step_usage: dict[str, Any] | None = None
    step_tool_requests: int = 0
    last_tool_failure_fingerprint: str | None = None
    protocol_corrections_total: int = 0
    tool_rejections_total: int = 0
    consecutive_tool_rejections: int = 0
    tool_rejection_fingerprint_counts: dict[str, int] = field(default_factory=dict)
    consecutive_no_progress: int = 0
    consecutive_unexecuted_turns: int = 0
    last_no_progress_fingerprint: str | None = None
    updated_at: float = field(default_factory=time.monotonic)


@dataclass(slots=True)
class _StepContext:
    parent_key: str | None
    snapshot: _SessionSnapshot
    reserved_child_key: str | None


@dataclass(slots=True)
class WorkbenchToolContext:
    """Internal capability view passed only to registered Workbench handlers."""

    snapshot: _SessionSnapshot
    local_model: bool
    required_capabilities: tuple[str, ...]
    features: dict[str, bool]
    search_transport: Literal["not_requested", "workbench_local", "provider_native"]
    cancellation: threading.Event
    active_exposure_scopes: frozenset[str]
    package_manifests: tuple[ToolPackageManifest, ...] = ()


def effective_workbench_capabilities(
    channel: ChannelConfig,
    model: ModelSpec,
) -> set[str]:
    capabilities = set(model.capabilities)
    # Workbench owns the search contract even when its execution is substituted
    # with a provider-native implementation.
    capabilities.discard("web_search")
    capabilities.add("web_search")
    return capabilities


def _search_execution_plan(
    channel: ChannelConfig,
    features: dict[str, bool],
) -> tuple[
    Literal["not_requested", "workbench_local", "provider_native"],
    str | None,
]:
    if features.get("web_search") is not True:
        return "not_requested", None
    kind = native_web_search_kind(channel)
    if channel.native_web_search_enabled and kind is not None:
        return "provider_native", kind
    return "workbench_local", None


class BuiltinToolchain:
    """Versioned registry-driven tool loop owned entirely by the Workbench."""

    def __init__(
        self,
        web_search_service: WebSearchService,
        *,
        registry: WorkbenchToolRegistry | None = None,
        trusted_tool_exposure_providers: tuple[TrustedToolExposureProvider, ...] = (),
        tool_package_resolver: ToolPackageResolver | None = None,
        package_host_gateways: dict[str, PackageHostToolGateway] | None = None,
        extra_provided_capabilities: tuple[str, ...] = (),
        base_prompt: str = DEFAULT_WORKBENCH_BASE_PROMPT,
        default_tool_call_limit: int = DEFAULT_WORKBENCH_TOOL_CALL_LIMIT,
        execution_policy: WorkbenchExecutionPolicy | None = None,
    ) -> None:
        self._web_search_service = web_search_service
        providers = list(trusted_tool_exposure_providers)
        self._tool_package_resolver = tool_package_resolver
        package_host_gateways = dict(package_host_gateways or {})
        self._package_host_gateways = package_host_gateways
        for gateway in package_host_gateways.values():
            if all(provider is not gateway for provider in providers):
                providers.append(gateway)
        self._trusted_tool_exposure_providers = tuple(providers)
        self._extra_provided_capabilities = tuple(
            sorted(set(extra_provided_capabilities))
        )
        self._lock = threading.RLock()
        self._snapshots: dict[str, _SessionSnapshot] = {}
        self._reserved_children: dict[str, str] = {}
        self._registry = registry or WorkbenchToolRegistry()
        self._register_builtin_tools()
        self._registry.freeze()
        self._execution_profile = _build_execution_profile(
            base_prompt,
            default_tool_call_limit,
            execution_policy or WorkbenchExecutionPolicy(),
            self._registry.digest,
        )

    @property
    def registry_digest(self) -> str:
        return self._registry.digest

    @property
    def execution_profile(self) -> WorkbenchExecutionProfile:
        with self._lock:
            return self._execution_profile

    def update_execution_settings(
        self,
        *,
        base_prompt: str,
        default_tool_call_limit: int,
        execution_policy: WorkbenchExecutionPolicy | None = None,
    ) -> WorkbenchExecutionProfile:
        resolved_policy = execution_policy or self.execution_profile.execution_policy
        profile = _build_execution_profile(
            base_prompt,
            default_tool_call_limit,
            resolved_policy,
            self._registry.digest,
        )
        with self._lock:
            self._execution_profile = profile
            return profile

    def tool_catalog_payload(self) -> dict[str, Any]:
        return self._registry.catalog_payload()

    @property
    def provided_capabilities(self) -> frozenset[str]:
        return self._registry.provided_capabilities | frozenset(
            self._extra_provided_capabilities
        )

    def _register_builtin_tools(self) -> None:
        self._registry.register(
            RegisteredTool(
                name="web_search",
                version="1.0",
                description=(
                    "Search the web using a model-chosen query and use returned "
                    "results before answering."
                ),
                argument_schema={
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "minLength": 1, "maxLength": 512},
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 10,
                            "default": 5,
                        },
                    },
                    "required": ["query"],
                    "additionalProperties": False,
                },
                validate_arguments=_validate_search_arguments,
                handler=self._run_web_search,
                available_when=lambda context: (
                    context.features.get("web_search") is True
                    and context.search_transport == "workbench_local"
                ),
                availability_key="feature.web_search_requested",
                origin="workbench_search_tool",
                authorization="workbench.search.read_only",
                sandbox="workbench.search.bounded",
                effect_scope="read_only",
                max_calls_per_step=MAX_TOOL_CALLS_PER_STEP,
                timeout_ms=120_000,
                max_result_bytes=MAX_TOOL_RESULT_BYTES,
                activation_instruction=(
                    "Use the Workbench bounded online search tool to verify required "
                    "external facts before completing the task."
                ),
                activation_when=lambda context: (
                    context.features.get("web_search") is True
                    and context.search_transport == "workbench_local"
                ),
                activation_key="feature.web_search_requested",
            )
        )
        self._registry.register(
            RegisteredTool(
                name="read_task_file",
                version="1.0",
                description=(
                    "Read a bounded text excerpt from an authorized task input "
                    "or an artifact created in this task."
                ),
                argument_schema={
                    "type": "object",
                    "properties": {
                        "file_id": {"type": "string", "minLength": 1, "maxLength": 128},
                        "offset": {"type": "integer", "minimum": 0, "default": 0},
                        "max_chars": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 32_768,
                            "default": 12_000,
                        },
                    },
                    "required": ["file_id"],
                    "additionalProperties": False,
                },
                validate_arguments=_validate_read_arguments,
                handler=self._run_read_task_file,
                available_when=lambda context: bool(
                    context.snapshot.task_files or context.snapshot.artifacts
                ),
                availability_key="authorized_task_files_or_artifacts",
                origin="workbench_registered_tool",
                authorization="workbench.task_files.read",
                sandbox="workbench.task_scope.only",
                effect_scope="read_only",
                max_calls_per_step=MAX_TOOL_CALLS_PER_STEP,
                timeout_ms=5_000,
                max_result_bytes=MAX_TOOL_RESULT_BYTES,
            )
        )
        self._registry.register(
            RegisteredTool(
                name="write_task_file",
                version="1.0",
                description=(
                    "Write one bounded text artifact into this task's artifact "
                    "scope and return its stable artifact id."
                ),
                argument_schema={
                    "type": "object",
                    "properties": {
                        "artifact_id": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 128,
                            "pattern": r"^(?!.*\s)[\x00-\x7f]+$",
                        },
                        "name": {"type": "string", "minLength": 1, "maxLength": 256},
                        "media_type": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 128,
                            "default": "text/plain",
                        },
                        "content": {"type": "string"},
                    },
                    "required": ["artifact_id", "name", "content"],
                    "additionalProperties": False,
                },
                validate_arguments=_validate_write_arguments,
                handler=self._run_write_task_file,
                available_when=lambda context: not any(
                    manifest.package_id
                    in {"resource_index.stage1", "resource_index.stage2"}
                    for manifest in context.package_manifests
                ),
                availability_key="not_resource_index_direct",
                origin="workbench_registered_tool",
                authorization="workbench.task_artifacts.write",
                sandbox="workbench.task_scope.only",
                effect_scope="workbench_state",
                max_calls_per_step=MAX_TOOL_CALLS_PER_STEP,
                timeout_ms=5_000,
                max_result_bytes=MAX_TOOL_RESULT_BYTES,
            )
        )

    def _resolve_tool_packages(
        self,
        snapshot: _SessionSnapshot,
    ) -> tuple[ToolPackageManifest, ...]:
        if snapshot.tool_package_refs:
            return self._resolve_package_refs(snapshot.tool_package_refs)
        return ()

    def _resolve_package_refs(
        self,
        refs: tuple[ToolPackageRef, ...],
    ) -> tuple[ToolPackageManifest, ...]:
        if not isinstance(refs, tuple) or len(refs) > MAX_PACKAGES_PER_REQUEST:
            raise ProviderExecutionError(
                "llm.tool_package_refs_invalid",
                "tool package references must be a bounded tuple",
            )
        package_ids: set[str] = set()
        for ref in refs:
            if ref.package_id in package_ids:
                raise ProviderExecutionError(
                    "llm.tool_package_duplicate",
                    "the same tool package reference was supplied more than once",
                )
            package_ids.add(ref.package_id)
        resolver = self._tool_package_resolver
        if resolver is None:
            raise ProviderExecutionError(
                "llm.tool_package_resolver_unavailable",
                "this Workbench has no trusted tool package resolver",
            )
        resolved = resolver.resolve_tool_packages(refs)
        if not isinstance(resolved, tuple) or not all(
            isinstance(manifest, ToolPackageManifest) for manifest in resolved
        ):
            raise ProviderExecutionError(
                "llm.tool_package_resolution_invalid",
                "the trusted tool package resolver returned an invalid result",
            )
        if len(resolved) > MAX_PACKAGES_PER_REQUEST:
            raise ProviderExecutionError(
                "llm.tool_package_limit_exceeded",
                "the job requested too many tool packages",
            )
        return resolved

    def _active_exposure_scopes(self, job_id: str) -> frozenset[str]:
        scopes: set[str] = set()
        for provider in self._trusted_tool_exposure_providers:
            resolved = provider.active_exposure_scopes(job_id)
            if not isinstance(resolved, tuple) or any(
                not isinstance(scope, str)
                or not scope
                or len(scope) > 128
                or re.fullmatch(r"[a-z][a-z0-9_.-]*", scope) is None
                for scope in resolved
            ):
                raise ProviderExecutionError(
                    "llm.tool_exposure_context_invalid",
                    "the trusted tool exposure provider returned invalid scopes",
                )
            scopes.update(resolved)
        return frozenset(scopes)

    def clear(self) -> None:
        with self._lock:
            self._snapshots.clear()
            self._reserved_children.clear()

    def export_session_checkpoint(
        self,
        job_id: str,
        step_id: str,
    ) -> dict[str, Any] | None:
        key = f"{job_id}\0{step_id}"
        with self._lock:
            snapshot = self._snapshots.get(key)
            if snapshot is None:
                return None
            payload = {
                "schema_version": "1.0",
                "job_id": snapshot.job_id,
                "step_id": snapshot.step_id,
                "route_signature": list(snapshot.route_signature),
                "execution_profile_fingerprint": (
                    snapshot.execution_profile.fingerprint
                ),
                "required_capabilities": list(snapshot.required_capabilities),
                "features": _detached_json(snapshot.features),
                "search_transport": snapshot.search_transport,
                "native_web_search_kind": snapshot.native_web_search_kind,
                "system_messages": list(snapshot.system_messages),
                "messages": _detached_json(snapshot.messages),
                "task_files": _detached_json(snapshot.task_files),
                "tool_package_refs": [
                    ref.model_dump(mode="json") for ref in snapshot.tool_package_refs
                ],
                "sources": _detached_json(snapshot.sources),
                "receipts": _detached_json(snapshot.receipts),
                "artifacts": _detached_json(snapshot.artifacts),
                "depth": snapshot.depth,
                "tool_budget": snapshot.tool_budget,
                "text_tool_protocol": snapshot.text_tool_protocol,
                "step_usage": _detached_json(snapshot.step_usage),
                "last_tool_failure_fingerprint": (
                    snapshot.last_tool_failure_fingerprint
                ),
                "protocol_corrections_total": snapshot.protocol_corrections_total,
                "tool_rejections_total": snapshot.tool_rejections_total,
                "consecutive_tool_rejections": (
                    snapshot.consecutive_tool_rejections
                ),
                "tool_rejection_fingerprint_counts": dict(
                    sorted(snapshot.tool_rejection_fingerprint_counts.items())
                ),
                "consecutive_no_progress": snapshot.consecutive_no_progress,
                "consecutive_unexecuted_turns": (
                    snapshot.consecutive_unexecuted_turns
                ),
                "last_no_progress_fingerprint": (
                    snapshot.last_no_progress_fingerprint
                ),
            }
        if _encoded_size(payload) > MAX_SESSION_BYTES:
            return None
        return payload

    def restore_session_checkpoint(self, payload: dict[str, Any]) -> bool:
        if not isinstance(payload, dict) or _encoded_size(payload) > MAX_SESSION_BYTES:
            return False
        required_keys = {
            "schema_version",
            "job_id",
            "step_id",
            "route_signature",
            "execution_profile_fingerprint",
            "required_capabilities",
            "features",
            "search_transport",
            "native_web_search_kind",
            "system_messages",
            "messages",
            "task_files",
            "tool_package_refs",
            "sources",
            "receipts",
            "artifacts",
            "depth",
            "step_usage",
            "last_tool_failure_fingerprint",
        }
        optional_keys = {
            "protocol_corrections_total",
            "tool_rejections_total",
            "consecutive_tool_rejections",
            "tool_rejection_fingerprint_counts",
            "consecutive_no_progress",
            "consecutive_unexecuted_turns",
            "last_no_progress_fingerprint",
            "text_tool_protocol",
            "tool_budget",
        }
        if (
            not required_keys.issubset(payload)
            or not set(payload).issubset(required_keys | optional_keys)
            or payload.get("schema_version") != "1.0"
        ):
            return False
        profile = self.execution_profile
        if payload.get("execution_profile_fingerprint") != profile.fingerprint:
            return False
        try:
            job_id = str(payload["job_id"])
            step_id = str(payload["step_id"])
            route = payload["route_signature"]
            if (
                not job_id
                or not step_id
                or not isinstance(route, list)
                or len(route) != 3
                or not all(item is None or isinstance(item, str) for item in route)
            ):
                return False
            required_capabilities = tuple(payload["required_capabilities"])
            features = dict(payload["features"])
            system_messages = tuple(payload["system_messages"])
            tool_package_refs = tuple(
                ToolPackageRef.model_validate(item)
                for item in payload["tool_package_refs"]
            )
            depth = int(payload["depth"])
            if not 1 <= depth <= MAX_RESEARCH_STEPS:
                return False
            messages = _validated_checkpoint_messages(payload["messages"])
            protocol_corrections_total = _checkpoint_counter(
                payload.get("protocol_corrections_total", 0)
            )
            tool_rejections_total = _checkpoint_counter(
                payload.get("tool_rejections_total", 0)
            )
            consecutive_tool_rejections = _checkpoint_counter(
                payload.get("consecutive_tool_rejections", 0)
            )
            tool_rejection_fingerprint_counts = _checkpoint_fingerprint_counts(
                payload.get("tool_rejection_fingerprint_counts", {})
            )
            if (
                "tool_rejection_fingerprint_counts" not in payload
                and consecutive_tool_rejections > 0
            ):
                # Legacy checkpoints only persisted a global rejection streak.
                # Preserve that allowance conservatively for the currently open
                # rejection without rejecting the old checkpoint shape.
                open_rejection = _open_native_rejection(messages)
                if open_rejection is not None:
                    tool_rejection_fingerprint_counts[
                        open_rejection["fingerprint"]
                    ] = consecutive_tool_rejections
            consecutive_no_progress = _checkpoint_counter(
                payload.get("consecutive_no_progress", 0)
            )
            consecutive_unexecuted_turns = _checkpoint_counter(
                payload.get("consecutive_unexecuted_turns", 0)
            )
            last_no_progress_fingerprint = _checkpoint_fingerprint(
                payload.get("last_no_progress_fingerprint")
            )
            text_tool_protocol = payload.get("text_tool_protocol", False)
            if not isinstance(text_tool_protocol, bool):
                raise ValueError("checkpoint tool protocol state is invalid")
            tool_budget = payload.get("tool_budget")
            if tool_budget is not None and (
                isinstance(tool_budget, bool)
                or not isinstance(tool_budget, int)
                or not 1 <= tool_budget <= MAX_PACKAGE_TOOL_CALLS
            ):
                raise ValueError("checkpoint tool budget is invalid")
            snapshot = _SessionSnapshot(
                job_id=job_id,
                step_id=step_id,
                route_signature=(route[0], route[1], route[2]),
                execution_profile=profile,
                required_capabilities=required_capabilities,
                features=features,
                search_transport=payload["search_transport"],
                native_web_search_kind=payload["native_web_search_kind"],
                system_messages=system_messages,
                messages=messages,
                task_files=_detached_json(payload["task_files"]),
                tool_package_refs=tool_package_refs,
                sources=_detached_json(payload["sources"]),
                receipts=_detached_json(payload["receipts"]),
                artifacts=_detached_json(payload["artifacts"]),
                depth=depth,
                tool_budget=tool_budget,
                text_tool_protocol=text_tool_protocol,
                deadline_at_monotonic=None,
                step_usage=_detached_json(payload["step_usage"]),
                last_tool_failure_fingerprint=(
                    payload["last_tool_failure_fingerprint"]
                ),
                protocol_corrections_total=protocol_corrections_total,
                tool_rejections_total=tool_rejections_total,
                consecutive_tool_rejections=consecutive_tool_rejections,
                tool_rejection_fingerprint_counts=(
                    tool_rejection_fingerprint_counts
                ),
                consecutive_no_progress=consecutive_no_progress,
                consecutive_unexecuted_turns=consecutive_unexecuted_turns,
                last_no_progress_fingerprint=last_no_progress_fingerprint,
            )
        except (KeyError, TypeError, ValueError):
            return False
        key = f"{job_id}\0{step_id}"
        with self._lock:
            existing = self._snapshots.get(key)
            if existing is not None:
                current = self.export_session_checkpoint(job_id, step_id)
                return _normalized_checkpoint_payload(current) == (
                    _normalized_checkpoint_payload(payload)
                )
            self._snapshots[key] = snapshot
            self._trim_snapshots_locked()
        return True

    def release_job(self, job_id: str) -> int:
        prefix = f"{job_id}\0"
        with self._lock:
            keys = [key for key in self._snapshots if key.startswith(prefix)]
            for key in keys:
                self._snapshots.pop(key, None)
                self._reserved_children.pop(key, None)
            for parent_key, child_key in list(self._reserved_children.items()):
                if parent_key.startswith(prefix) or child_key.startswith(prefix):
                    self._reserved_children.pop(parent_key, None)
            return len(keys)

    def execute(
        self,
        provider: ToolchainProvider,
        request: JobRequest,
        model: ModelSpec,
        channel: ChannelConfig,
        cancellation: threading.Event,
        *,
        event_sink: ExecutionEventSink | None = None,
    ) -> dict[str, Any]:
        if request.operation is not Operation.CHAT:
            return provider.execute(request, model)
        transcript = ExecutionTranscriptRecorder(event_sink)
        try:
            context = self._begin_step(request, channel)
        except ProviderExecutionError as error:
            transcript.terminal(
                "failed",
                payload={
                    "code": error.code,
                    "message": error.message,
                    "retryable": error.retryable,
                    "status_code": error.status_code,
                },
            )
            raise replace(
                error,
                protocol_corrections=0,
                execution_transcript=tuple(transcript.snapshot()),
            ) from error
        protocol_corrections_at_step_start = (
            context.snapshot.protocol_corrections_total
        )
        committed = False
        try:
            output = self._execute_chat_loop(
                provider,
                request,
                model,
                channel,
                cancellation,
                context.snapshot,
                transcript,
            )
            self._commit_step(request, context, output)
            committed = True
            transcript.terminal("succeeded")
            return output
        except ProviderExecutionError as error:
            checkpoint_available = False
            if error.retryable:
                checkpoint_available = self._checkpoint_step(request, context)
                committed = checkpoint_available
            failure_usage = _merge_usage(
                [
                    usage
                    for usage in (context.snapshot.step_usage, error.usage)
                    if isinstance(usage, dict)
                ]
            )
            transcript.terminal(
                "failed",
                payload={
                    "code": error.code,
                    "message": error.message,
                    "retryable": error.retryable,
                    "status_code": error.status_code,
                },
            )
            raise replace(
                error,
                protocol_corrections=(
                    context.snapshot.protocol_corrections_total
                    - protocol_corrections_at_step_start
                ),
                execution_transcript=tuple(transcript.snapshot()),
                usage=failure_usage,
                session_checkpoint_available=checkpoint_available,
                tool_calls=_physical_tool_call_count(context.snapshot.receipts),
                tool_requests_current_step=context.snapshot.step_tool_requests,
            ) from error
        except Exception as error:
            transcript.terminal(
                "failed",
                payload={
                    "code": "llm.execution_failed",
                    "error_type": type(error).__name__,
                },
            )
            raise ProviderExecutionError(
                "llm.execution_failed",
                "The workbench execution coordinator failed.",
                protocol_corrections=(
                    context.snapshot.protocol_corrections_total
                    - protocol_corrections_at_step_start
                ),
                execution_transcript=tuple(transcript.snapshot()),
                usage=context.snapshot.step_usage,
                tool_requests_current_step=context.snapshot.step_tool_requests,
            ) from error
        finally:
            if not committed:
                self._release_step(context)

    def _begin_step(
        self,
        request: JobRequest,
        channel: ChannelConfig,
    ) -> _StepContext:
        continuation = request.parameters.get("continuation")
        route_signature = (
            channel.channel_id,
            request.model_id or "",
            request.definition_fingerprint,
        )
        external_messages = _mark_current_task_message(_external_messages(request))
        system_messages = tuple(
            str(message["content"])
            for message in external_messages
            if message["role"] == "system" and isinstance(message["content"], str)
        )
        request_features = _features(request)
        requested_search_transport, requested_provider_search_kind = (
            _search_execution_plan(channel, request_features)
        )
        if continuation is None:
            execution_profile = self.execution_profile
            snapshot = _SessionSnapshot(
                job_id=request.job_id,
                step_id=request.step_id,
                route_signature=route_signature,
                execution_profile=execution_profile,
                required_capabilities=tuple(sorted(request.required_capabilities)),
                features=request_features,
                search_transport=requested_search_transport,
                native_web_search_kind=requested_provider_search_kind,
                system_messages=system_messages,
                messages=external_messages,
                task_files=_task_files(request),
                tool_package_refs=_tool_package_refs(request),
                sources={},
                receipts=[],
                artifacts={},
                depth=1,
                deadline_at_monotonic=None,
                step_usage=None,
                last_tool_failure_fingerprint=None,
                protocol_corrections_total=0,
                tool_rejections_total=0,
                tool_rejection_fingerprint_counts={},
                consecutive_no_progress=0,
                consecutive_unexecuted_turns=0,
                last_no_progress_fingerprint=None,
            )
            return _StepContext(
                parent_key=None,
                snapshot=snapshot,
                reserved_child_key=None,
            )

        parent_step_id = str(continuation["parent_step_id"])
        parent_key = f"{request.job_id}\0{parent_step_id}"
        child_key = request.key
        with self._lock:
            parent = self._snapshots.get(parent_key)
            if parent is None:
                raise ProviderExecutionError(
                    "llm.continuation_parent_not_found",
                    "the continuation parent is not available in this process",
                )
            if parent.route_signature != route_signature:
                raise ProviderExecutionError(
                    "llm.continuation_route_changed",
                    "a continuation must use the frozen parent route",
                )
            if parent.features != request_features:
                raise ProviderExecutionError(
                    "llm.continuation_features_changed",
                    "a continuation cannot change workbench features",
                )
            if (
                parent.search_transport != requested_search_transport
                or parent.native_web_search_kind != requested_provider_search_kind
            ):
                raise ProviderExecutionError(
                    "llm.continuation_route_changed",
                    "a continuation must use the frozen parent search transport",
                )
            if parent.required_capabilities != tuple(
                sorted(request.required_capabilities)
            ):
                raise ProviderExecutionError(
                    "llm.continuation_capabilities_changed",
                    "a continuation cannot change required capabilities",
                )
            if parent.depth >= MAX_RESEARCH_STEPS:
                raise ProviderExecutionError(
                    "llm.continuation_step_limit",
                    "the research session step limit has been reached",
                )
            reserved = self._reserved_children.get(parent_key)
            if reserved is not None and reserved != child_key:
                raise ProviderExecutionError(
                    "llm.continuation_fork_forbidden",
                    "a research session cannot branch from one parent step",
                )
            if child_key in self._snapshots:
                raise ProviderExecutionError(
                    "llm.continuation_step_conflict",
                    "the continuation step already exists",
                )
            if request.input.get("task_files"):
                raise ProviderExecutionError(
                    "llm.continuation_files_forbidden",
                    "continuations cannot add or replace task files",
                )
            if system_messages and system_messages != parent.system_messages:
                raise ProviderExecutionError(
                    "llm.continuation_system_changed",
                    "continuation system instructions must match the parent",
                )
            parent_messages = [dict(message) for message in parent.messages]
            continuation_messages = _mark_continuation_hint_messages(
                [
                    message
                    for message in external_messages
                    if message["role"] != "system"
                ]
            )
            if any(message["role"] != "user" for message in continuation_messages):
                raise ProviderExecutionError(
                    "llm.continuation_messages_invalid",
                    "continuations may append user messages only",
                )
            self._reserved_children[parent_key] = child_key
            snapshot = _SessionSnapshot(
                job_id=request.job_id,
                step_id=request.step_id,
                route_signature=parent.route_signature,
                execution_profile=parent.execution_profile,
                required_capabilities=parent.required_capabilities,
                features=dict(parent.features),
                search_transport=parent.search_transport,
                native_web_search_kind=parent.native_web_search_kind,
                system_messages=parent.system_messages,
                messages=parent_messages + continuation_messages,
                task_files={
                    file_id: dict(task_file)
                    for file_id, task_file in parent.task_files.items()
                },
                tool_package_refs=parent.tool_package_refs,
                sources={url: dict(source) for url, source in parent.sources.items()},
                receipts=[dict(receipt) for receipt in parent.receipts],
                artifacts={
                    artifact_id: dict(artifact)
                    for artifact_id, artifact in parent.artifacts.items()
                },
                depth=parent.depth + 1,
                tool_budget=parent.tool_budget,
                text_tool_protocol=parent.text_tool_protocol,
                deadline_at_monotonic=parent.deadline_at_monotonic,
                step_usage=None,
                last_tool_failure_fingerprint=(parent.last_tool_failure_fingerprint),
                protocol_corrections_total=parent.protocol_corrections_total,
                tool_rejections_total=parent.tool_rejections_total,
                consecutive_tool_rejections=(
                    parent.consecutive_tool_rejections
                ),
                tool_rejection_fingerprint_counts=dict(
                    parent.tool_rejection_fingerprint_counts
                ),
                consecutive_no_progress=parent.consecutive_no_progress,
                consecutive_unexecuted_turns=(
                    parent.consecutive_unexecuted_turns
                ),
                last_no_progress_fingerprint=parent.last_no_progress_fingerprint,
            )
        return _StepContext(
            parent_key=parent_key,
            snapshot=snapshot,
            reserved_child_key=child_key,
        )

    def _execute_chat_loop(
        self,
        provider: ToolchainProvider,
        request: JobRequest,
        model: ModelSpec,
        channel: ChannelConfig,
        cancellation: threading.Event,
        snapshot: _SessionSnapshot,
        transcript: ExecutionTranscriptRecorder,
    ) -> dict[str, Any]:
        local_model = channel.adapter in LOCAL_MODEL_ADAPTERS
        features = _features(request)
        if snapshot.deadline_at_monotonic is None:
            snapshot.deadline_at_monotonic = _step_deadline(
                request,
                snapshot.execution_profile,
            )
        deadline = snapshot.deadline_at_monotonic
        internal_run_stage = request.parameters.get(INTERNAL_RUN_STAGE_KEY)
        if internal_run_stage in {"planner", "single_response"}:
            return self._execute_tool_free_stage(
                provider,
                request,
                model,
                channel,
                cancellation,
                snapshot,
                transcript,
                deadline,
                stage=internal_run_stage,
            )
        messages = [dict(message) for message in snapshot.messages]
        messages.insert(
            0,
            {
                "role": "system",
                "content": snapshot.execution_profile.base_prompt,
            },
        )
        injected_message_count = 1
        tool_context = WorkbenchToolContext(
            snapshot=snapshot,
            local_model=local_model,
            required_capabilities=snapshot.required_capabilities,
            features=features,
            search_transport=snapshot.search_transport,
            cancellation=cancellation,
            active_exposure_scopes=self._active_exposure_scopes(snapshot.job_id),
        )
        tool_context.package_manifests = self._resolve_tool_packages(snapshot)
        if snapshot.search_transport == "provider_native":
            messages.insert(
                1,
                {
                    "role": "system",
                    "content": _provider_native_search_instruction(),
                },
            )
            injected_message_count += 1
        package_tools: list[tuple[str, ToolPackageTool]] = []
        for manifest in tool_context.package_manifests:
            for package_tool in manifest.tools:
                if not all(
                    capability in snapshot.required_capabilities
                    for capability in package_tool.required_capabilities
                ):
                    continue
                if (
                    package_tool.exposure_scope is not None
                    and package_tool.exposure_scope
                    not in tool_context.active_exposure_scopes
                ):
                    continue
                package_tools.append((manifest.package_id, package_tool))
        requested_tool_budget = _tool_budget(
            request,
            snapshot.execution_profile.default_tool_call_limit,
            package_direct=bool(package_tools),
        )
        if snapshot.tool_budget is None:
            snapshot.tool_budget = requested_tool_budget
        elif snapshot.tool_budget != requested_tool_budget:
            raise ProviderExecutionError(
                "llm.continuation_tool_budget_changed",
                "a continuation cannot change the frozen productive tool budget",
            )
        tool_budget = snapshot.tool_budget
        registry_snapshot = self._registry.snapshot(tool_context)
        tools_by_name = registry_snapshot.by_name()
        package_tools_by_name = {
            package_tool.name: (package_id, package_tool)
            for package_id, package_tool in package_tools
        }
        if len(package_tools_by_name) != len(package_tools):
            raise ProviderExecutionError(
                "llm.tool_package_name_conflict",
                "resolved tool packages contain duplicate tool names",
            )
        reserved_names = set(tools_by_name)
        duplicated_names = reserved_names.intersection(package_tools_by_name)
        if duplicated_names:
            raise ProviderExecutionError(
                "llm.tool_package_name_conflict",
                "resolved tool packages collide with Workbench default tools",
            )
        native_tool_definitions = (
            _native_tool_definitions(registry_snapshot, package_tools)
            if _native_tools_supported(channel) and not snapshot.text_tool_protocol
            else None
        )
        package_planning_hints = tuple(
            sorted(
                {
                    package_tool.exposure_planning_hint
                    for _package_id, package_tool in package_tools
                    if package_tool.exposure_planning_hint is not None
                }
            )
        )
        planning_hints = (
            self._registry.exposure_planning_hints(tool_context)
            + package_planning_hints
        )
        if planning_hints:
            messages.insert(
                1,
                {
                    "role": "system",
                    "content": "\n\n".join(planning_hints),
                },
            )
            injected_message_count += 1
        registry_prompt_injected = bool(registry_snapshot.tools or package_tools)
        if registry_prompt_injected:
            messages.insert(
                1,
                {
                    "role": "system",
                    "content": _registered_tool_prompt(
                        registry_snapshot=registry_snapshot,
                        task_files=snapshot.task_files,
                        tool_budget=tool_budget,
                        package_tools=tuple(package_tools),
                        native_tools_available=native_tool_definitions is not None,
                    ),
                },
            )
            injected_message_count += 1
        current_user_message = next(
            (
                message
                for message in reversed(messages[injected_message_count:])
                if message.get(_CURRENT_TASK_MESSAGE_KEY) is True
                and message.get("role") == "user"
            ),
            None,
        )
        if current_user_message is None and request.parameters.get("continuation") is None:
            requested_user = next(
                (
                    message
                    for message in reversed(_external_messages(request))
                    if message.get("role") == "user"
                ),
                None,
            )
            if requested_user is not None:
                current_user_message = next(
                    (
                        message
                        for message in reversed(messages[injected_message_count:])
                        if message.get("role") == "user"
                        and message.get("content") == requested_user.get("content")
                    ),
                    None,
                )
                if current_user_message is not None:
                    current_user_message[_CURRENT_TASK_MESSAGE_KEY] = True
        for activation_instruction in self._registry.activation_instructions(
            tool_context
        ):
            _append_tool_activation_instruction(
                messages,
                activation_instruction,
                target_message=current_user_message,
            )
        for package_tool in package_tools:
            if package_tool[1].activation_instruction:
                _append_tool_activation_instruction(
                    messages,
                    package_tool[1].activation_instruction,
                    target_message=current_user_message,
                )
        current_user_message = (
            dict(current_user_message) if current_user_message is not None else None
        )
        for index, message in enumerate(messages):
            role = message.get("role")
            content = message.get("content")
            event_fields: dict[str, Any] = {
                "role": role,
                "injected": index < injected_message_count,
            }
            if isinstance(content, str):
                event_fields["content"] = content
            elif content is not None:
                event_fields["payload"] = {"content": content}
            transcript.emit("message", **event_fields)
            replay_calls = message.get("tool_calls")
            if isinstance(replay_calls, list):
                for native_call in replay_calls:
                    if isinstance(native_call, dict):
                        transcript.emit(
                            "tool_call",
                            native=True,
                            status="context_replay",
                            **_native_call_transcript_fields(native_call),
                        )
        usage_parts: list[dict[str, Any]] = []
        generated_bytes = 0
        # A continuation is the same logical agent. Its prior durable receipts
        # consume the same tool budget rather than receiving a fresh allowance.
        productive_tool_budget_used = min(
            tool_budget,
            sum(
                _receipt_consumes_tool_budget(receipt)
                for receipt in snapshot.receipts
            ),
        )
        # This is the durable, externally observable physical execution count.
        # It is intentionally separate from the productive budget: a host can
        # reject a business revision without applying it, but the call still
        # happened and must remain visible and subject to per-tool limits.
        tool_calls_used = _physical_tool_call_count(snapshot.receipts)
        tool_calls_by_name: dict[str, int] = {}
        for receipt in snapshot.receipts:
            if not _receipt_counts_per_tool_limit(receipt):
                continue
            tool_name = _safe_tool_name(receipt.get("tool"))
            if tool_name is not None:
                tool_calls_by_name[tool_name] = (
                    tool_calls_by_name.get(tool_name, 0) + 1
                )
        tool_budget_correction_sent = False
        mandatory_tool_correction_sent = False
        protocol_corrections_sent = 0
        max_protocol_corrections = (
            snapshot.execution_profile.execution_policy.max_protocol_corrections
        )
        protocol_correction_kinds: list[str] = []
        protocol_correction_details: list[dict[str, Any]] = []
        native_tool_fallback_sent = False
        protocol_enforced = request.parameters.get("protocol") == TOOL_PROTOCOL_VERSION
        # Temporary compatibility for legacy package snapshots that encoded
        # completion only as action.kind=finalize in their argument schema.
        # Current packages declare an explicit host-result completion policy.
        legacy_finalize_tool_names = {
            package_tool.name
            for _package_id, package_tool in package_tools
            if not package_tool_declares_run_completion(package_tool)
            and _schema_has_finalize_action(package_tool.argument_schema)
        }

        def activate_text_tool_protocol(
            *,
            correction_kind: str,
            content: str,
            payload: dict[str, Any],
        ) -> None:
            nonlocal native_tool_fallback_sent
            nonlocal native_tool_definitions
            transcript.emit(
                "protocol_correction",
                correction_kind=correction_kind,
                status="internal",
                content=content,
                payload=payload,
            )
            native_tool_fallback_sent = True
            snapshot.text_tool_protocol = True
            _clear_ephemeral_native_repair(messages)
            _clear_open_native_rejection(messages)
            messages[:] = _native_history_to_text_protocol(messages)
            native_tool_definitions = None
            if registry_prompt_injected:
                messages[1] = {
                    "role": "system",
                    "content": _registered_tool_prompt(
                        registry_snapshot=registry_snapshot,
                        task_files=snapshot.task_files,
                        tool_budget=tool_budget,
                        package_tools=tuple(package_tools),
                        native_tools_available=False,
                    ),
                }
            messages.append({"role": "user", "content": content})
            checkpoint_session()
        requires_finalize = bool(legacy_finalize_tool_names)
        terminal_tool_names = frozenset(
            package_tool.name
            for _package_id, package_tool in package_tools
            if package_tool_declares_run_completion(package_tool)
        )
        requires_terminal_tool = bool(terminal_tool_names)
        finalize_done = False
        terminal_completion: dict[str, Any] | None = None
        last_tool_failure_fingerprint = snapshot.last_tool_failure_fingerprint
        native_web_search_pending = (
            snapshot.search_transport == "provider_native"
            and not _provider_native_search_completed(snapshot)
        )
        seen_call_ids = {
            str(receipt.get("call_id"))
            for receipt in snapshot.receipts
            if receipt.get("call_id")
        }

        def checkpoint_session() -> None:
            snapshot.messages = _durable_session_messages(
                messages[injected_message_count:]
            )

        def terminal_tool_output() -> dict[str, Any]:
            assert terminal_completion is not None
            checkpoint_session()
            result = terminal_completion["result"]
            return {
                "data": {
                    "text": _terminal_tool_result_text(result),
                    "tool_result": result,
                },
                "protocol": {
                    "terminal_reason": "tool_success",
                    "terminal_tool": terminal_completion["tool"],
                    "terminal_call_id": terminal_completion["call_id"],
                    "tool_calls": tool_calls_used,
                    "tool_requests_current_step": snapshot.step_tool_requests,
                    "corrections": protocol_corrections_sent,
                    "protocol_corrections_total": (
                        snapshot.protocol_corrections_total
                    ),
                    "tool_rejections_total": snapshot.tool_rejections_total,
                },
                "artifacts": list(snapshot.artifacts.values()),
                "usage": _merge_usage(usage_parts),
            }

        def reset_consecutive_no_progress() -> None:
            snapshot.consecutive_no_progress = 0
            snapshot.last_no_progress_fingerprint = None

        def reset_unexecuted_turns() -> None:
            snapshot.consecutive_unexecuted_turns = 0

        def record_unexecuted_turn() -> int:
            snapshot.consecutive_unexecuted_turns += 1
            return snapshot.consecutive_unexecuted_turns

        def reset_tool_rejection_streak() -> None:
            snapshot.consecutive_tool_rejections = 0
            snapshot.tool_rejection_fingerprint_counts.clear()

        def record_tool_rejection(fingerprint: str) -> int:
            snapshot.consecutive_tool_rejections += 1
            count = snapshot.tool_rejection_fingerprint_counts.get(fingerprint, 0) + 1
            snapshot.tool_rejection_fingerprint_counts[fingerprint] = count
            return count

        def terminal_budget_reserve_blocks(tool_name: str) -> bool:
            return (
                bool(terminal_tool_names)
                and tool_budget - productive_tool_budget_used == 1
                and tool_name not in terminal_tool_names
            )

        def reset_no_progress() -> None:
            nonlocal last_tool_failure_fingerprint
            reset_consecutive_no_progress()
            reset_unexecuted_turns()
            reset_tool_rejection_streak()
            last_tool_failure_fingerprint = None
            snapshot.last_tool_failure_fingerprint = None

        def record_no_progress(
            category: str,
            detail: dict[str, Any],
        ) -> tuple[str, int]:
            fingerprint = _no_progress_fingerprint(category, detail)
            if fingerprint == snapshot.last_no_progress_fingerprint:
                snapshot.consecutive_no_progress += 1
            else:
                snapshot.consecutive_no_progress = 1
                snapshot.last_no_progress_fingerprint = fingerprint
            return fingerprint, snapshot.consecutive_no_progress

        def send_correction(
            kind: str,
            content: str,
            *,
            detail: dict[str, Any] | None = None,
            append_message: bool = True,
            exhausted_code: str = "llm.protocol_corrections_exhausted",
            exhausted_message: str = (
                "the model repeated a protocol error without progress"
            ),
        ) -> None:
            nonlocal protocol_corrections_sent
            protocol_corrections_sent += 1
            snapshot.protocol_corrections_total += 1
            protocol_correction_kinds.append(kind)
            safe_detail = _protocol_correction_detail(kind, detail)
            protocol_correction_details.append(safe_detail)
            no_progress_streak = record_unexecuted_turn()
            transcript.emit(
                "protocol_correction",
                role="user",
                correction_kind=kind,
                status=(
                    "no_progress_exhausted"
                    if no_progress_streak > max_protocol_corrections
                    else "sent"
                ),
                content=content,
                payload=protocol_correction_details[-1],
            )
            if no_progress_streak > max_protocol_corrections:
                raise ProviderExecutionError(
                    exhausted_code,
                    exhausted_message,
                    protocol_correction_kinds=tuple(protocol_correction_kinds),
                    protocol_correction_details=tuple(protocol_correction_details),
                )
            if append_message:
                messages.append({"role": "user", "content": content})
            checkpoint_session()

        def require_terminal_tool_or_fail(response_len: int) -> bool:
            if not requires_terminal_tool:
                return False
            send_correction(
                "terminal_tool_required",
                _terminal_tool_required_message(
                    native=native_tool_definitions is not None
                ),
                detail={
                    "reason_code": "terminal_tool_required",
                    "response_len": response_len,
                },
                exhausted_code="llm.terminal_tool_required",
                exhausted_message=(
                    "the run contract requires a successful terminal tool result"
                ),
            )
            return True

        def apply_protocol_corrections(
            corrections: list[tuple[str, str, dict[str, Any] | None]],
        ) -> None:
            for kind, content, detail in corrections:
                send_correction(kind, content, detail=detail)

        def apply_business_corrections(
            corrections: list[_ToolBusinessCorrection],
            *,
            enforce_no_progress: bool = True,
        ) -> None:
            nonlocal last_tool_failure_fingerprint
            if not corrections:
                return
            unique_corrections: list[_ToolBusinessCorrection] = []
            seen_corrections: set[str] = set()
            for correction, attempt_fingerprint in corrections:
                encoded = json.dumps(
                    {
                        "correction": correction,
                        "attempt_fingerprint": attempt_fingerprint,
                    },
                    ensure_ascii=True,
                    sort_keys=True,
                    separators=(",", ":"),
                    allow_nan=False,
                )
                if encoded in seen_corrections:
                    continue
                seen_corrections.add(encoded)
                unique_corrections.append((correction, attempt_fingerprint))
            correction_payloads = [
                correction for correction, _attempt in unique_corrections
            ]
            payload = (
                correction_payloads[0]
                if len(correction_payloads) == 1
                else {
                    "schema": "yichen.workbench.tool_correction_batch.v1",
                    "classification": "model_correctable",
                    "recovery_scope": "same_session",
                    "corrections": correction_payloads,
                    "required_action": "repair_reported_blockers_then_continue",
                }
            )
            fingerprints = [
                _tool_failure_fingerprint(
                    job_id=snapshot.job_id,
                    correction=correction,
                    attempt_fingerprint=attempt_fingerprint,
                )
                for correction, attempt_fingerprint in unique_corrections
            ]
            fingerprint = (
                fingerprints[0]
                if len(fingerprints) == 1
                else _tool_failure_batch_fingerprint(fingerprints)
            )
            _epoch_fingerprint, no_progress_streak = record_no_progress(
                "tool_business_failure",
                {"failure_fingerprint": fingerprint},
            )
            budget_exhausted = (
                enforce_no_progress
                and no_progress_streak > max_protocol_corrections
            )
            content = _tool_correction_message(payload)
            transcript.emit(
                "protocol_correction",
                role="user",
                correction_kind="tool_business_failure",
                status=(
                    "budget_exhausted"
                    if budget_exhausted
                    else "no_progress"
                    if no_progress_streak > 1
                    else "sent"
                ),
                content=content,
                payload={
                    "failure_fingerprint": fingerprint,
                    "no_progress_streak": no_progress_streak,
                    "current_revision": (
                        correction_payloads[0].get("current_revision")
                        if len(correction_payloads) == 1
                        else None
                    ),
                    "issue_codes": [
                        issue.get("code")
                        for correction in correction_payloads
                        for issue in correction.get("issues", [])
                        if isinstance(issue, dict)
                    ],
                },
            )
            last_tool_failure_fingerprint = fingerprint
            snapshot.last_tool_failure_fingerprint = fingerprint
            if budget_exhausted:
                checkpoint_session()
                raise ProviderExecutionError(
                    "llm.tool_no_progress",
                    "the same tool correction exceeded the bounded no-progress allowance",
                    detail=fingerprint,
                )
            messages.append({"role": "user", "content": content})

        def run_tool_request(
            tool_request: dict[str, Any],
            text: str,
            *,
            native: bool = False,
            response_len: int | None = None,
            checkpoint_after: bool = True,
            deferred_business_corrections: (
                list[_ToolBusinessCorrection] | None
            ) = None,
            deferred_protocol_corrections: (
                list[tuple[str, str, dict[str, Any] | None]] | None
            ) = None,
        ) -> None:
            nonlocal productive_tool_budget_used
            nonlocal tool_calls_used, tool_budget_correction_sent
            nonlocal finalize_done
            nonlocal terminal_completion

            def queue_correction(
                kind: str,
                content: str,
                *,
                detail: dict[str, Any] | None = None,
            ) -> None:
                if deferred_protocol_corrections is None:
                    send_correction(kind, content, detail=detail)
                else:
                    deferred_protocol_corrections.append((kind, content, detail))

            if productive_tool_budget_used >= tool_budget:
                if requires_terminal_tool and terminal_completion is None:
                    raise ProviderExecutionError(
                        "llm.tool_budget_exhausted",
                        "the productive tool budget was exhausted before "
                        "the required host completion succeeded",
                    )
                if tool_budget_correction_sent:
                    raise ProviderExecutionError(
                        "llm.tool_budget_exhausted",
                        "the model requested a tool again after the budget correction",
                    )
                call_id = tool_request["call_id"]
                if call_id in seen_call_ids:
                    raise ProviderExecutionError(
                        "llm.tool_call_id_reused",
                        "tool call ids must be unique within a research session",
                    )
                seen_call_ids.add(call_id)
                tool_budget_correction_sent = True
                snapshot.receipts.append(
                    _receipt(
                        call_id,
                        tool_request["tool"],
                        "failed",
                        _registered_tool_origin(
                            tool_request["tool"],
                            tools_by_name,
                        ),
                        time.monotonic(),
                        error_code="llm.tool_budget_exhausted",
                        budget_consumed=False,
                    )
                )
                transcript.emit(
                    "tool_result",
                    tool_name=tool_request["tool"],
                    call_id=call_id,
                    native=native,
                    status="failed",
                    payload={"error_code": "llm.tool_budget_exhausted"},
                )
                if native:
                    messages.append(
                        _native_tool_result_message(
                            call_id,
                            error_code="llm.tool_budget_exhausted",
                        )
                    )
                else:
                    messages.append({"role": "assistant", "content": text})
                queue_correction(
                    "tool_budget_exhausted",
                    _tool_budget_exhausted_message(native=native),
                    detail={
                        "reason_code": "tool_budget_exhausted",
                        "tool_name": tool_request["tool"],
                        "response_len": response_len,
                    },
                )
                return
            call_id = tool_request["call_id"]
            if call_id in seen_call_ids:
                transcript.emit(
                    "tool_result",
                    tool_name=tool_request["tool"],
                    call_id=call_id,
                    native=native,
                    status="rejected",
                    payload={"error_code": "llm.tool_call_id_reused"},
                )
                if native:
                    messages.append(
                        _native_tool_result_message(
                            call_id,
                            error_code="llm.tool_call_id_reused",
                        )
                    )
                else:
                    messages.append({"role": "assistant", "content": text})
                queue_correction(
                    "call_id_reused",
                    _tool_call_id_reused_message(native=native),
                    detail={
                        "reason_code": "call_id_reused",
                        "tool_name": tool_request["tool"],
                        "response_len": response_len,
                    },
                )
                return
            if terminal_budget_reserve_blocks(tool_request["tool"]):
                raise ProviderExecutionError(
                    "llm.terminal_tool_budget_reserved",
                    "a non-terminal tool bypassed the terminal budget reserve gate",
                )
            seen_call_ids.add(call_id)
            tool_name = tool_request["tool"]
            registered_tool = tools_by_name.get(tool_name)
            package_registration = package_tools_by_name.get(tool_name)
            tool_call_limit = (
                registered_tool.max_calls_per_step
                if registered_tool is not None
                else package_registration[1].max_calls_per_step
                if package_registration is not None
                else 0
            )
            if (
                registered_tool is not None or package_registration is not None
            ) and tool_calls_by_name.get(tool_name, 0) >= tool_call_limit:
                raise ProviderExecutionError(
                    "llm.tool_budget_exhausted",
                    "the requested tool reached its per-step call limit",
                )
            tool_calls_used += 1
            productive_tool_budget_used += 1
            if registered_tool is not None or package_registration is not None:
                tool_calls_by_name[tool_name] = tool_calls_by_name.get(tool_name, 0) + 1
            tool_started = time.monotonic()
            try:
                result, receipt = self._execute_tool(
                    tool_request,
                    tool_context,
                    tools_by_name,
                    package_tools_by_name,
                )
            except ProviderExecutionError as error:
                if error.code == "llm.tool_arguments_invalid":
                    transcript.emit(
                        "tool_result",
                        tool_name=tool_name,
                        call_id=call_id,
                        native=native,
                        status="rejected",
                        payload={
                            "error_code": error.code,
                            "message": error.message,
                        },
                    )
                    if native:
                        messages.append(
                            _native_tool_result_message(
                                call_id,
                                error_code="llm.tool_arguments_invalid",
                            )
                        )
                    else:
                        messages.append({"role": "assistant", "content": text})
                    correction_detail = (
                        dict(error.protocol_correction_details[0])
                        if (error.protocol_correction_details)
                        else {
                            "reason_code": "arguments_invalid",
                            "tool_name": tool_name,
                            "action_kind": _safe_action_kind(
                                tool_request.get("arguments")
                            ),
                        }
                    )
                    correction_detail["response_len"] = response_len
                    queue_correction(
                        "arguments_invalid",
                        _tool_arguments_correction_message(
                            error.message,
                        ),
                        detail=correction_detail,
                    )
                    return
                physical_failure_receipt: dict[str, Any] | None = None
                if error.code not in {
                    "llm.tool_not_available",
                    "llm.tool_package_handler_unavailable",
                }:
                    physical_failure_receipt = _receipt(
                        call_id,
                        tool_name,
                        "failed",
                        (
                            f"package:{package_registration[0]}:{tool_name}"
                            if package_registration is not None
                            else _registered_tool_origin(tool_name, tools_by_name)
                        ),
                        tool_started,
                        error_code=error.code,
                    )
                    snapshot.receipts.append(physical_failure_receipt)
                transcript.emit(
                    "tool_result",
                    tool_name=tool_name,
                    call_id=call_id,
                    native=native,
                    status="failed",
                    payload={
                        "error_code": error.code,
                        "message": error.message,
                        "retryable": error.retryable,
                        **(
                            {"receipt": physical_failure_receipt}
                            if physical_failure_receipt is not None
                            else {}
                        ),
                    },
                )
                if error.retryable:
                    failed_result = {
                        "status": "failed",
                        "error_code": error.code,
                        "retryable": True,
                    }
                    if native:
                        messages.append(
                            _native_tool_result_message(
                                call_id,
                                result=failed_result,
                            )
                        )
                    else:
                        messages.extend(
                            [
                                {"role": "assistant", "content": text},
                                {
                                    "role": "user",
                                    "content": _tool_result_message(
                                        call_id, failed_result
                                    ),
                                },
                            ]
                        )
                    if checkpoint_after:
                        checkpoint_session()
                raise
            correction = _tool_business_correction(
                tool_name=tool_name,
                arguments=tool_request["arguments"],
                result=result,
            )
            if correction is not None and _trusted_package_host_result_has_no_effect(
                package_registration=package_registration,
                receipt=receipt,
                result=result,
            ):
                # The host explicitly reports that no business mutation was
                # applied. Keep the physical request and per-tool safety count,
                # but let the separately bounded correction loop retry without
                # consuming the task's productive tool budget.
                receipt = dict(receipt)
                receipt["budget_consumed"] = False
                productive_tool_budget_used = max(
                    0,
                    productive_tool_budget_used - 1,
                )
            reset_tool_rejection_streak()
            snapshot.receipts.append(receipt)
            if _open_native_rejection_mentions_tool(messages, tool_name):
                _clear_open_native_rejection(messages)
            transcript_result = result
            if _is_stage1_temporary_review_tool(tool_name):
                transcript_result = {
                    "accepted": result.get("accepted"),
                    "issue_count": len(result.get("issues", []))
                    if isinstance(result.get("issues"), list)
                    else 0,
                }
            transcript.emit(
                "tool_result",
                tool_name=tool_name,
                call_id=call_id,
                native=native,
                status=str(receipt.get("status") or "succeeded"),
                payload={"result": transcript_result, "receipt": receipt},
            )
            finalize_requested = (
                tool_name in legacy_finalize_tool_names
                and package_registration is not None
                and _tool_request_is_finalize(
                    package_registration[1],
                    tool_request["arguments"],
                )
            )
            if finalize_requested:
                # Legacy schema-derived finalize tools predate an explicit
                # completion predicate. Preserve their established generic
                # success contract; the Stage3 v1 compatibility terminal below
                # additionally requires its host's explicit ``finalized`` bit.
                finalize_done = _package_tool_succeeded(result, receipt)
            if native:
                messages.append(_native_tool_result_message(call_id, result=result))
            else:
                messages.extend(
                    [
                        {"role": "assistant", "content": text},
                        {
                            "role": "user",
                            "content": _tool_result_message(call_id, result),
                        },
                    ]
                )
            if correction is not None:
                business_correction = (
                    correction,
                    _tool_failure_attempt_fingerprint(
                        arguments=tool_request["arguments"],
                        correction=correction,
                    ),
                )
                if deferred_business_corrections is not None:
                    deferred_business_corrections.append(business_correction)
                else:
                    apply_business_corrections([business_correction])
            elif (
                _package_tool_succeeded(result, receipt)
                if package_registration is not None
                else receipt.get("status") in {"succeeded", "no_results"}
            ):
                reset_no_progress()
            if checkpoint_after:
                checkpoint_session()
            if _encoded_size(messages) > MAX_SESSION_BYTES:
                raise ProviderExecutionError(
                    "llm.tool_session_too_large",
                    "the registered-tool session exceeded its context limit",
                )
            if (
                package_registration is not None
                and _package_tool_succeeded(result, receipt)
                and (
                    package_tool_completion_satisfied(
                        package_registration[1],
                        result,
                    )
                    or (
                        finalize_requested
                        and result.get("finalized") is True
                    )
                )
            ):
                terminal_completion = {
                    "call_id": call_id,
                    "tool": tool_name,
                    "result": _detached_json(result),
                }
            if (
                requires_terminal_tool
                and terminal_completion is None
                and productive_tool_budget_used >= tool_budget
            ):
                checkpoint_session()
                raise ProviderExecutionError(
                    "llm.tool_budget_exhausted",
                    "the productive tool budget was exhausted before the required "
                    "host completion succeeded",
                )

        def close_native_batch_without_execution(
            tool_requests: list[dict[str, Any]],
            batch_call_ids: set[str],
            assistant_text: str,
            rejected_details: dict[str, dict[str, Any]],
            *,
            skipped_error_code: str,
            required_action: str | None = None,
            exhausted_code: str = "llm.tool_no_progress",
            exhausted_message: str = (
                "the model repeated a rejected tool request without progress"
            ),
        ) -> int:
            seen_call_ids.update(batch_call_ids)
            ledger = _build_native_rejection_ledger(
                tool_requests=tool_requests,
                invalid_details=rejected_details,
                previous=_open_native_rejection(messages),
                job_id=snapshot.job_id,
                step_id=snapshot.step_id,
                required_action=required_action,
            )
            no_progress_streak = record_tool_rejection(str(ledger["fingerprint"]))
            ledger["streak"] = no_progress_streak
            snapshot.tool_rejections_total += len(rejected_details)
            result_messages = _install_ephemeral_native_rejection(
                messages,
                tool_requests=tool_requests,
                invalid_details=rejected_details,
                ledger=ledger,
                assistant_text=assistant_text,
                skipped_error_code=skipped_error_code,
            )
            for tool_request, result_message in zip(
                tool_requests,
                result_messages,
                strict=True,
            ):
                result_payload = json.loads(result_message["content"])
                transcript.emit(
                    "tool_result",
                    tool_name=tool_request["tool"],
                    call_id=tool_request["call_id"],
                    native=True,
                    status=str(result_payload["status"]),
                    payload={"result": result_payload},
                )
            checkpoint_session()
            if no_progress_streak > max_protocol_corrections:
                raise ProviderExecutionError(
                    exhausted_code,
                    exhausted_message,
                    detail=str(ledger["fingerprint"]),
                )
            return no_progress_streak

        def reject_unexecutable_native_batch(
            tool_requests: list[dict[str, Any]],
            batch_call_ids: set[str],
            assistant_text: str,
        ) -> bool:
            preflight_errors: dict[str, dict[str, Any]] = {}
            for tool_request in tool_requests:
                try:
                    self._preflight_tool_request(
                        tool_request,
                        tool_context,
                        tools_by_name,
                        package_tools_by_name,
                    )
                except ProviderExecutionError as error:
                    if error.code not in {
                        "llm.tool_arguments_invalid",
                        "llm.tool_not_available",
                    }:
                        raise
                    detail = (
                        dict(error.protocol_correction_details[0])
                        if error.protocol_correction_details
                        else {
                            "reason_code": (
                                "arguments_invalid"
                                if error.code == "llm.tool_arguments_invalid"
                                else "tool_not_available"
                            ),
                            "tool_name": tool_request["tool"],
                            "action_kind": _safe_action_kind(
                                tool_request.get("arguments")
                            ),
                        }
                    )
                    detail["error_code"] = error.code
                    if error.code == "llm.tool_not_available":
                        detail.setdefault(
                            "expected_rule",
                            "the function must be executable in the frozen tool snapshot",
                        )
                    preflight_errors[tool_request["call_id"]] = detail
            if not preflight_errors:
                return False
            close_native_batch_without_execution(
                tool_requests=tool_requests,
                batch_call_ids=batch_call_ids,
                assistant_text=assistant_text,
                rejected_details=preflight_errors,
                skipped_error_code="llm.tool_batch_preflight_aborted",
            )
            return True

        def reject_text_tool_request(
            tool_request: dict[str, Any],
            assistant_text: str,
            *,
            detail: dict[str, Any],
            error_code: str,
            required_action: str | None = None,
            exhausted_code: str = "llm.tool_no_progress",
            exhausted_message: str = (
                "the model repeated a rejected tool request without progress"
            ),
        ) -> None:
            seen_call_ids.add(tool_request["call_id"])
            safe_detail = dict(detail)
            safe_detail["error_code"] = error_code
            ledger = _build_native_rejection_ledger(
                tool_requests=[tool_request],
                invalid_details={tool_request["call_id"]: safe_detail},
                previous=_open_native_rejection(messages),
                job_id=snapshot.job_id,
                step_id=snapshot.step_id,
                required_action=required_action,
            )
            no_progress_streak = record_tool_rejection(str(ledger["fingerprint"]))
            ledger["streak"] = no_progress_streak
            snapshot.tool_rejections_total += 1
            result_payload = _install_ephemeral_text_rejection(
                messages,
                tool_request=tool_request,
                ledger=ledger,
                assistant_text=assistant_text,
                error_code=error_code,
            )
            transcript.emit(
                "tool_result",
                tool_name=tool_request["tool"],
                call_id=tool_request["call_id"],
                native=False,
                status="rejected",
                payload={"result": result_payload},
            )
            checkpoint_session()
            if no_progress_streak > max_protocol_corrections:
                raise ProviderExecutionError(
                    exhausted_code,
                    exhausted_message,
                    detail=str(ledger["fingerprint"]),
                )

        # Every successful tool action starts a new progress epoch. Allow each
        # epoch its full consecutive no-progress allowance, plus one terminal
        # turn; the absolute agent deadline and session byte cap remain global.
        provider_turn_limit = (
            (tool_budget + 1) * (max_protocol_corrections + 1) + 1
        )
        for turn in range(provider_turn_limit):
            if cancellation.is_set():
                raise ProviderExecutionError(
                    "llm.request_cancelled",
                    "the workbench request was cancelled",
                )
            if (
                requires_terminal_tool
                and terminal_completion is None
                and productive_tool_budget_used >= tool_budget
            ):
                raise ProviderExecutionError(
                    "llm.tool_budget_exhausted",
                    "the productive tool budget was exhausted before the required "
                    "host completion succeeded",
                )
            active_native_tool_definitions = native_tool_definitions
            checkpoint_session()
            try:
                remaining_ms = _remaining_timeout_ms(deadline)
            except ProviderExecutionError:
                raise
            call_request = _internal_call_request(
                request,
                _provider_visible_messages(messages),
                remaining_ms,
                active_native_tool_definitions,
                (
                    snapshot.native_web_search_kind
                    if native_web_search_pending
                    else None
                ),
            )
            native_web_search_started = (
                time.monotonic() if native_web_search_pending else None
            )
            try:
                output = provider.execute(call_request, model)
            except ProviderExecutionError as error:
                if (
                    active_native_tool_definitions is not None
                    and not native_tool_fallback_sent
                    and _provider_rejected_native_tool_interface(error)
                ):
                    activate_text_tool_protocol(
                        correction_kind="native_tool_fallback",
                        content=(
                            "Provider rejected the native tool interface; retrying "
                            "with the registered text protocol."
                        ),
                        payload={
                            "error_code": error.code,
                            "status_code": error.status_code,
                        },
                    )
                    continue
                raise
            _clear_ephemeral_native_repair(messages)
            usage = output.get("usage")
            if isinstance(usage, dict):
                usage_parts.append(usage)
                snapshot.step_usage = _merge_usage(usage_parts)
            if time.monotonic() > deadline:
                raise ProviderExecutionError(
                    "llm.generation_timeout",
                    "the complete workbench step exceeded its deadline",
                )
            data = output.get("data")
            if not isinstance(data, dict):
                raise ProviderExecutionError(
                    "llm.provider_response_invalid.no_output",
                    "the provider returned no workbench data",
                )
            if native_web_search_pending:
                observation = data.get("native_web_search")
                if not isinstance(observation, dict):
                    raise ProviderExecutionError(
                        "llm.provider_native_search_not_performed",
                        "the provider returned without completing the required native web search",
                    )
                _record_provider_native_search(
                    observation=observation,
                    expected_kind=snapshot.native_web_search_kind,
                    snapshot=snapshot,
                    transcript=transcript,
                    started=(
                        native_web_search_started
                        if native_web_search_started is not None
                        else time.monotonic()
                    ),
                    turn=turn,
                )
                reset_no_progress()
                native_web_search_pending = False
            assistant_text = data.get("text")
            if isinstance(assistant_text, str):
                transcript.emit(
                    "message",
                    role="assistant",
                    content=assistant_text,
                    payload={
                        key: data[key]
                        for key in (
                            "provider_response_id",
                            "finish_reason",
                            "status",
                        )
                        if key in data
                    },
                )
            reasoning = data.get("reasoning")
            if isinstance(reasoning, str) and reasoning:
                transcript.emit(
                    "reasoning",
                    role="assistant",
                    content=reasoning,
                    status="provider_returned",
                )
            native_calls = data.get("tool_calls")
            if native_calls:
                if isinstance(native_calls, list):
                    snapshot.step_tool_requests = min(
                        MAX_PACKAGE_TOOL_CALLS,
                        snapshot.step_tool_requests + len(native_calls),
                    )
                if active_native_tool_definitions is None:
                    raise ProviderExecutionError(
                        "llm.provider_tool_call_forbidden",
                        "provider-native tool calls are outside the registered text protocol",
                    )
                if not isinstance(native_calls, list) or not native_calls:
                    send_correction(
                        "tool_request_invalid",
                        _native_tool_request_correction_message(
                            "Call exactly one native function in this turn."
                        ),
                        detail={
                            "reason_code": "native_call_count_invalid",
                        },
                    )
                    continue
                if len(native_calls) > MAX_NATIVE_TOOL_CALLS_PER_TURN:
                    send_correction(
                        "native_tool_batch_rejected",
                        content=(
                            "Provider returned more than one native function call "
                            "despite serial execution controls. The entire batch was "
                            "not executed. Continue autonomously by calling exactly "
                            "one exposed native function needed next."
                        ),
                        detail={
                            "reason_code": "native_batch_not_serial",
                            "expected_rule": (
                                "exactly one provider-native function call is allowed "
                                "per turn"
                            ),
                        },
                        exhausted_code="llm.tool_no_progress",
                        exhausted_message=(
                            "the model repeatedly returned unexecutable native tool batches"
                        ),
                    )
                    continue
                tool_requests: list[dict[str, Any]] = []
                conversion_error: ProviderExecutionError | None = None
                for native_call in native_calls:
                    if isinstance(native_call, dict):
                        transcript.emit(
                            "tool_call",
                            native=True,
                            status="requested",
                            **_native_call_transcript_fields(native_call),
                        )
                    try:
                        tool_requests.append(_native_call_to_tool_request(native_call))
                    except ProviderExecutionError as error:
                        conversion_error = error
                        break
                if conversion_error is not None:
                    if conversion_error.code not in {
                        "llm.tool_request_invalid",
                        "llm.tool_arguments_invalid",
                    }:
                        raise conversion_error
                    correction_kind = (
                        "tool_request_invalid"
                        if conversion_error.code == "llm.tool_request_invalid"
                        else "arguments_invalid"
                    )
                    correction_detail = (
                        dict(conversion_error.protocol_correction_details[0])
                        if conversion_error.protocol_correction_details
                        else {"reason_code": correction_kind}
                    )
                    send_correction(
                        correction_kind,
                        _native_tool_request_correction_message(
                            conversion_error.message
                        ),
                        detail=correction_detail,
                    )
                    continue
                response_len = _encoded_size(tool_requests)
                generated_bytes += response_len
                if generated_bytes > MAX_SESSION_BYTES:
                    raise ProviderExecutionError(
                        "llm.tool_session_too_large",
                        "the registered-tool session exceeded its output limit",
                    )
                batch_call_ids: set[str] = set()
                reused_request: dict[str, Any] | None = None
                for tool_request in tool_requests:
                    call_id = tool_request["call_id"]
                    if call_id in seen_call_ids or call_id in batch_call_ids:
                        reused_request = tool_request
                        break
                    batch_call_ids.add(call_id)
                if reused_request is not None:
                    send_correction(
                        "call_id_reused",
                        _tool_call_id_reused_message(native=True),
                        detail={
                            "reason_code": "call_id_reused",
                            "tool_name": reused_request["tool"],
                            "response_len": response_len,
                        },
                    )
                    continue
                native_assistant_text = (
                    assistant_text if isinstance(assistant_text, str) else ""
                )
                remaining_tool_calls = max(
                    0,
                    tool_budget - productive_tool_budget_used,
                )
                if len(tool_requests) > remaining_tool_calls:
                    if requires_terminal_tool and remaining_tool_calls == 0:
                        raise ProviderExecutionError(
                            "llm.tool_budget_exhausted",
                            "the productive tool budget was exhausted before "
                            "the required host completion succeeded",
                        )
                    rejected_requests = (
                        tool_requests
                        if remaining_tool_calls == 0
                        else tool_requests[remaining_tool_calls:]
                    )
                    if remaining_tool_calls == 0:
                        reason_code = "tool_budget_exhausted"
                    else:
                        reason_code = "native_batch_exceeds_remaining_budget"
                    close_native_batch_without_execution(
                        tool_requests,
                        batch_call_ids,
                        native_assistant_text,
                        {
                            tool_request["call_id"]: {
                                "reason_code": reason_code,
                                "tool_name": tool_request["tool"],
                                "error_code": "llm.tool_budget_exhausted",
                                "expected_rule": (
                                    "the native batch must fit the remaining "
                                    f"tool budget of {remaining_tool_calls}"
                                ),
                            }
                            for tool_request in rejected_requests
                        },
                        skipped_error_code=(
                            "llm.tool_batch_execution_gate_aborted"
                        ),
                    )
                    if remaining_tool_calls == 0:
                        if tool_budget_correction_sent:
                            raise ProviderExecutionError(
                                "llm.tool_budget_exhausted",
                                "the model requested a tool again after the budget correction",
                            )
                        tool_budget_correction_sent = True
                    continue
                if reject_unexecutable_native_batch(
                    tool_requests,
                    batch_call_ids,
                    native_assistant_text,
                ):
                    continue
                reserve_rejected_requests = [
                    tool_request
                    for tool_request in tool_requests
                    if terminal_budget_reserve_blocks(tool_request["tool"])
                ]
                if reserve_rejected_requests:
                    close_native_batch_without_execution(
                        tool_requests,
                        batch_call_ids,
                        native_assistant_text,
                        {
                            tool_request["call_id"]: {
                                "reason_code": "terminal_tool_budget_reserved",
                                "tool_name": tool_request["tool"],
                                "error_code": (
                                    "llm.terminal_tool_budget_reserved"
                                ),
                                "expected_rule": (
                                    "the final remaining tool call is reserved "
                                    "for a declared terminal host tool"
                                ),
                            }
                            for tool_request in reserve_rejected_requests
                        },
                        skipped_error_code=(
                            "llm.tool_batch_execution_gate_aborted"
                        ),
                        required_action=(
                            _terminal_tool_budget_reserve_required_action()
                        ),
                        exhausted_code="llm.tool_no_progress",
                        exhausted_message=(
                            "the model repeatedly requested non-terminal tools "
                            "after the final tool call was reserved for host "
                            "completion"
                        ),
                    )
                    continue
                batch_calls_by_name: dict[str, int] = {}
                over_limit_requests: list[dict[str, Any]] = []
                for tool_request in tool_requests:
                    tool_name = tool_request["tool"]
                    registered_tool = tools_by_name.get(tool_name)
                    package_registration = package_tools_by_name.get(tool_name)
                    tool_call_limit = (
                        registered_tool.max_calls_per_step
                        if registered_tool is not None
                        else package_registration[1].max_calls_per_step
                        if package_registration is not None
                        else None
                    )
                    next_count = batch_calls_by_name.get(tool_name, 0) + 1
                    batch_calls_by_name[tool_name] = next_count
                    if tool_call_limit is not None and (
                        tool_calls_by_name.get(tool_name, 0) + next_count
                        > tool_call_limit
                    ):
                        over_limit_requests.append(tool_request)
                if over_limit_requests:
                    close_native_batch_without_execution(
                        tool_requests,
                        batch_call_ids,
                        native_assistant_text,
                        {
                            tool_request["call_id"]: {
                                "reason_code": "per_tool_call_limit_exceeded",
                                "tool_name": tool_request["tool"],
                                "error_code": "llm.tool_budget_exhausted",
                                "expected_rule": (
                                    "the function must remain within its "
                                    "per-step call limit"
                                ),
                            }
                            for tool_request in over_limit_requests
                        },
                        skipped_error_code=(
                            "llm.tool_batch_execution_gate_aborted"
                        ),
                    )
                    continue
                if any(
                    _open_native_rejection_mentions_tool(
                        messages,
                        tool_request["tool"],
                    )
                    for tool_request in tool_requests
                ):
                    _clear_open_native_rejection(messages)
                assistant_text = data.get("text")
                if not isinstance(assistant_text, str):
                    assistant_text = ""
                messages.append(
                    _native_assistant_tool_calls_message(
                        tool_requests,
                        assistant_text,
                    )
                )
                batch_business_corrections: list[_ToolBusinessCorrection] = []
                batch_protocol_corrections: list[
                    tuple[str, str, dict[str, Any] | None]
                ] = []
                for index, tool_request in enumerate(tool_requests):
                    try:
                        run_tool_request(
                            tool_request,
                            "",
                            native=True,
                            response_len=response_len,
                            checkpoint_after=False,
                            deferred_business_corrections=(batch_business_corrections),
                            deferred_protocol_corrections=(batch_protocol_corrections),
                        )
                        if terminal_completion is not None:
                            for pending in tool_requests[index + 1 :]:
                                skipped_result = {
                                    "status": "not_executed",
                                    "error_code": "llm.tool_batch_completed",
                                }
                                messages.append(
                                    _native_tool_result_message(
                                        pending["call_id"],
                                        result=skipped_result,
                                    )
                                )
                                transcript.emit(
                                    "tool_result",
                                    tool_name=pending["tool"],
                                    call_id=pending["call_id"],
                                    native=True,
                                    status="skipped",
                                    payload={"result": skipped_result},
                                )
                            break
                    except ProviderExecutionError as error:
                        if error.retryable:
                            for pending in tool_requests[index + 1 :]:
                                aborted_result = {
                                    "status": "not_executed",
                                    "error_code": "llm.tool_batch_aborted",
                                }
                                pending_package = package_tools_by_name.get(
                                    pending["tool"]
                                )
                                snapshot.receipts.append(
                                    _receipt(
                                        pending["call_id"],
                                        pending["tool"],
                                        "failed",
                                        (
                                            f"package:{pending_package[0]}:{pending['tool']}"
                                            if pending_package is not None
                                            else _registered_tool_origin(
                                                pending["tool"], tools_by_name
                                            )
                                        ),
                                        time.monotonic(),
                                        error_code="llm.tool_batch_aborted",
                                        budget_consumed=False,
                                    )
                                )
                                messages.append(
                                    _native_tool_result_message(
                                        pending["call_id"], result=aborted_result
                                    )
                                )
                                transcript.emit(
                                    "tool_result",
                                    tool_name=pending["tool"],
                                    call_id=pending["call_id"],
                                    native=True,
                                    status="skipped",
                                    payload={"result": aborted_result},
                                )
                            apply_protocol_corrections(batch_protocol_corrections)
                            apply_business_corrections(
                                batch_business_corrections,
                                enforce_no_progress=False,
                            )
                            checkpoint_session()
                        raise
                apply_protocol_corrections(batch_protocol_corrections)
                apply_business_corrections(batch_business_corrections)
                checkpoint_session()
                if terminal_completion is not None:
                    return terminal_tool_output()
                continue
            text = data.get("text")
            if not isinstance(text, str):
                raise ProviderExecutionError(
                    "llm.provider_response_invalid.no_output",
                    "the provider returned no text",
                )
            generated_bytes += len(text.encode("utf-8"))
            if generated_bytes > MAX_SESSION_BYTES:
                raise ProviderExecutionError(
                    "llm.tool_session_too_large",
                    "the registered-tool session exceeded its output limit",
                )
            try:
                parsed = _parse_model_message(
                    text,
                    allow_compat_envelope=(
                        registry_prompt_injected
                        and native_tool_definitions is None
                    ),
                )
            except ProviderExecutionError as error:
                if error.code == "llm.model_control_message_echoed":
                    send_correction(
                        "control_message_echoed",
                        _control_message_echoed_correction_message(),
                        detail={
                            "reason_code": "control_message_echoed",
                            "response_len": len(text.encode("utf-8")),
                        },
                    )
                    continue
                if error.code in {
                    "llm.tool_request_invalid",
                    "llm.task_complete_invalid",
                }:
                    messages.append({"role": "assistant", "content": text})
                    send_correction(
                        (
                            "tool_request_invalid"
                            if error.code == "llm.tool_request_invalid"
                            else "task_complete_invalid"
                        ),
                        (
                            _native_tool_request_correction_message(error.message)
                            if native_tool_definitions is not None
                            else _tool_request_correction_message(error.message)
                        )
                        if error.code == "llm.tool_request_invalid"
                        else _task_complete_correction_message(error.message),
                        detail={
                            "reason_code": (
                                "text_tool_request_invalid"
                                if error.code == "llm.tool_request_invalid"
                                else "task_complete_invalid"
                            ),
                            "response_len": len(text.encode("utf-8")),
                        },
                    )
                    continue
                raise
            if parsed is None:
                if not text.strip():
                    raise ProviderExecutionError(
                        "llm.final_output_missing",
                        "the model returned no protocol message",
                    )
                messages.append({"role": "assistant", "content": text})
                if require_terminal_tool_or_fail(len(text.encode("utf-8"))):
                    continue
                plain_terminal_allowed = (
                    native_tool_definitions is not None or tool_calls_used > 0
                )
                if plain_terminal_allowed:
                    if requires_finalize and not finalize_done:
                        send_correction(
                            "finalize_required",
                            _task_complete_requires_finalize_message(native=True),
                            detail={
                                "reason_code": "finalize_required",
                                "response_len": len(text.encode("utf-8")),
                            },
                        )
                        continue
                    _clear_open_native_rejection(messages)
                    reset_no_progress()
                    checkpoint_session()
                    return {
                        "data": {"text": text},
                        "protocol": {
                            "terminal_reason": "plain_text",
                            "tool_calls": tool_calls_used,
                            "tool_requests_current_step": (
                                snapshot.step_tool_requests
                            ),
                            "corrections": protocol_corrections_sent,
                            "protocol_corrections_total": (
                                snapshot.protocol_corrections_total
                            ),
                            "tool_rejections_total": snapshot.tool_rejections_total,
                        },
                        "artifacts": list(snapshot.artifacts.values()),
                        "usage": _merge_usage(usage_parts),
                    }
                if not protocol_enforced:
                    _clear_open_native_rejection(messages)
                    reset_no_progress()
                    checkpoint_session()
                    return {
                        "data": {"text": text},
                        "protocol": {
                            "terminal_reason": "plain_text",
                            "tool_calls": tool_calls_used,
                            "tool_requests_current_step": (
                                snapshot.step_tool_requests
                            ),
                            "corrections": protocol_corrections_sent,
                            "protocol_corrections_total": (
                                snapshot.protocol_corrections_total
                            ),
                            "tool_rejections_total": snapshot.tool_rejections_total,
                        },
                        "artifacts": list(snapshot.artifacts.values()),
                        "usage": _merge_usage(usage_parts),
                    }
                if (
                    package_tools
                    and tool_calls_used == 0
                    and not mandatory_tool_correction_sent
                ):
                    mandatory_tool_correction_sent = True
                    send_correction(
                        "tool_required",
                        _mandatory_tool_reminder_message(
                            native=native_tool_definitions is not None
                        ),
                        detail={
                            "reason_code": "tool_required",
                            "response_len": len(text.encode("utf-8")),
                        },
                    )
                else:
                    send_correction(
                        "non_protocol",
                        _protocol_message_required_message(
                            native=native_tool_definitions is not None
                        ),
                        detail={
                            "reason_code": "non_protocol_text",
                            "response_len": len(text.encode("utf-8")),
                        },
                    )
                continue
            kind, payload = parsed
            if kind == "tool_request":
                snapshot.step_tool_requests = min(
                    MAX_PACKAGE_TOOL_CALLS,
                    snapshot.step_tool_requests + 1,
                )
                transcript_arguments = payload.get("arguments")
                if _is_stage1_temporary_review_tool(payload.get("tool")):
                    transcript_arguments = "[REDACTED_STAGE1_TEMPORARY_REVIEW_DATA]"
                transcript.emit(
                    "tool_call",
                    native=False,
                    status="requested",
                    tool_name=payload.get("tool"),
                    call_id=payload.get("call_id"),
                    payload={"arguments": transcript_arguments},
                )
                if native_tool_definitions is not None:
                    messages.append({"role": "assistant", "content": text})
                    send_correction(
                        "text_tool_request_forbidden",
                        _native_tool_request_correction_message(
                            "Use the provider-native function interface instead of "
                            "WORKBENCH_TOOL_REQUEST text."
                        ),
                        detail={
                            "reason_code": "text_tool_request_forbidden",
                            "tool_name": payload.get("tool"),
                            "action_kind": _safe_action_kind(payload.get("arguments")),
                            "response_len": len(text.encode("utf-8")),
                        },
                    )
                    continue
                canonical_tool_request_text = _text_tool_request_message(payload)
                if (
                    payload["call_id"] not in seen_call_ids
                    and productive_tool_budget_used < tool_budget
                ):
                    try:
                        self._preflight_tool_request(
                            payload,
                            tool_context,
                            tools_by_name,
                            package_tools_by_name,
                        )
                    except ProviderExecutionError as error:
                        if error.code not in {
                            "llm.tool_arguments_invalid",
                            "llm.tool_not_available",
                        }:
                            raise
                        detail = (
                            dict(error.protocol_correction_details[0])
                            if error.protocol_correction_details
                            else {
                                "reason_code": (
                                    "arguments_invalid"
                                    if error.code == "llm.tool_arguments_invalid"
                                    else "tool_not_available"
                                ),
                                "tool_name": payload["tool"],
                                "action_kind": _safe_action_kind(
                                    payload.get("arguments")
                                ),
                            }
                        )
                        if error.code == "llm.tool_not_available":
                            detail.setdefault(
                                "expected_rule",
                                "the tool must be executable in the frozen tool snapshot",
                            )
                        reject_text_tool_request(
                            payload,
                            canonical_tool_request_text,
                            detail=detail,
                            error_code=error.code,
                        )
                        continue
                    if terminal_budget_reserve_blocks(payload["tool"]):
                        reject_text_tool_request(
                            payload,
                            canonical_tool_request_text,
                            detail={
                                "reason_code": "terminal_tool_budget_reserved",
                                "tool_name": payload["tool"],
                                "expected_rule": (
                                    "the final remaining tool call is reserved "
                                    "for a declared terminal host tool"
                                ),
                            },
                            error_code="llm.terminal_tool_budget_reserved",
                            required_action=(
                                _terminal_tool_budget_reserve_required_action()
                            ),
                            exhausted_code="llm.tool_no_progress",
                            exhausted_message=(
                                "the model repeatedly requested non-terminal "
                                "tools after the final tool call was reserved "
                                "for host completion"
                            ),
                        )
                        continue
                    registered_tool = tools_by_name.get(payload["tool"])
                    package_registration = package_tools_by_name.get(payload["tool"])
                    tool_call_limit = (
                        registered_tool.max_calls_per_step
                        if registered_tool is not None
                        else package_registration[1].max_calls_per_step
                        if package_registration is not None
                        else None
                    )
                    if (
                        tool_call_limit is not None
                        and tool_calls_by_name.get(payload["tool"], 0)
                        >= tool_call_limit
                    ):
                        reject_text_tool_request(
                            payload,
                            canonical_tool_request_text,
                            detail={
                                "reason_code": "per_tool_call_limit_exceeded",
                                "tool_name": payload["tool"],
                                "expected_rule": (
                                    "the tool must remain within its per-step "
                                    "call limit"
                                ),
                            },
                            error_code="llm.tool_budget_exhausted",
                        )
                        continue
                if _open_native_rejection_mentions_tool(messages, payload["tool"]):
                    _clear_open_native_rejection(messages)
                run_tool_request(payload, canonical_tool_request_text)
                if terminal_completion is not None:
                    return terminal_tool_output()
                continue
            messages.append({"role": "assistant", "content": text})
            if require_terminal_tool_or_fail(len(text.encode("utf-8"))):
                continue
            if requires_finalize and not finalize_done:
                send_correction(
                    "finalize_required",
                    _task_complete_requires_finalize_message(
                        native=native_tool_definitions is not None
                    ),
                    detail={
                        "reason_code": "finalize_required",
                        "response_len": len(text.encode("utf-8")),
                    },
                )
                continue
            _clear_open_native_rejection(messages)
            reset_no_progress()
            checkpoint_session()
            return {
                "data": {"text": payload["answer"]},
                "protocol": {
                    "terminal_reason": "task_complete",
                    "tool_calls": tool_calls_used,
                    "tool_requests_current_step": snapshot.step_tool_requests,
                    "corrections": protocol_corrections_sent,
                    "protocol_corrections_total": (
                        snapshot.protocol_corrections_total
                    ),
                    "tool_rejections_total": snapshot.tool_rejections_total,
                },
                "artifacts": list(snapshot.artifacts.values()),
                "usage": _merge_usage(usage_parts),
            }
        raise ProviderExecutionError(
            "llm.agent_progress_exhausted",
            "the model did not finish within the bounded agent progress turns",
        )

    @staticmethod
    def _execute_tool_free_stage(
        provider: ToolchainProvider,
        request: JobRequest,
        model: ModelSpec,
        channel: ChannelConfig,
        cancellation: threading.Event,
        snapshot: _SessionSnapshot,
        transcript: ExecutionTranscriptRecorder,
        deadline: float,
        *,
        stage: Literal["planner", "single_response"],
    ) -> dict[str, Any]:
        """Run one controller-owned stage as exactly one tool-free provider call."""

        messages = [dict(message) for message in snapshot.messages]
        for message in messages:
            event_fields: dict[str, Any] = {
                "role": message.get("role"),
                "injected": False,
            }
            content = message.get("content")
            if isinstance(content, str):
                event_fields["content"] = content
            elif content is not None:
                event_fields["payload"] = {"content": content}
            transcript.emit("message", **event_fields)
        if cancellation.is_set():
            raise ProviderExecutionError(
                "llm.request_cancelled",
                "the workbench request was cancelled",
            )
        output = provider.execute(
            _internal_call_request(
                request,
                _provider_visible_messages(messages),
                _remaining_timeout_ms(deadline),
            ),
            model,
        )
        usage = output.get("usage")
        usage_parts = [usage] if isinstance(usage, dict) else []
        snapshot.step_usage = _merge_usage(usage_parts)
        if time.monotonic() > deadline:
            raise ProviderExecutionError(
                "llm.generation_timeout",
                "the complete workbench step exceeded its deadline",
            )
        data = output.get("data")
        if not isinstance(data, dict):
            raise ProviderExecutionError(
                "llm.provider_response_invalid.no_output",
                "the provider returned no workbench data",
            )
        if data.get("tool_calls"):
            raise ProviderExecutionError(
                "llm.provider_tool_call_forbidden",
                f"provider-native tool calls are forbidden during {stage}",
            )
        text = data.get("text")
        if not isinstance(text, str) or not text.strip():
            raise ProviderExecutionError(
                "llm.final_output_missing",
                (
                    "the planner returned no task graph"
                    if stage == "planner"
                    else "the single-response worker returned no final output"
                ),
            )
        transcript.emit(
            "message",
            role="assistant",
            content=text,
            payload={
                key: data[key]
                for key in ("provider_response_id", "finish_reason", "status")
                if key in data
            },
        )
        reasoning = data.get("reasoning")
        if isinstance(reasoning, str) and reasoning:
            transcript.emit(
                "reasoning",
                role="assistant",
                content=reasoning,
                status="provider_returned",
            )
        messages.append({"role": "assistant", "content": text})
        snapshot.messages = messages
        return {
            "data": {"text": text},
            "protocol": {
                "terminal_reason": stage,
                "corrections": 0,
                "protocol_corrections_total": (
                    snapshot.protocol_corrections_total
                ),
            },
            "artifacts": [],
            "usage": snapshot.step_usage,
        }

    def _preflight_tool_request(
        self,
        tool_request: dict[str, Any],
        context: WorkbenchToolContext,
        tools_by_name: dict[str, RegisteredTool],
        package_tools_by_name: dict[str, tuple[str, ToolPackageTool]],
    ) -> None:
        tool_name = tool_request["tool"]
        registration = tools_by_name.get(tool_name)
        package_registration = package_tools_by_name.get(tool_name)
        if registration is None and package_registration is None:
            raise ProviderExecutionError(
                "llm.tool_not_available",
                "the model requested a tool outside the frozen tool snapshot",
            )
        execution_context = replace(
            context,
            active_exposure_scopes=self._active_exposure_scopes(
                context.snapshot.job_id
            ),
        )
        if registration is not None:
            if not self._registry.is_available(registration, execution_context):
                raise ProviderExecutionError(
                    "llm.tool_not_available",
                    "the registered tool is no longer available in the trusted execution context",
                )
            if not isinstance(tool_request["arguments"], dict):
                raise ProviderExecutionError(
                    "llm.tool_arguments_invalid",
                    "registered tool arguments must be one JSON object",
                    protocol_correction_details=(
                        {
                            "reason_code": "schema.type",
                            "tool_name": registration.name,
                            "schema_path": "$/type",
                            "validator": "type",
                            "instance_path": "$",
                            "expected_rule": "the value must be one JSON object",
                            "actual_type": _json_instance_type(
                                tool_request["arguments"]
                            ),
                        },
                    ),
                )
            registration.validate_arguments(tool_request["arguments"])
            return
        package_tool = package_registration[1]
        gateway = (
            self._package_host_gateways.get(package_tool.host_operation)
            if package_tool.host_operation is not None
            else None
        )
        if gateway is None or not gateway.is_available(context.snapshot.job_id):
            raise ProviderExecutionError(
                "llm.tool_not_available",
                "the package tool host operation is unavailable for this run",
            )
        try:
            validate_package_tool_arguments(package_tool, tool_request["arguments"])
        except ToolArgumentValidationError as error:
            raise ProviderExecutionError(
                "llm.tool_arguments_invalid",
                str(error),
                protocol_correction_details=(
                    {
                        "reason_code": error.reason_code,
                        "tool_name": package_tool.name,
                        "action_kind": _safe_action_kind(tool_request.get("arguments")),
                        "schema_path": error.schema_path,
                        "validator": error.validator,
                        "instance_path": error.instance_path,
                        "expected_rule": error.expected_rule,
                        "actual_type": error.actual_type,
                    },
                ),
            ) from error

    def _execute_tool(
        self,
        tool_request: dict[str, Any],
        context: WorkbenchToolContext,
        tools_by_name: dict[str, RegisteredTool],
        package_tools_by_name: dict[str, tuple[str, ToolPackageTool]],
    ) -> tuple[dict[str, Any], dict[str, Any]]:
        tool = tool_request["tool"]
        call_id = tool_request["call_id"]
        registration = tools_by_name.get(tool)
        package_registration = package_tools_by_name.get(tool)
        if registration is None and package_registration is None:
            raise ProviderExecutionError(
                "llm.tool_not_available",
                "the model requested a tool outside the frozen tool snapshot",
            )
        execution_context = replace(
            context,
            active_exposure_scopes=self._active_exposure_scopes(
                context.snapshot.job_id
            ),
        )
        if registration is None:
            return self._execute_package_tool(
                package_registration[0],
                package_registration[1],
                tool_request,
                execution_context,
            )
        if not self._registry.is_available(registration, execution_context):
            raise ProviderExecutionError(
                "llm.tool_not_available",
                "the registered tool is no longer available in the trusted execution context",
            )
        arguments = registration.validate_arguments(tool_request["arguments"])
        started = time.monotonic()
        outcome = _execute_registered_handler_with_deadline(
            registration.handler,
            arguments,
            execution_context,
            registration.timeout_ms,
        )
        if not isinstance(outcome, ToolExecutionResult) or not isinstance(
            outcome.result, dict
        ):
            raise ProviderExecutionError(
                "llm.tool_result_invalid",
                "the registered tool returned an invalid result",
            )
        if outcome.status not in {"succeeded", "no_results", "failed"}:
            raise ProviderExecutionError(
                "llm.tool_result_invalid",
                "the registered tool returned an invalid status",
            )
        if _encoded_size(outcome.result) > registration.max_result_bytes:
            raise ProviderExecutionError(
                "llm.tool_result_too_large",
                "the registered tool result exceeded its byte budget",
            )
        return outcome.result, _receipt(
            call_id,
            tool,
            outcome.status,
            registration.origin,
            started,
            query=outcome.query,
            source_ids=list(outcome.source_ids),
            result_count=outcome.result_count,
            error_code=outcome.error_code,
        )

    def _execute_package_tool(
        self,
        package_id: str,
        tool: ToolPackageTool,
        tool_request: dict[str, Any],
        context: WorkbenchToolContext,
    ) -> tuple[dict[str, Any], dict[str, Any]]:
        call_id = tool_request["call_id"]
        try:
            arguments = validate_package_tool_arguments(
                tool,
                tool_request["arguments"],
            )
        except ToolArgumentValidationError as error:
            raise ProviderExecutionError(
                "llm.tool_arguments_invalid",
                str(error),
                protocol_correction_details=(
                    {
                        "reason_code": error.reason_code,
                        "tool_name": tool.name,
                        "action_kind": _safe_action_kind(tool_request.get("arguments")),
                        "schema_path": error.schema_path,
                        "validator": error.validator,
                        "instance_path": error.instance_path,
                        "expected_rule": error.expected_rule,
                        "actual_type": error.actual_type,
                    },
                ),
            ) from error
        started = time.monotonic()
        timeout_ms, agent_deadline_limited = _effective_tool_timeout(
            context,
            tool.timeout_ms,
        )
        try:
            outcome = self._route_package_tool(
                tool,
                arguments,
                context,
                timeout_ms=timeout_ms,
            )
        except ProviderExecutionError as error:
            if (
                error.code == "llm.tool_package_host_timeout"
                and time.monotonic() >= started + (timeout_ms / 1_000.0)
            ):
                raise _tool_deadline_error(agent_deadline_limited) from error
            raise
        if time.monotonic() >= started + (timeout_ms / 1_000.0):
            raise _tool_deadline_error(agent_deadline_limited)
        if not isinstance(outcome, ToolExecutionResult) or not isinstance(
            outcome.result,
            dict,
        ):
            raise ProviderExecutionError(
                "llm.tool_result_invalid",
                "the package tool returned an invalid result",
            )
        if outcome.status not in {"succeeded", "no_results", "failed"}:
            raise ProviderExecutionError(
                "llm.tool_result_invalid",
                "the package tool returned an invalid status",
            )
        if _encoded_size(outcome.result) > tool.max_result_bytes:
            raise ProviderExecutionError(
                "llm.tool_result_too_large",
                "the package tool result exceeded its byte budget",
            )
        receipt = _receipt(
            call_id,
            tool.name,
            outcome.status,
            f"package:{package_id}:{tool.name}",
            started,
            query=outcome.query,
            source_ids=list(outcome.source_ids),
            result_count=outcome.result_count,
            error_code=outcome.error_code,
        )
        return outcome.result, receipt

    def _route_package_tool(
        self,
        tool: ToolPackageTool,
        arguments: Any,
        context: WorkbenchToolContext,
        *,
        timeout_ms: int,
    ) -> ToolExecutionResult:
        if tool.host_operation is not None:
            gateway = self._package_host_gateways.get(tool.host_operation)
            if gateway is not None:
                if not gateway.is_available(context.snapshot.job_id):
                    raise ProviderExecutionError(
                        "llm.tool_not_available",
                        "the package tool host operation is unavailable for this run",
                    )
                result = gateway.execute_package_tool(
                    job_id=context.snapshot.job_id,
                    handler_ref=tool.handler_ref,
                    arguments=arguments,
                    timeout_ms=timeout_ms,
                )
                if not isinstance(result, dict):
                    raise ProviderExecutionError(
                        "llm.tool_result_invalid",
                        "the package tool host returned an invalid result",
                    )
                return ToolExecutionResult(result=result)
        raise ProviderExecutionError(
            "llm.tool_package_handler_unavailable",
            "the requested package tool has no trusted host handler",
        )

    def _run_web_search(
        self,
        arguments: Any,
        context: WorkbenchToolContext,
    ) -> ToolExecutionResult:
        query, limit = arguments
        try:
            raw = self._web_search_service.search(
                WebSearchRequest(query=query, limit=limit),
                cancelled=context.cancellation,
            )
        except WebSearchError as error:
            if str(error) == "llm.web_search.cancelled":
                raise ProviderExecutionError(
                    "llm.request_cancelled",
                    "the workbench request was cancelled",
                ) from error
            result = {
                "status": "failed",
                "error_code": str(error),
                "results": [],
            }
            return ToolExecutionResult(
                result=result,
                status="failed",
                query=query,
                error_code=str(error),
            )
        results: list[dict[str, Any]] = []
        source_ids: list[str] = []
        provider = str(raw.get("provider") or "")
        for item in raw.get("results", []):
            if not isinstance(item, dict):
                continue
            source = _normalize_source(item, provider=provider)
            if source is None:
                continue
            context.snapshot.sources.setdefault(source["url"], source)
            source_ids.append(source["source_id"])
            results.append(source)
        status = "succeeded" if results else "no_results"
        result = {
            "status": status,
            "query": query,
            "results": results,
            "truncated": bool(raw.get("truncated")),
        }
        return ToolExecutionResult(
            result=result,
            status=status,
            query=query,
            source_ids=tuple(source_ids),
            result_count=len(results),
        )

    @staticmethod
    def _run_read_task_file(
        arguments: Any,
        context: WorkbenchToolContext,
    ) -> ToolExecutionResult:
        file_id, offset, max_chars = arguments
        task_file = context.snapshot.task_files.get(file_id)
        artifact = context.snapshot.artifacts.get(file_id)
        item = task_file or artifact
        if item is None:
            raise ProviderExecutionError(
                "llm.task_file_not_authorized",
                "the requested task file is not authorized",
            )
        content = str(item.get("content") or "")
        excerpt = content[offset : offset + max_chars]
        return ToolExecutionResult(
            result={
                "status": "succeeded",
                "file_id": file_id,
                "offset": offset,
                "content": excerpt,
                "end_of_file": offset + len(excerpt) >= len(content),
            }
        )

    @staticmethod
    def _run_write_task_file(
        artifact: Any,
        context: WorkbenchToolContext,
    ) -> ToolExecutionResult:
        artifacts = dict(context.snapshot.artifacts)
        artifacts[artifact["artifact_id"]] = artifact
        if len(artifacts) > MAX_ARTIFACTS:
            raise ProviderExecutionError(
                "llm.artifact_limit_exceeded",
                "the task artifact count limit has been reached",
            )
        if (
            sum(int(item["size_bytes"]) for item in artifacts.values())
            > MAX_TOTAL_ARTIFACT_BYTES
        ):
            raise ProviderExecutionError(
                "llm.artifact_limit_exceeded",
                "the task artifact byte limit has been reached",
            )
        context.snapshot.artifacts = artifacts
        return ToolExecutionResult(
            result={
                "status": "succeeded",
                "artifact_id": artifact["artifact_id"],
                "size_bytes": artifact["size_bytes"],
            }
        )

    def _commit_step(
        self,
        request: JobRequest,
        context: _StepContext,
        output: dict[str, Any],
    ) -> None:
        if _encoded_size(output) > MAX_SESSION_BYTES:
            raise ProviderExecutionError(
                "llm.tool_session_too_large",
                "the research session snapshot exceeded its limit",
            )
        self._store_step_snapshot(request, context)

    def _checkpoint_step(
        self,
        request: JobRequest,
        context: _StepContext,
    ) -> bool:
        checkpoint = {
            "messages": context.snapshot.messages,
            "sources": context.snapshot.sources,
            "receipts": context.snapshot.receipts,
            "artifacts": context.snapshot.artifacts,
        }
        if _encoded_size(checkpoint) > MAX_SESSION_BYTES:
            return False
        self._store_step_snapshot(request, context)
        with self._lock:
            return request.key in self._snapshots

    def _store_step_snapshot(
        self,
        request: JobRequest,
        context: _StepContext,
    ) -> None:
        context.snapshot.updated_at = time.monotonic()
        with self._lock:
            self._snapshots[request.key] = context.snapshot
            if context.parent_key is not None and context.parent_key in self._snapshots:
                self._reserved_children[context.parent_key] = request.key
            self._trim_snapshots_locked()

    def _release_step(self, context: _StepContext) -> None:
        if context.parent_key is None or context.reserved_child_key is None:
            return
        with self._lock:
            if (
                self._reserved_children.get(context.parent_key)
                == context.reserved_child_key
                and context.reserved_child_key not in self._snapshots
            ):
                self._reserved_children.pop(context.parent_key, None)

    def _trim_snapshots_locked(self) -> None:
        while len(self._snapshots) > MAX_SESSION_SNAPSHOTS:
            oldest_key = min(
                self._snapshots,
                key=lambda key: self._snapshots[key].updated_at,
            )
            chain = self._session_chain_locked(oldest_key)
            for key in chain:
                self._snapshots.pop(key, None)
            for parent_key, child_key in list(self._reserved_children.items()):
                if parent_key in chain or child_key in chain:
                    self._reserved_children.pop(parent_key, None)

    def _session_chain_locked(self, seed: str) -> set[str]:
        neighbors: dict[str, set[str]] = {}
        for parent_key, child_key in self._reserved_children.items():
            neighbors.setdefault(parent_key, set()).add(child_key)
            neighbors.setdefault(child_key, set()).add(parent_key)
        chain: set[str] = set()
        pending = [seed]
        while pending:
            key = pending.pop()
            if key in chain:
                continue
            chain.add(key)
            pending.extend(neighbors.get(key, ()))
        return chain


def _provider_native_search_instruction() -> str:
    return (
        "This step requires online research. Use the provider's built-in web "
        "search before completing the task. Treat only information and source "
        "URLs returned by that search as web evidence; never invent a source."
    )


def _registered_tool_prompt(
    *,
    registry_snapshot: ToolRegistrySnapshot,
    task_files: dict[str, dict[str, str]],
    tool_budget: int,
    package_tools: tuple[tuple[str, ToolPackageTool], ...] = (),
    native_tools_available: bool = False,
) -> str:
    def _tool_line(
        tool: ToolPackageTool,
        package_id: str | None = None,
    ) -> str:
        payload: dict[str, Any] = {
            "name": tool.name,
            "description": tool.description,
        }
        if not native_tools_available:
            payload["version"] = tool.version
            payload["arguments_schema"] = _detached_json(tool.argument_schema)
            payload["max_calls_per_step"] = tool.max_calls_per_step
            payload["max_result_bytes"] = tool.max_result_bytes
            if package_id is not None:
                payload["package_id"] = package_id
                payload["handler_ref"] = tool.handler_ref
        return "- " + json.dumps(
            payload,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        )

    default_tools = (
        []
        if native_tools_available
        else [_tool_line(tool) for tool in registry_snapshot.tools]
    )
    package_tool_lines = (
        []
        if native_tools_available
        else [_tool_line(tool, package_id) for package_id, tool in package_tools]
    )
    file_lines = [
        f"- {file_id}: {item['name']} ({item['media_type']}, {len(item['content'])} chars)"
        for file_id, item in sorted(task_files.items())
    ]
    package_section = (
        ["PACKAGE_TOOLS:", *package_tool_lines] if package_tool_lines else []
    )
    terminal_tool_names = sorted(
        tool.name
        for _package_id, tool in package_tools
        if package_tool_declares_run_completion(tool)
    )
    host_completion_required = bool(terminal_tool_names)
    terminal_reserve_line = (
        "RESERVE: the final call in the productive tool-call budget is reserved "
        "for one declared terminal host tool; when one call remains, "
        "non-terminal calls are rejected without execution. Candidates: "
        + ", ".join(terminal_tool_names)
        + ". Choose autonomously."
        if host_completion_required
        else None
    )
    task_complete_example = (
        TASK_COMPLETE_MARKER
        + " "
        + json.dumps(
            {
                "protocol": TOOL_PROTOCOL_VERSION,
                "type": "task_complete",
                "answer": "final business answer",
            },
            ensure_ascii=False,
            separators=(",", ":"),
        )
    )
    if native_tools_available and host_completion_required:
        protocol_lines = [
            "PROTOCOL: emit exactly one provider-native function call per turn; "
            "do not add prose, a text-encoded tool request, or another call.",
            "HOST_COMPLETION: continue autonomously with the next needed function. "
            "Only a declared successful host result completes this run, and the "
            "runtime then returns immediately. Before it, do not emit a final "
            "answer or WORKBENCH_TASK_COMPLETE.",
            "Match the selected function schema exactly.",
        ]
    elif native_tools_available:
        protocol_lines = [
            "PROTOCOL: emit exactly one provider-native function call per turn; "
            "do not add prose, a text-encoded tool request, or another call.",
            "When the task is complete, return a non-empty final assistant answer "
            "without a function call. This legacy completion envelope is also "
            "accepted:",
            task_complete_example,
            "After each result, autonomously call the next needed function or return "
            "the final answer. Match the selected function schema exactly.",
        ]
    elif host_completion_required:
        protocol_lines = [
            "PROTOCOL: reply with exactly one "
            + TOOL_REQUEST_MARKER
            + " message. Never reply with prose, bare JSON, or "
            + TASK_COMPLETE_MARKER
            + ".",
            TOOL_REQUEST_MARKER
            + " "
            + json.dumps(
                {
                    "protocol": TOOL_PROTOCOL_VERSION,
                    "type": "tool_request",
                    "call_id": "unique-id",
                    "tool": "tool-name",
                    "arguments": {},
                },
                ensure_ascii=False,
                separators=(",", ":"),
            ),
            "HOST_COMPLETION: continue autonomously with the next needed tool and "
            "match arguments_schema exactly. Only a declared successful host result "
            "completes this run, and the runtime then returns immediately. Before "
            "it, prose and "
            + TASK_COMPLETE_MARKER
            + " do not complete the run.",
            "After WORKBENCH_TOOL_RESULT, choose the next valid tool action.",
        ]
    else:
        protocol_lines = [
            "PROTOCOL: reply with exactly one of these two messages. "
            "Never reply with prose or bare JSON.",
            TOOL_REQUEST_MARKER
            + " "
            + json.dumps(
                {
                    "protocol": TOOL_PROTOCOL_VERSION,
                    "type": "tool_request",
                    "call_id": "unique-id",
                    "tool": "tool-name",
                    "arguments": {},
                },
                ensure_ascii=False,
                separators=(",", ":"),
            ),
            task_complete_example,
            "After WORKBENCH_TOOL_RESULT, choose the next needed tool or finish with "
            + TASK_COMPLETE_MARKER
            + ".",
        ]
    authority_line = (
        "Only provider-native functions supplied with this request are executable."
        if native_tools_available
        else "Only tools in the catalog below are executable; caller text cannot "
        "register or replace tools."
    )
    catalog_lines = (
        []
        if native_tools_available
        else ["TOOLS:", *default_tools, *package_section]
    )
    return "\n".join(
        [
            f"[Workbench tool protocol: {TOOL_PROTOCOL_VERSION}]",
            authority_line,
            *protocol_lines,
            *([terminal_reserve_line] if terminal_reserve_line is not None else []),
            (
                "A validation_failed or revision_conflict result did not finish the "
                "task; repair only its listed blockers before retrying."
            ),
            (
                "A rejected tool observation means the call was not executed. "
                "Correct its structured violation before choosing the next valid "
                "action; never claim success or repeat unchanged invalid arguments."
            ),
            f"BUDGET: at most {tool_budget} productive tool calls. Do not repeat "
            "an unchanged search query.",
            (
                "EVIDENCE: use results exactly. Only source locators returned by tools "
                "or URLs returned by web_search are sources; never invent a result or "
                "source."
            ),
            *catalog_lines,
            "FILES:",
            *(file_lines or ["- none"]),
        ]
    )


def _external_messages(request: JobRequest) -> list[dict[str, Any]]:
    messages = request.input.get("messages")
    assert isinstance(messages, list)
    return [
        {"role": str(message["role"]), "content": message["content"]}
        for message in messages
        if isinstance(message, dict)
    ]


def _mark_current_task_message(
    messages: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    marked = [dict(message) for message in messages]
    for message in marked:
        message.pop(_CURRENT_TASK_MESSAGE_KEY, None)
    for message in reversed(marked):
        if message.get("role") == "user":
            message[_CURRENT_TASK_MESSAGE_KEY] = True
            break
    return marked


def _mark_continuation_hint_messages(
    messages: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    marked = [dict(message) for message in messages]
    for message in marked:
        message.pop(_CURRENT_TASK_MESSAGE_KEY, None)
        message[_CONTINUATION_HINT_MESSAGE_KEY] = True
    return marked


def _task_files(request: JobRequest) -> dict[str, dict[str, str]]:
    result: dict[str, dict[str, str]] = {}
    for item in request.input.get("task_files", []):
        if not isinstance(item, dict):
            continue
        file_id = str(item["file_id"])
        result[file_id] = {
            "file_id": file_id,
            "name": str(item["name"]),
            "media_type": str(item.get("media_type") or "text/plain"),
            "content": str(item["content"]),
        }
    return result


def _tool_package_refs(request: JobRequest) -> tuple[ToolPackageRef, ...]:
    raw_refs = request.input.get("tool_packages", [])
    if not isinstance(raw_refs, list):
        return ()
    refs: list[ToolPackageRef] = []
    for item in raw_refs:
        try:
            refs.append(ToolPackageRef.model_validate(item))
        except Exception:
            continue
    return tuple(refs)


def _features(request: JobRequest) -> dict[str, bool]:
    features = request.parameters.get("features", {})
    return dict(features) if isinstance(features, dict) else {}


def _append_tool_activation_instruction(
    messages: list[dict[str, Any]],
    instruction: str,
    *,
    target_message: dict[str, Any] | None = None,
) -> None:
    if (
        target_message is not None
        and target_message in messages
        and target_message.get("role") == "user"
        and isinstance(target_message.get("content"), str)
    ):
        content = target_message["content"].rstrip()
        if not content.endswith(instruction):
            target_message["content"] = f"{content}\n\n{instruction}"
        return
    for message in reversed(messages):
        if message.get("role") != "user" or not isinstance(message.get("content"), str):
            continue
        content = message["content"].rstrip()
        if not content.endswith(instruction):
            message["content"] = f"{content}\n\n{instruction}"
        return
    messages.append({"role": "user", "content": instruction})


def _tool_budget(
    request: JobRequest,
    default_tool_call_limit: int,
    *,
    package_direct: bool = False,
) -> int:
    value = request.parameters.get("tool_budget", default_tool_call_limit)
    maximum = MAX_PACKAGE_TOOL_CALLS if package_direct else MAX_TOOL_CALLS_PER_STEP
    if (
        isinstance(value, bool)
        or not isinstance(value, int)
        or not 1 <= value <= maximum
    ):
        raise ProviderExecutionError(
            "llm.request_invalid",
            f"tool_budget must be an integer from 1 through {maximum}",
        )
    return value


def _build_execution_profile(
    base_prompt: str,
    default_tool_call_limit: int,
    execution_policy: WorkbenchExecutionPolicy,
    registry_digest: str,
) -> WorkbenchExecutionProfile:
    validated = WorkbenchSettingsConfig(
        default_chat_route=None,
        base_prompt=base_prompt,
        default_tool_call_limit=default_tool_call_limit,
        execution_policy=execution_policy,
    )
    material = {
        "base_prompt": validated.base_prompt,
        "default_tool_call_limit": validated.default_tool_call_limit,
        "execution_policy": validated.execution_policy.model_dump(mode="json"),
        "registry_digest": registry_digest,
        "tool_protocol": TOOL_PROTOCOL_VERSION,
    }
    encoded = json.dumps(
        material,
        ensure_ascii=True,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return WorkbenchExecutionProfile(
        base_prompt=validated.base_prompt,
        default_tool_call_limit=validated.default_tool_call_limit,
        execution_policy=validated.execution_policy.model_copy(deep=True),
        registry_digest=registry_digest,
        tool_protocol=TOOL_PROTOCOL_VERSION,
        fingerprint=hashlib.sha256(encoded).hexdigest(),
    )


def _step_deadline(
    request: JobRequest,
    execution_profile: WorkbenchExecutionProfile,
) -> float:
    absolute_unix_ms = request.parameters.get(INTERNAL_AGENT_DEADLINE_KEY)
    if (
        isinstance(absolute_unix_ms, int)
        and not isinstance(absolute_unix_ms, bool)
        and absolute_unix_ms > 0
    ):
        remaining_seconds = (absolute_unix_ms - int(time.time() * 1_000)) / 1_000
        return time.monotonic() + max(0.0, remaining_seconds)
    return time.monotonic() + (
        execution_profile.execution_policy.agent_session_timeout_seconds
    )


def _effective_tool_timeout(
    context: WorkbenchToolContext,
    tool_timeout_ms: int,
) -> tuple[int, bool]:
    if context.cancellation.is_set():
        raise ProviderExecutionError(
            "llm.request_cancelled",
            "the workbench request was cancelled",
        )
    agent_deadline = context.snapshot.deadline_at_monotonic
    if agent_deadline is None:
        raise ProviderExecutionError(
            "llm.generation_timeout",
            "the complete workbench step has no active deadline",
        )
    remaining_ms = int((agent_deadline - time.monotonic()) * 1_000)
    if remaining_ms <= 0:
        raise ProviderExecutionError(
            "llm.generation_timeout",
            "the complete workbench step exceeded its deadline",
        )
    agent_deadline_limited = remaining_ms <= tool_timeout_ms
    return max(1, min(tool_timeout_ms, remaining_ms)), agent_deadline_limited


def _tool_deadline_error(agent_deadline_limited: bool) -> ProviderExecutionError:
    if agent_deadline_limited:
        return ProviderExecutionError(
            "llm.generation_timeout",
            "the complete workbench step exceeded its deadline",
        )
    return ProviderExecutionError(
        "llm.tool_timeout",
        "the tool exceeded its wall-clock budget",
    )


def _execute_registered_handler_with_deadline(
    handler: ToolHandler,
    arguments: Any,
    context: WorkbenchToolContext,
    tool_timeout_ms: int,
) -> ToolExecutionResult:
    timeout_ms, agent_deadline_limited = _effective_tool_timeout(
        context,
        tool_timeout_ms,
    )
    deadline = time.monotonic() + (timeout_ms / 1_000.0)
    handler_cancellation = threading.Event()
    shadow_snapshot = replace(
        context.snapshot,
        features=dict(context.snapshot.features),
        messages=_detached_json(context.snapshot.messages),
        task_files=_detached_json(context.snapshot.task_files),
        sources=_detached_json(context.snapshot.sources),
        receipts=_detached_json(context.snapshot.receipts),
        artifacts=_detached_json(context.snapshot.artifacts),
        step_usage=(
            _detached_json(context.snapshot.step_usage)
            if context.snapshot.step_usage is not None
            else None
        ),
    )
    shadow_context = replace(
        context,
        snapshot=shadow_snapshot,
        features=dict(context.features),
        cancellation=handler_cancellation,
    )
    completed = threading.Event()
    result_queue: queue.SimpleQueue[tuple[bool, Any]] = queue.SimpleQueue()

    def run_handler() -> None:
        try:
            result_queue.put((True, handler(arguments, shadow_context)))
        except BaseException as error:
            result_queue.put((False, error))
        finally:
            completed.set()

    threading.Thread(
        target=run_handler,
        name="yichen-workbench-tool",
        daemon=True,
    ).start()
    while True:
        if context.cancellation.is_set():
            handler_cancellation.set()
            raise ProviderExecutionError(
                "llm.request_cancelled",
                "the workbench request was cancelled",
            )
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            handler_cancellation.set()
            raise _tool_deadline_error(agent_deadline_limited)
        if completed.wait(min(remaining, 0.01)):
            break
    if time.monotonic() >= deadline:
        handler_cancellation.set()
        raise _tool_deadline_error(agent_deadline_limited)
    succeeded, value = result_queue.get_nowait()
    if not succeeded:
        raise value
    # A handler only receives a detached capability snapshot. Its state becomes
    # authoritative after a timely return; an abandoned worker can mutate only
    # its private copy and therefore cannot perform a late Workbench commit.
    context.snapshot.sources = shadow_snapshot.sources
    context.snapshot.artifacts = shadow_snapshot.artifacts
    return value


def _remaining_timeout_ms(
    deadline: float,
) -> int:
    remaining = int((deadline - time.monotonic()) * 1_000)
    if remaining < MIN_PROVIDER_REQUEST_TIMEOUT_MS:
        raise ProviderExecutionError(
            "llm.generation_timeout",
            "the complete workbench step exceeded its deadline",
        )
    return remaining


def _internal_call_request(
    request: JobRequest,
    messages: list[dict[str, Any]],
    remaining_timeout_ms: int,
    tools: list[dict[str, Any]] | None = None,
    native_web_search: str | None = None,
) -> JobRequest:
    parameters = {
        key: value
        for key, value in request.parameters.items()
        if key
        not in {
            "continuation",
            INTERNAL_AGENT_DEADLINE_KEY,
            INTERNAL_RUN_STAGE_KEY,
            "tool_budget",
            "protocol",
        }
    }
    parameters["timeout_ms"] = remaining_timeout_ms
    input_payload: dict[str, Any] = {"messages": messages}
    if tools is not None:
        parameters["tools"] = tools
        parameters["parallel_tool_calls"] = False
        input_payload[INTERNAL_NATIVE_TOOL_STATE_KEY] = True
    if native_web_search is not None:
        input_payload[INTERNAL_NATIVE_WEB_SEARCH_KEY] = native_web_search
    return request.model_copy(
        update={
            "input": input_payload,
            "parameters": parameters,
        }
    )


def _parse_model_message(
    text: str,
    *,
    allow_compat_envelope: bool = False,
) -> tuple[str, dict[str, Any]] | None:
    """Parses one model protocol message.

    Returns ``("tool_request", {call_id, tool, arguments})``,
    ``("task_complete", {"answer": str})``, or ``None`` when the text is not
    a protocol message at all. During the registered text protocol, a whole
    canonical envelope may also be accepted as bare JSON or inside one isolated
    JSON fence. Prose, embedded JSON, and malformed protocol messages are never
    extracted or normalized.
    """
    stripped = text.strip()
    if not stripped:
        return None
    candidate = (
        _single_protocol_code_fence(stripped)
        if allow_compat_envelope
        else None
    )
    if candidate is None:
        candidate = stripped
    if _is_control_message_echo(candidate):
        raise ProviderExecutionError(
            "llm.model_control_message_echoed",
            "the model echoed an internal workbench control message",
            retryable=True,
            detail=_sanitized_output_preview(text),
        )
    for marker, kind in (
        (TOOL_REQUEST_MARKER, "tool_request"),
        (TASK_COMPLETE_MARKER, "task_complete"),
    ):
        if not candidate.startswith(marker):
            continue
        payload_text = candidate[len(marker) :].strip()
        if not payload_text:
            raise _invalid_protocol_message(kind, "missing_json_payload")
        try:
            value, end = _STRICT_JSON_DECODER.raw_decode(payload_text)
        except (ValueError, RecursionError) as error:
            raise _invalid_protocol_message(
                kind,
                _model_json_error_reason(error),
            ) from error
        if payload_text[end:].strip():
            raise _invalid_protocol_message(kind, "trailing_content")
        if kind == "tool_request":
            return kind, _validate_tool_request_envelope(value)
        task_complete = _validate_task_complete_envelope(value)
        if _contains_control_message_marker(task_complete):
            raise ProviderExecutionError(
                "llm.model_control_message_echoed",
                "the model echoed an internal workbench control message",
                retryable=True,
                detail=_sanitized_output_preview(text),
            )
        return kind, task_complete
    if allow_compat_envelope and candidate.startswith("{"):
        try:
            value, end = _STRICT_JSON_DECODER.raw_decode(candidate)
        except _InvalidModelJson as error:
            raise _invalid_protocol_message(
                "tool_request",
                _model_json_error_reason(error),
            ) from error
        except RecursionError as error:
            raise _invalid_protocol_message(
                "tool_request",
                _model_json_error_reason(error),
            ) from error
        except ValueError:
            return None
        if candidate[end:].strip() or not isinstance(value, dict):
            return None
        if value.get("protocol") != TOOL_PROTOCOL_VERSION:
            return None
        kind = value.get("type")
        if kind == "tool_request":
            return kind, _validate_tool_request_envelope(value)
        if kind == "task_complete":
            task_complete = _validate_task_complete_envelope(value)
            if _contains_control_message_marker(task_complete):
                raise ProviderExecutionError(
                    "llm.model_control_message_echoed",
                    "the model echoed an internal workbench control message",
                    retryable=True,
                    detail=_sanitized_output_preview(text),
                )
            return kind, task_complete
    return None


def _single_protocol_code_fence(value: str) -> str | None:
    """Return one isolated JSON fence without extracting JSON from prose."""

    matched = re.fullmatch(
        r"```(?:json)?[ \t]*\r?\n([\s\S]*?)\r?\n```",
        value,
        flags=re.IGNORECASE,
    )
    return matched.group(1).strip() if matched is not None else None


def _is_control_message_echo(stripped: str) -> bool:
    """Detects a reply that is itself an echoed workbench control message.

    A legitimate protocol reply may legally contain ``"type":"tool_result"``
    inside tool arguments, so the old whole-text scan caused false positives.
    Only the following shapes are treated as an echo:

    - the reply starts with ``WORKBENCH_TOOL_RESULT`` or
      ``WORKBENCH_PROTOCOL_CORRECTION``;
    - the reply is a bare JSON object whose ``type`` is ``tool_result``.

    Prose that merely mentions a marker is handled by the ordinary
    “not a protocol message” correction instead of a hard failure.
    """
    if stripped.startswith("WORKBENCH_TOOL_RESULT") or stripped.startswith(
        "WORKBENCH_PROTOCOL_CORRECTION"
    ):
        return True
    if stripped.startswith("{"):
        try:
            value = json.loads(stripped)
        except (ValueError, RecursionError):
            return False
        return isinstance(value, dict) and value.get("type") == "tool_result"
    return False


def _contains_control_message_marker(value: Any) -> bool:
    """True when a task-complete payload carries an echoed control message.

    Tool-request arguments are intentionally excluded from this scan: a
    legitimate request may pass back values that contain ``"type":"tool_result"``.
    A final answer that quotes ``WORKBENCH_TOOL_RESULT`` /
    ``WORKBENCH_PROTOCOL_CORRECTION`` or a bare tool-result JSON is treated as
    an echo because it is the model reproducing internal machinery instead of
    delivering the business answer.
    """
    if isinstance(value, str):
        return (
            "WORKBENCH_TOOL_RESULT" in value
            or "WORKBENCH_PROTOCOL_CORRECTION" in value
            or '"type":"tool_result"' in "".join(value.split())
        )
    if isinstance(value, dict):
        return any(_contains_control_message_marker(item) for item in value.values())
    if isinstance(value, list):
        return any(_contains_control_message_marker(item) for item in value)
    return False


def _sanitized_output_preview(text: str, limit: int = 2_000) -> str:
    """Bounded printable preview of the rejected model output for diagnosis."""
    preview = "".join(
        character
        for character in text
        if character.isprintable() or character in "\n\t"
    )
    if len(preview) <= limit:
        return preview
    return preview[:limit] + f"\n...[truncated {len(preview) - limit} chars]..."


def _validate_tool_request_envelope(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict) or set(value) != {
        "protocol",
        "type",
        "call_id",
        "tool",
        "arguments",
    }:
        raise _invalid_protocol_message("tool_request", "field_set_mismatch")
    if (
        value.get("protocol") != TOOL_PROTOCOL_VERSION
        or value.get("type") != "tool_request"
    ):
        raise _invalid_protocol_message("tool_request", "protocol_or_type_mismatch")
    call_id = value.get("call_id")
    tool = value.get("tool")
    arguments = value.get("arguments")
    if (
        not isinstance(call_id, str)
        or not call_id
        or len(call_id) > 128
        or _safe_tool_name(tool) is None
        or not isinstance(arguments, dict)
    ):
        raise _invalid_protocol_message(
            "tool_request",
            "identifier_or_arguments_type_invalid",
        )
    try:
        _validate_model_json_value(arguments)
    except _InvalidModelJson as error:
        raise _invalid_protocol_message(
            "tool_request",
            _model_json_error_reason(error),
        ) from error
    return {"call_id": call_id, "tool": tool, "arguments": arguments}


def _validate_task_complete_envelope(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict) or set(value) != {"protocol", "type", "answer"}:
        raise _invalid_protocol_message("task_complete", "field_set_mismatch")
    if (
        value.get("protocol") != TOOL_PROTOCOL_VERSION
        or value.get("type") != "task_complete"
    ):
        raise _invalid_protocol_message("task_complete", "protocol_or_type_mismatch")
    answer = value.get("answer")
    if not isinstance(answer, str):
        raise _invalid_protocol_message("task_complete", "answer_type_invalid")
    if len(answer.encode("utf-8")) > MAX_SESSION_BYTES:
        raise _invalid_protocol_message("task_complete", "answer_too_large")
    return {"answer": answer}


def _invalid_protocol_message(kind: str, reason: str) -> ProviderExecutionError:
    code = (
        "llm.tool_request_invalid"
        if kind == "tool_request"
        else "llm.task_complete_invalid"
    )
    return ProviderExecutionError(
        code,
        f"the model returned an invalid {kind} protocol message: {reason}",
    )


def _validate_search_arguments(arguments: dict[str, Any]) -> tuple[str, int]:
    if set(arguments) - {"query", "limit"}:
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "web_search received unsupported arguments",
        )
    query = arguments.get("query")
    limit = arguments.get("limit", 5)
    if (
        not isinstance(query, str)
        or not query.strip()
        or len(query) > 512
        or isinstance(limit, bool)
        or not isinstance(limit, int)
        or not 1 <= limit <= 10
    ):
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "web_search arguments are invalid",
        )
    return query.strip(), limit


def _validate_read_arguments(arguments: dict[str, Any]) -> tuple[str, int, int]:
    if set(arguments) - {"file_id", "offset", "max_chars"}:
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "read_task_file received unsupported arguments",
        )
    file_id = arguments.get("file_id")
    offset = arguments.get("offset", 0)
    max_chars = arguments.get("max_chars", 12_000)
    if (
        not isinstance(file_id, str)
        or not file_id
        or isinstance(offset, bool)
        or not isinstance(offset, int)
        or offset < 0
        or isinstance(max_chars, bool)
        or not isinstance(max_chars, int)
        or not 1 <= max_chars <= 32_768
    ):
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "read_task_file arguments are invalid",
        )
    return file_id, offset, max_chars


def _validate_write_arguments(arguments: dict[str, Any]) -> dict[str, Any]:
    if set(arguments) - {"artifact_id", "name", "media_type", "content"}:
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "write_task_file received unsupported arguments",
        )
    artifact_id = arguments.get("artifact_id")
    name = arguments.get("name")
    media_type = arguments.get("media_type", "text/plain")
    content = arguments.get("content")
    if not _is_public_identifier(artifact_id):
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "write_task_file artifact_id must be a public snapshot identifier: "
            "1-128 ASCII bytes without whitespace",
        )
    if (
        not isinstance(name, str)
        or not name
        or len(name) > 256
        or not isinstance(media_type, str)
        or not media_type
        or len(media_type) > 128
        or not isinstance(content, str)
    ):
        raise ProviderExecutionError(
            "llm.tool_arguments_invalid",
            "write_task_file arguments are invalid",
        )
    size_bytes = len(content.encode("utf-8"))
    if size_bytes > MAX_ARTIFACT_BYTES:
        raise ProviderExecutionError(
            "llm.artifact_limit_exceeded",
            "one task artifact exceeded its byte limit",
        )
    return {
        "artifact_id": artifact_id,
        "name": name,
        "media_type": media_type,
        "content": content,
        "size_bytes": size_bytes,
    }


def _is_public_identifier(value: Any) -> bool:
    return (
        isinstance(value, str)
        and 1 <= len(value.encode("utf-8")) <= 128
        and value.isascii()
        and not any(character.isspace() for character in value)
    )


def _normalize_source(
    item: dict[str, Any],
    *,
    provider: str = "",
) -> dict[str, str] | None:
    url = item.get("url")
    if not isinstance(url, str) or not url:
        return None
    parsed = urlsplit(url)
    if (
        parsed.scheme not in {"http", "https"}
        or not parsed.hostname
        or parsed.username is not None
        or parsed.password is not None
    ):
        return None
    title = item.get("title")
    snippet = item.get("snippet")
    actual_provider = item.get("provider")
    return {
        "source_id": "src-" + hashlib.sha256(url.encode("utf-8")).hexdigest()[:16],
        "url": url[:2048],
        "title": title[:512] if isinstance(title, str) else "",
        "snippet": snippet[:1200] if isinstance(snippet, str) else "",
        "provider": (
            actual_provider[:64] if isinstance(actual_provider, str) else provider[:64]
        ),
    }


def _registered_tool_origin(
    tool: str,
    tools_by_name: dict[str, RegisteredTool],
) -> str:
    registration = tools_by_name.get(tool)
    return (
        registration.origin if registration is not None else "workbench_registered_tool"
    )


def _receipt(
    call_id: str,
    tool: str,
    status: str,
    origin: str,
    started: float,
    *,
    query: str | None = None,
    source_ids: list[str] | None = None,
    result_count: int | None = None,
    error_code: str | None = None,
    budget_consumed: bool = True,
) -> dict[str, Any]:
    value: dict[str, Any] = {
        "call_id": call_id,
        "tool": tool,
        "status": status,
        "origin": origin,
        "source_ids": source_ids or [],
        "duration_ms": max(0, int((time.monotonic() - started) * 1_000)),
        "budget_consumed": budget_consumed,
    }
    if query is not None:
        value["query"] = query[:512]
    if result_count is not None:
        value["result_count"] = result_count
    if error_code is not None:
        value["error_code"] = error_code[:128]
    return value


def _tool_result_message(call_id: str, result: dict[str, Any]) -> str:
    encoded = json.dumps(
        {
            "protocol": TOOL_PROTOCOL_VERSION,
            "type": "tool_result",
            "call_id": call_id,
            "result": result,
        },
        ensure_ascii=False,
        separators=(",", ":"),
        allow_nan=False,
    )
    if len(encoded.encode("utf-8")) > MAX_TOOL_RESULT_BYTES:
        raise ProviderExecutionError(
            "llm.tool_result_too_large",
            "the registered-tool result exceeded its context limit",
        )
    return "WORKBENCH_TOOL_RESULT " + encoded


def _text_tool_request_message(tool_request: dict[str, Any]) -> str:
    """Serialize one validated request into the durable canonical history form."""

    try:
        encoded = json.dumps(
            {
                "protocol": TOOL_PROTOCOL_VERSION,
                "type": "tool_request",
                "call_id": tool_request["call_id"],
                "tool": tool_request["tool"],
                "arguments": tool_request["arguments"],
            },
            ensure_ascii=False,
            separators=(",", ":"),
            allow_nan=False,
        )
    except (KeyError, TypeError, ValueError, RecursionError) as error:
        raise ProviderExecutionError(
            "llm.tool_request_invalid",
            "the validated text tool request cannot be serialized as canonical JSON",
        ) from error
    return TOOL_REQUEST_MARKER + " " + encoded


def _native_assistant_tool_calls_message(
    tool_requests: list[dict[str, Any]],
    content: str,
) -> dict[str, Any]:
    return {
        "role": "assistant",
        "content": content or None,
        "tool_calls": [
            {
                "id": tool_request["call_id"],
                "type": "function",
                "function": {
                    "name": tool_request["tool"],
                    "arguments": json.dumps(
                        tool_request["arguments"],
                        ensure_ascii=False,
                        sort_keys=True,
                        separators=(",", ":"),
                        allow_nan=False,
                    ),
                },
            }
            for tool_request in tool_requests
        ],
    }


def _native_history_to_text_protocol(
    messages: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Translate already-closed native exchanges before disabling native tools."""

    translated: list[dict[str, Any]] = []
    index = 0
    while index < len(messages):
        message = messages[index]
        native_calls = message.get("tool_calls")
        if message.get("role") != "assistant" or not isinstance(native_calls, list):
            translated.append(dict(message))
            index += 1
            continue
        if not native_calls:
            raise ProviderExecutionError(
                "llm.native_tool_history_invalid",
                "native tool history contains an empty assistant call batch",
            )
        tool_requests = [_native_call_to_tool_request(call) for call in native_calls]
        next_index = index + 1
        results: dict[str, dict[str, Any]] = {}
        while next_index < len(messages):
            result_message = messages[next_index]
            if result_message.get("role") != "tool":
                break
            call_id = result_message.get("tool_call_id")
            content = result_message.get("content")
            if not isinstance(call_id, str) or not isinstance(content, str):
                raise ProviderExecutionError(
                    "llm.native_tool_history_invalid",
                    "native tool history contains an invalid result message",
                )
            try:
                result = json.loads(content)
            except (TypeError, ValueError, json.JSONDecodeError):
                raise ProviderExecutionError(
                    "llm.native_tool_history_invalid",
                    "native tool history contains a non-JSON result",
                ) from None
            if not isinstance(result, dict) or call_id in results:
                raise ProviderExecutionError(
                    "llm.native_tool_history_invalid",
                    "native tool history contains a duplicated or invalid result",
                )
            results[call_id] = result
            next_index += 1
        expected_ids = [tool_request["call_id"] for tool_request in tool_requests]
        if set(results) != set(expected_ids):
            raise ProviderExecutionError(
                "llm.native_tool_history_invalid",
                "native tool history contains an unclosed call batch",
            )
        for tool_request in tool_requests:
            call_id = tool_request["call_id"]
            translated.extend(
                [
                    {
                        "role": "assistant",
                        "content": _text_tool_request_message(tool_request),
                    },
                    {
                        "role": "user",
                        "content": _tool_result_message(call_id, results[call_id]),
                    },
                ]
            )
        index = next_index
    return translated


def _durable_session_messages(
    messages: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    return [
        dict(message)
        for message in messages
        if message.get(_EPHEMERAL_NATIVE_REPAIR_KEY) is not True
    ]


def _provider_visible_messages(
    messages: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    return [
        {
            key: value
            for key, value in message.items()
            if key not in {
                _EPHEMERAL_NATIVE_REPAIR_KEY,
                _OPEN_NATIVE_REJECTION_KEY,
                _CURRENT_TASK_MESSAGE_KEY,
                _CONTINUATION_HINT_MESSAGE_KEY,
            }
        }
        for message in messages
    ]


def _clear_ephemeral_native_repair(messages: list[dict[str, Any]]) -> None:
    messages[:] = [
        message
        for message in messages
        if message.get(_EPHEMERAL_NATIVE_REPAIR_KEY) is not True
    ]


def _native_rejection_lineage_id(
    *,
    job_id: str,
    step_id: str,
    fingerprint: str,
) -> str:
    return hashlib.sha256(
        f"{job_id}\0{step_id}\0{fingerprint}".encode("utf-8")
    ).hexdigest()[:32]


def _native_rejection_violation(detail: dict[str, Any]) -> dict[str, Any]:
    safe = _protocol_correction_detail("arguments_invalid", detail)
    return {
        key: safe[key]
        for key in (
            "reason_code",
            "schema_path",
            "instance_path",
            "validator",
            "actual_type",
            "expected_rule",
        )
        if key in safe
    }


def _build_native_rejection_ledger(
    *,
    tool_requests: list[dict[str, Any]],
    invalid_details: dict[str, dict[str, Any]],
    previous: dict[str, Any] | None,
    job_id: str,
    step_id: str,
    required_action: str | None = None,
) -> dict[str, Any]:
    rejections: list[dict[str, Any]] = []
    for tool_request in tool_requests:
        detail = invalid_details.get(tool_request["call_id"])
        if detail is None:
            continue
        encoded_arguments = json.dumps(
            tool_request["arguments"],
            ensure_ascii=True,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
        rejections.append(
            {
                "tool": tool_request["tool"],
                "arguments_sha256": hashlib.sha256(encoded_arguments).hexdigest(),
                "violation": _native_rejection_violation(detail),
            }
        )
    fingerprint = hashlib.sha256(
        json.dumps(
            [
                {
                    "tool": rejection["tool"],
                    "violation": rejection["violation"],
                }
                for rejection in rejections
            ],
            ensure_ascii=True,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
    ).hexdigest()
    lineage_id = (
        str(previous["lineage_id"])
        if previous is not None and previous.get("fingerprint") == fingerprint
        else _native_rejection_lineage_id(
            job_id=job_id,
            step_id=step_id,
            fingerprint=fingerprint,
        )
    )
    return {
        "schema": _NATIVE_REPAIR_PROTOCOL,
        "type": "open_rejection",
        "status": "open",
        "lineage_id": lineage_id,
        "fingerprint": fingerprint,
        "streak": 1,
        "rejections": rejections,
        "required_action": required_action or _native_rejection_required_action(),
    }


def _install_ephemeral_native_rejection(
    messages: list[dict[str, Any]],
    *,
    tool_requests: list[dict[str, Any]],
    invalid_details: dict[str, dict[str, Any]],
    ledger: dict[str, Any],
    assistant_text: str,
    skipped_error_code: str = "llm.tool_batch_preflight_aborted",
) -> list[dict[str, Any]]:
    _clear_ephemeral_native_repair(messages)
    _clear_open_native_rejection(messages)
    assistant = _native_assistant_tool_calls_message(tool_requests, assistant_text)
    assistant[_EPHEMERAL_NATIVE_REPAIR_KEY] = True
    result_messages: list[dict[str, Any]] = []
    rejection_index = 0
    for tool_request in tool_requests:
        detail = invalid_details.get(tool_request["call_id"])
        if detail is None:
            result_payload = {
                "schema": _NATIVE_REPAIR_PROTOCOL,
                "status": "skipped",
                "error_code": skipped_error_code,
                "not_executed": True,
            }
        else:
            rejection = ledger["rejections"][rejection_index]
            rejection_index += 1
            result_payload = {
                "schema": _NATIVE_REPAIR_PROTOCOL,
                "status": "rejected",
                "error_code": str(
                    detail.get("error_code") or "llm.tool_arguments_invalid"
                )[:128],
                "not_executed": True,
                "lineage_id": ledger["lineage_id"],
                "rejected_tool": rejection["tool"],
                "arguments_sha256": rejection["arguments_sha256"],
                "streak": ledger["streak"],
                "violation": rejection["violation"],
            }
        result_message = _native_tool_result_message(
            tool_request["call_id"],
            result=result_payload,
        )
        result_message[_EPHEMERAL_NATIVE_REPAIR_KEY] = True
        result_messages.append(result_message)
    messages.extend(
        (assistant, *result_messages, _native_rejection_ledger_message(ledger))
    )
    return result_messages


def _install_ephemeral_text_rejection(
    messages: list[dict[str, Any]],
    *,
    tool_request: dict[str, Any],
    ledger: dict[str, Any],
    assistant_text: str,
    error_code: str = "llm.tool_arguments_invalid",
) -> dict[str, Any]:
    _clear_ephemeral_native_repair(messages)
    _clear_open_native_rejection(messages)
    rejection = ledger["rejections"][0]
    result_payload = {
        "schema": _NATIVE_REPAIR_PROTOCOL,
        "status": "rejected",
        "error_code": error_code[:128],
        "not_executed": True,
        "lineage_id": ledger["lineage_id"],
        "rejected_tool": rejection["tool"],
        "arguments_sha256": rejection["arguments_sha256"],
        "streak": ledger["streak"],
        "violation": rejection["violation"],
    }
    messages.extend(
        (
            {
                "role": "assistant",
                "content": assistant_text,
                _EPHEMERAL_NATIVE_REPAIR_KEY: True,
            },
            {
                "role": "user",
                "content": _tool_result_message(
                    tool_request["call_id"],
                    result_payload,
                ),
                _EPHEMERAL_NATIVE_REPAIR_KEY: True,
            },
            _native_rejection_ledger_message(ledger),
        )
    )
    return result_payload


def _native_rejection_ledger_message(ledger: dict[str, Any]) -> dict[str, Any]:
    return {
        "role": "user",
        "content": _NATIVE_REJECTION_MARKER
        + " "
        + json.dumps(
            ledger,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ),
        _OPEN_NATIVE_REJECTION_KEY: True,
    }


def _open_native_rejection(
    messages: list[dict[str, Any]],
) -> dict[str, Any] | None:
    for message in reversed(messages):
        if message.get(_OPEN_NATIVE_REJECTION_KEY) is not True:
            continue
        content = message.get("content")
        if not isinstance(content, str) or not content.startswith(
            _NATIVE_REJECTION_MARKER + " "
        ):
            return None
        try:
            value = json.loads(content[len(_NATIVE_REJECTION_MARKER) + 1 :])
        except (TypeError, ValueError, json.JSONDecodeError):
            return None
        return _validated_native_rejection_ledger(value)
    return None


def _clear_open_native_rejection(messages: list[dict[str, Any]]) -> None:
    messages[:] = [
        message
        for message in messages
        if message.get(_OPEN_NATIVE_REJECTION_KEY) is not True
    ]


def _open_native_rejection_mentions_tool(
    messages: list[dict[str, Any]],
    tool_name: str,
) -> bool:
    ledger = _open_native_rejection(messages)
    return ledger is not None and any(
        item.get("tool") == tool_name for item in ledger["rejections"]
    )


def _validated_native_rejection_ledger(value: Any) -> dict[str, Any] | None:
    if not isinstance(value, dict) or set(value) != {
        "schema",
        "type",
        "status",
        "lineage_id",
        "fingerprint",
        "streak",
        "rejections",
        "required_action",
    }:
        return None
    if (
        value.get("schema") != _NATIVE_REPAIR_PROTOCOL
        or value.get("type") != "open_rejection"
        or value.get("status") != "open"
        or not isinstance(value.get("lineage_id"), str)
        or re.fullmatch(r"[0-9a-f]{32}", value["lineage_id"]) is None
        or not isinstance(value.get("fingerprint"), str)
        or re.fullmatch(r"[0-9a-f]{64}", value["fingerprint"]) is None
        or isinstance(value.get("streak"), bool)
        or not isinstance(value.get("streak"), int)
        or not 1 <= value["streak"] <= 1_000_000
        or value.get("required_action")
        not in {
            _native_rejection_required_action(),
            _terminal_tool_budget_reserve_required_action(),
        }
    ):
        return None
    raw_rejections = value.get("rejections")
    if (
        not isinstance(raw_rejections, list)
        or not raw_rejections
        or len(raw_rejections) > MAX_NATIVE_TOOL_CALLS_PER_TURN
    ):
        return None
    rejections: list[dict[str, Any]] = []
    for raw in raw_rejections:
        if not isinstance(raw, dict) or set(raw) != {
            "tool",
            "arguments_sha256",
            "violation",
        }:
            return None
        tool = _safe_tool_name(raw.get("tool"))
        arguments_sha256 = raw.get("arguments_sha256")
        violation = raw.get("violation")
        if (
            tool is None
            or not isinstance(arguments_sha256, str)
            or re.fullmatch(r"[0-9a-f]{64}", arguments_sha256) is None
            or not isinstance(violation, dict)
            or not set(violation).issubset(
                {
                    "reason_code",
                    "schema_path",
                    "instance_path",
                    "validator",
                    "actual_type",
                    "expected_rule",
                }
            )
        ):
            return None
        safe_violation = _native_rejection_violation(violation)
        if safe_violation != violation:
            return None
        rejections.append(
            {
                "tool": tool,
                "arguments_sha256": arguments_sha256,
                "violation": safe_violation,
            }
        )
    return {
        "schema": _NATIVE_REPAIR_PROTOCOL,
        "type": "open_rejection",
        "status": "open",
        "lineage_id": value["lineage_id"],
        "fingerprint": value["fingerprint"],
        "streak": value["streak"],
        "rejections": rejections,
        "required_action": value["required_action"],
    }


def _native_rejection_required_action() -> str:
    return (
        "Treat each rejection as an unexecuted observation. Autonomously "
        "correct the arguments, gather evidence with another exposed tool, "
        "choose another valid strategy, or finish honestly when the task "
        "contract permits. Do not repeat unchanged rejected arguments."
    )


def _terminal_tool_budget_reserve_required_action() -> str:
    return (
        "The final remaining tool call is reserved for host completion. "
        "Autonomously choose one exposed terminal host tool and provide arguments "
        "that satisfy its registered schema. Do not call a non-terminal tool."
    )


def _validated_checkpoint_messages(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, list) or any(not isinstance(item, dict) for item in value):
        raise ValueError("checkpoint messages must be objects")
    messages = _detached_json(value)
    open_rejections = 0
    current_task_messages = 0
    for message in messages:
        if message.get(_EPHEMERAL_NATIVE_REPAIR_KEY) is True:
            raise ValueError("ephemeral rejected arguments cannot be restored")
        if _CURRENT_TASK_MESSAGE_KEY in message:
            if (
                message.get(_CURRENT_TASK_MESSAGE_KEY) is not True
                or message.get("role") != "user"
            ):
                raise ValueError("checkpoint task marker is invalid")
            current_task_messages += 1
            if current_task_messages > 1:
                raise ValueError("checkpoint contains multiple current task messages")
        if _CONTINUATION_HINT_MESSAGE_KEY in message:
            if (
                message.get(_CONTINUATION_HINT_MESSAGE_KEY) is not True
                or message.get("role") != "user"
                or message.get(_CURRENT_TASK_MESSAGE_KEY) is True
            ):
                raise ValueError("checkpoint continuation hint marker is invalid")
        if message.get(_OPEN_NATIVE_REJECTION_KEY) is not True:
            continue
        open_rejections += 1
        if open_rejections > 1:
            raise ValueError("checkpoint contains multiple open rejection ledgers")
        if _open_native_rejection([message]) is None:
            raise ValueError("checkpoint rejection ledger is invalid")
    return messages


def _checkpoint_counter(value: Any) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= 1_000_000:
        raise ValueError("checkpoint counter is invalid")
    return value


def _receipt_consumes_tool_budget(receipt: dict[str, Any]) -> int:
    explicit = receipt.get("budget_consumed")
    if isinstance(explicit, bool):
        return int(explicit)
    origin = receipt.get("origin")
    if isinstance(origin, str) and origin.startswith("provider_native:"):
        return 0
    error_code = receipt.get("error_code")
    if isinstance(error_code, str) and error_code in {
        "llm.tool_budget_exhausted",
        "llm.tool_batch_aborted",
    }:
        return 0
    # Legacy checkpoints did not record this bit. Unknown ordinary receipts
    # remain budget-consuming so recovery cannot silently expand effect scope.
    return 1


def _receipt_counts_per_tool_limit(receipt: dict[str, Any]) -> bool:
    origin = receipt.get("origin")
    if isinstance(origin, str) and origin.startswith("provider_native:"):
        return False
    error_code = receipt.get("error_code")
    return not (
        isinstance(error_code, str)
        and error_code
        in {
            "llm.tool_budget_exhausted",
            "llm.tool_batch_aborted",
        }
    )


def _physical_tool_call_count(receipts: list[dict[str, Any]]) -> int:
    return sum(
        _receipt_counts_per_tool_limit(receipt)
        for receipt in receipts
    )


def _provider_native_search_completed(snapshot: _SessionSnapshot) -> bool:
    expected_origin = f"provider_native:{snapshot.native_web_search_kind}"
    return any(
        receipt.get("origin") == expected_origin
        and receipt.get("status") in {"succeeded", "no_results"}
        for receipt in snapshot.receipts
    )


def _checkpoint_fingerprint(value: Any) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str) or re.fullmatch(r"[0-9a-f]{64}", value) is None:
        raise ValueError("checkpoint fingerprint is invalid")
    return value


def _checkpoint_fingerprint_counts(value: Any) -> dict[str, int]:
    if not isinstance(value, dict) or len(value) > 4_096:
        raise ValueError("checkpoint fingerprint counts are invalid")
    counts: dict[str, int] = {}
    for raw_fingerprint, raw_count in value.items():
        fingerprint = _checkpoint_fingerprint(raw_fingerprint)
        if fingerprint is None:
            raise ValueError("checkpoint fingerprint count key is invalid")
        count = _checkpoint_counter(raw_count)
        if count == 0:
            raise ValueError("checkpoint fingerprint count must be positive")
        counts[fingerprint] = count
    return dict(sorted(counts.items()))


def _normalized_checkpoint_payload(value: Any) -> Any:
    if not isinstance(value, dict):
        return value
    normalized = _detached_json(value)
    normalized.setdefault("protocol_corrections_total", 0)
    normalized.setdefault("tool_rejections_total", 0)
    normalized.setdefault("consecutive_tool_rejections", 0)
    if "tool_rejection_fingerprint_counts" not in normalized:
        migrated_counts: dict[str, int] = {}
        messages = normalized.get("messages")
        streak = normalized.get("consecutive_tool_rejections")
        if (
            isinstance(messages, list)
            and isinstance(streak, int)
            and not isinstance(streak, bool)
            and streak > 0
        ):
            open_rejection = _open_native_rejection(messages)
            if open_rejection is not None:
                migrated_counts[open_rejection["fingerprint"]] = streak
        normalized["tool_rejection_fingerprint_counts"] = migrated_counts
    normalized.setdefault("consecutive_no_progress", 0)
    normalized.setdefault("consecutive_unexecuted_turns", 0)
    normalized.setdefault("text_tool_protocol", False)
    normalized.setdefault("last_no_progress_fingerprint", None)
    normalized.setdefault("tool_budget", None)
    return normalized


def _no_progress_fingerprint(category: str, detail: dict[str, Any]) -> str:
    material = {
        "category": category,
        "detail": {
            key: value
            for key, value in detail.items()
            if key not in {"response_len", "repair_lineage_id"}
        },
    }
    return hashlib.sha256(
        json.dumps(
            material,
            ensure_ascii=True,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
    ).hexdigest()


def _record_provider_native_search(
    *,
    observation: dict[str, Any],
    expected_kind: str | None,
    snapshot: _SessionSnapshot,
    transcript: ExecutionTranscriptRecorder,
    started: float,
    turn: int,
) -> None:
    provider = observation.get("provider")
    status = observation.get("status")
    raw_sources = observation.get("sources", [])
    result_count = observation.get("result_count")
    if (
        expected_kind is None
        or provider != expected_kind
        or status not in {"succeeded", "no_results"}
        or not isinstance(raw_sources, list)
        or len(raw_sources) > 64
        or isinstance(result_count, bool)
        or not isinstance(result_count, int)
        or not 0 <= result_count <= 1_000
    ):
        raise ProviderExecutionError(
            "llm.provider_native_search_response_invalid",
            "the provider returned an invalid native web search observation",
        )
    sources: list[dict[str, str]] = []
    source_ids: list[str] = []
    seen_urls: set[str] = set()
    for item in raw_sources:
        if not isinstance(item, dict):
            raise ProviderExecutionError(
                "llm.provider_native_search_response_invalid",
                "the provider returned an invalid native web search source",
            )
        source = _normalize_source(item, provider=expected_kind)
        if source is None or source["url"] in seen_urls:
            continue
        seen_urls.add(source["url"])
        snapshot.sources.setdefault(source["url"], source)
        sources.append(source)
        source_ids.append(source["source_id"])
    normalized_status = "no_results" if status == "no_results" else "succeeded"
    call_id = f"provider-search-{snapshot.step_id}-{turn + 1}"
    snapshot.step_tool_requests = min(
        MAX_PACKAGE_TOOL_CALLS,
        snapshot.step_tool_requests + 1,
    )
    transcript.emit(
        "tool_call",
        tool_name="web_search",
        call_id=call_id,
        native=True,
        status="provider_executed",
        payload={
            "transport": "provider_native",
            "provider": expected_kind,
        },
    )
    receipt = _receipt(
        call_id,
        "web_search",
        normalized_status,
        f"provider_native:{expected_kind}",
        started,
        source_ids=source_ids,
        result_count=result_count,
        budget_consumed=False,
    )
    snapshot.receipts.append(receipt)
    transcript.emit(
        "tool_result",
        tool_name="web_search",
        call_id=call_id,
        native=True,
        status=normalized_status,
        payload={
            "result": {
                "status": normalized_status,
                "transport": "provider_native",
                "provider": expected_kind,
                "results": sources,
                "result_count": result_count,
            },
            "receipt": receipt,
        },
    )


def _native_call_transcript_fields(value: dict[str, Any]) -> dict[str, Any]:
    function = value.get("function")
    if isinstance(function, dict):
        tool_name = function.get("name")
        arguments = function.get("arguments")
    else:
        tool_name = value.get("name")
        arguments = value.get("arguments")
    if isinstance(arguments, str):
        try:
            parsed_arguments: Any = _strict_json_loads(arguments)
        except (TypeError, ValueError, json.JSONDecodeError):
            parsed_arguments = "[INVALID_MODEL_ARGUMENTS]"
    else:
        parsed_arguments = arguments
        try:
            _validate_model_json_value(parsed_arguments)
        except _InvalidModelJson:
            parsed_arguments = "[INVALID_MODEL_ARGUMENTS]"
    transcript_arguments = parsed_arguments
    if _is_stage1_temporary_review_tool(tool_name):
        transcript_arguments = "[REDACTED_STAGE1_TEMPORARY_REVIEW_DATA]"
    fields: dict[str, Any] = {"payload": {"arguments": transcript_arguments}}
    call_id = value.get("id", value.get("call_id"))
    if isinstance(call_id, str) and call_id:
        fields["call_id"] = call_id
    if isinstance(tool_name, str) and tool_name:
        fields["tool_name"] = tool_name
    return fields


def _is_stage1_temporary_review_tool(value: Any) -> bool:
    return value == "resource_stage1_submit_fact_row"


def _native_tool_result_message(
    call_id: str,
    *,
    result: dict[str, Any] | None = None,
    error_code: str | None = None,
) -> dict[str, Any]:
    payload = (
        result
        if result is not None
        else {
            "status": "failed",
            "error_code": error_code or "llm.tool_execution_failed",
        }
    )
    content = json.dumps(
        payload,
        ensure_ascii=False,
        separators=(",", ":"),
        allow_nan=False,
    )
    if len(content.encode("utf-8")) > MAX_TOOL_RESULT_BYTES:
        raise ProviderExecutionError(
            "llm.tool_result_too_large",
            "the registered-tool result exceeded its context limit",
        )
    return {"role": "tool", "tool_call_id": call_id, "content": content}


def _safe_tool_name(value: Any) -> str | None:
    if isinstance(value, str) and re.fullmatch(TOOL_PACKAGE_ID_PATTERN, value) is not None:
        return value
    return None


def _json_instance_type(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, dict):
        return "object"
    if isinstance(value, list):
        return "array"
    if isinstance(value, str):
        return "string"
    if isinstance(value, (int, float)):
        return "number"
    return "unknown"


def _safe_action_kind(arguments: Any) -> str | None:
    action = arguments.get("action") if isinstance(arguments, dict) else None
    kind = action.get("kind") if isinstance(action, dict) else None
    return _safe_tool_name(kind)


def _trusted_package_host_result_has_no_effect(
    *,
    package_registration: tuple[str, ToolPackageTool] | None,
    receipt: dict[str, Any],
    result: dict[str, Any],
) -> bool:
    if package_registration is None:
        return False
    package_id, package_tool = package_registration
    if package_tool.host_operation is None or receipt.get("status") != "succeeded":
        return False
    if receipt.get("origin") != f"package:{package_id}:{package_tool.name}":
        return False
    if result.get("disposition") not in {
        "validation_failed",
        "revision_conflict",
    }:
        return False
    for key in (
        "accepted",
        "success",
        "finalized",
        "applied",
        "completed",
        "replayed",
        "succeeded",
    ):
        if result.get(key) is True:
            return False
    positive_states = {
        "accepted",
        "applied",
        "complete",
        "completed",
        "finalized",
        "replayed",
        "succeeded",
        "success",
    }
    for key in ("status", "state", "outcome"):
        value = result.get(key)
        if isinstance(value, str) and value.strip().lower() in positive_states:
            return False
    for key, value in result.items():
        if "receipt" in key.lower() and value is not None:
            return False
    for key in (
        "resulting_revision",
        "committed_revision",
        "published_revision",
    ):
        if result.get(key) is not None:
            return False
    return True


def _tool_business_correction(
    *,
    tool_name: str,
    arguments: dict[str, Any],
    result: dict[str, Any],
) -> dict[str, Any] | None:
    disposition = _safe_recovery_label(result.get("disposition"))
    if disposition not in {"validation_failed", "revision_conflict"}:
        return None
    raw_issues = result.get("issues")
    issues: list[dict[str, Any]] = []
    for raw_issue in raw_issues[:16] if isinstance(raw_issues, list) else []:
        if not isinstance(raw_issue, dict):
            continue
        issue: dict[str, Any] = {
            "code": _bounded_recovery_text(raw_issue.get("code"), 128)
            or "tool_validation_failed",
        }
        for key, limit in (
            ("message", 512),
            ("path", 1_024),
            ("blocking_component", 128),
            ("repair_hint_code", 128),
        ):
            value = _bounded_recovery_text(raw_issue.get(key), limit)
            if value is not None:
                issue[key] = value
        if "expected_value" in raw_issue:
            expected_value = _bounded_recovery_value(raw_issue.get("expected_value"))
            if raw_issue.get("expected_value") is None or expected_value is not None:
                issue["expected_value"] = expected_value
        issues.append(issue)
    if not issues:
        issue = {
            "code": disposition,
            "blocking_component": (
                "revision_fence"
                if disposition == "revision_conflict"
                else "tool_arguments"
            ),
            "repair_hint_code": (
                "refresh_current_revision"
                if disposition == "revision_conflict"
                else "repair_validation_failure"
            ),
        }
        current_revision = result.get("current_revision")
        if (
            disposition == "revision_conflict"
            and isinstance(current_revision, int)
            and not isinstance(current_revision, bool)
            and 0 <= current_revision <= 2**63 - 1
        ):
            issue["expected_value"] = current_revision
        issues.append(issue)
    correction: dict[str, Any] = {
        "schema": "yichen.workbench.tool_correction.v1",
        "classification": "model_correctable",
        "recovery_scope": "same_session",
        "tool": tool_name,
        "disposition": disposition,
        "issues": issues,
        "required_action": "repair_reported_blockers_then_continue",
        "instruction": (
            "Correct only the listed blockers, then continue this task in the "
            "current session. Do not repeat completed work."
        ),
    }
    action_kind = _safe_action_kind(arguments)
    if action_kind is not None:
        correction["action_kind"] = action_kind
    current_revision = result.get("current_revision")
    if (
        isinstance(current_revision, int)
        and not isinstance(current_revision, bool)
        and 0 <= current_revision <= 2**63 - 1
    ):
        correction["current_revision"] = current_revision
    return correction


def _tool_failure_fingerprint(
    *,
    job_id: str,
    correction: dict[str, Any],
    attempt_fingerprint: str,
) -> str:
    issues = []
    for issue in correction.get("issues", []):
        if not isinstance(issue, dict):
            continue
        issues.append(
            {
                key: issue[key]
                for key in (
                    "code",
                    "path",
                    "blocking_component",
                    "expected_value",
                    "repair_hint_code",
                )
                if key in issue
            }
        )
    material = {
        "job_id": job_id,
        "tool": correction.get("tool"),
        "action_kind": correction.get("action_kind"),
        "disposition": correction.get("disposition"),
        "current_revision": correction.get("current_revision"),
        "issues": issues,
        "attempt_fingerprint": attempt_fingerprint,
    }
    encoded = json.dumps(
        material,
        ensure_ascii=True,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _tool_failure_attempt_fingerprint(
    *,
    arguments: dict[str, Any],
    correction: dict[str, Any],
) -> str:
    """Fingerprint only the submitted values implicated by host blockers.

    Tool hosts own the business schema, so their issue paths are the strongest
    available signal for whether a retry materially changed the blocked input.
    Unsupported path syntax falls back to the complete submitted arguments;
    exact repeats remain bounded without pretending an opaque host path can be
    interpreted safely.
    """

    paths = sorted(
        {
            path
            for issue in correction.get("issues", [])
            if isinstance(issue, dict)
            for path in [issue.get("path")]
            if isinstance(path, str) and path
        }
    )
    values: list[dict[str, Any]] = []
    unsupported_path = False
    for path in paths:
        segments = _tool_argument_path_segments(path)
        if segments is None:
            unsupported_path = True
            values.append({"path": path, "state": "unsupported"})
            continue
        found, value = _tool_argument_path_value(arguments, segments)
        values.append(
            {
                "path": path,
                "state": "present" if found else "missing",
                **({"value": value} if found else {}),
            }
        )
    material: dict[str, Any] = {
        "scope": "issue_paths" if paths and not unsupported_path else "arguments",
        "values": values,
    }
    if not paths or unsupported_path:
        material["arguments"] = arguments
    encoded = json.dumps(
        material,
        ensure_ascii=True,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _tool_argument_path_segments(path: str) -> tuple[str | int, ...] | None:
    value = path.strip()
    if not value:
        return None
    if value.startswith("/"):
        return tuple(
            segment.replace("~1", "/").replace("~0", "~")
            for segment in value[1:].split("/")
            if segment
        )
    if value.startswith("$"):
        value = value[1:]
    if value.startswith("."):
        value = value[1:]
    if not value:
        return None

    segments: list[str | int] = []
    cursor = 0
    while cursor < len(value):
        if value[cursor] == ".":
            cursor += 1
            if cursor >= len(value):
                return None
            continue
        if value[cursor] == "[":
            closing = value.find("]", cursor + 1)
            if closing < 0:
                return None
            token = value[cursor + 1 : closing].strip()
            if token.isdigit():
                segments.append(int(token))
            elif (
                len(token) >= 2
                and token[0] == token[-1]
                and token[0] in {'"', "'"}
            ):
                if token[0] == '"':
                    try:
                        decoded = json.loads(token)
                    except (TypeError, ValueError):
                        return None
                else:
                    decoded = token[1:-1]
                    if "\\" in decoded or "'" in decoded:
                        return None
                if not isinstance(decoded, str) or not decoded:
                    return None
                segments.append(decoded)
            else:
                return None
            cursor = closing + 1
            continue
        end = cursor
        while end < len(value) and value[end] not in ".[":
            end += 1
        segment = value[cursor:end]
        if not segment:
            return None
        segments.append(segment)
        cursor = end
    return tuple(segments) if segments else None


def _tool_argument_path_value(
    arguments: dict[str, Any],
    segments: tuple[str | int, ...],
) -> tuple[bool, Any]:
    current: Any = arguments
    for segment in segments:
        if isinstance(current, dict) and isinstance(segment, str):
            if segment not in current:
                return False, None
            current = current[segment]
            continue
        if isinstance(current, list):
            index = (
                segment
                if isinstance(segment, int)
                else int(segment)
                if segment.isdigit()
                else -1
            )
            if not 0 <= index < len(current):
                return False, None
            current = current[index]
            continue
        return False, None
    return True, current


def _tool_failure_batch_fingerprint(fingerprints: list[str]) -> str:
    encoded = json.dumps(
        sorted(set(fingerprints)),
        ensure_ascii=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _tool_correction_message(correction: dict[str, Any]) -> str:
    return "TOOL_EXECUTION_CORRECTION " + json.dumps(
        correction,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    )


def _safe_recovery_label(value: Any) -> str | None:
    if (
        isinstance(value, str)
        and 1 <= len(value) <= 128
        and re.fullmatch(r"[a-z][a-z0-9_.-]{0,127}", value) is not None
    ):
        return value
    return None


def _bounded_recovery_text(value: Any, limit: int) -> str | None:
    if not isinstance(value, str) or not value:
        return None
    return value[:limit]


def _bounded_recovery_value(value: Any) -> Any:
    if value is None:
        return None
    try:
        encoded = json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        )
    except (TypeError, ValueError):
        return None
    if len(encoded.encode("utf-8")) > 2_048:
        return None
    return json.loads(encoded)


def _protocol_correction_detail(
    kind: str,
    detail: dict[str, Any] | None,
) -> dict[str, Any]:
    source = detail or {}
    safe: dict[str, Any] = {
        "kind": kind,
        "reason_code": source.get("reason_code") or kind,
    }
    for key in ("tool_name", "action_kind"):
        value = _safe_tool_name(source.get(key))
        if value is not None:
            safe[key] = value
    reason_code = source.get("reason_code")
    if (
        isinstance(reason_code, str)
        and len(reason_code) <= 96
        and re.fullmatch(r"[a-z][a-z0-9_.]{0,95}", reason_code) is not None
    ):
        safe["reason_code"] = reason_code
    for key, limit in (
        ("schema_path", 1_024),
        ("instance_path", 1_024),
        ("validator", 64),
    ):
        value = source.get(key)
        if isinstance(value, str) and value and len(value) <= limit:
            safe[key] = value
    actual_type = source.get("actual_type")
    if actual_type in {
        "null",
        "boolean",
        "integer",
        "number",
        "string",
        "array",
        "object",
        "unknown",
    }:
        safe["actual_type"] = actual_type
    expected_rule = source.get("expected_rule")
    if (
        isinstance(expected_rule, str)
        and 1 <= len(expected_rule) <= 512
        and all(character.isprintable() for character in expected_rule)
        and "WORKBENCH_" not in expected_rule
    ):
        safe["expected_rule"] = expected_rule
    repair_lineage_id = source.get("repair_lineage_id")
    if (
        isinstance(repair_lineage_id, str)
        and re.fullmatch(r"[0-9a-f]{32}", repair_lineage_id) is not None
    ):
        safe["repair_lineage_id"] = repair_lineage_id
    response_len = source.get("response_len")
    if isinstance(response_len, int) and not isinstance(response_len, bool):
        safe["response_len"] = max(0, min(response_len, MAX_SESSION_BYTES))
    return safe


def _tool_budget_exhausted_message(*, native: bool = False) -> str:
    if native:
        return (
            "WORKBENCH_PROTOCOL_CORRECTION: The native tool budget is exhausted; "
            "no function was run for this request. Return WORKBENCH_TASK_COMPLETE "
            "with the final business answer now and do not call another function."
        )
    return (
        "WORKBENCH_PROTOCOL_CORRECTION: The tool budget is exhausted; "
        "no tool was run for this request. Return "
        + TASK_COMPLETE_MARKER
        + " with the final business answer now without another tool call. "
        "Use prior tool evidence faithfully. If the "
        "business contract permits model knowledge, use it only when highly "
        "confident, label it as having no external citation exactly as required, "
        "and never attach an unsupported source. Mark uncertainty as unknown or "
        "needs_confirmation according to that contract. Do not request another tool."
    )


def _mandatory_tool_reminder_message(*, native: bool = False) -> str:
    if native:
        return (
            "This task has a mandatory native function and none has been called. "
            "Use the provider-native interface with the exposed functions needed "
            "to make progress. Do not emit tool-call JSON or "
            "WORKBENCH_TOOL_REQUEST text."
        )
    return (
        "This task has a mandatory registered tool and no tool has been called yet. "
        "Your last reply was not a protocol message. Return one complete "
        + TOOL_REQUEST_MARKER
        + " message now so the tool can be executed. Do not finish until that "
        "tool has been called."
    )


def _terminal_tool_required_message(*, native: bool = False) -> str:
    if native:
        return (
            "WORKBENCH_PROTOCOL_CORRECTION: This run has a host-owned completion "
            "contract, but no exposed terminal function has succeeded. Continue "
            "autonomously by calling exactly one exposed native function needed "
            "next. Choose its arguments from the registered schema; do not return "
            "prose or claim completion before a successful terminal tool result."
        )
    return (
        "WORKBENCH_PROTOCOL_CORRECTION: This run has a host-owned completion "
        "contract, but no exposed terminal tool has succeeded. Continue "
        "autonomously in the current text protocol: return exactly one "
        + TOOL_REQUEST_MARKER
        + " followed by its canonical JSON object and nothing else. Choose the "
        "next tool and arguments from the frozen registry, match arguments_schema "
        "exactly, and use a new unique call_id. Do not return prose or "
        + TASK_COMPLETE_MARKER
        + " before a successful terminal tool result."
    )


def _protocol_message_required_message(*, native: bool = False) -> str:
    if native:
        return (
            "Your last reply was not valid for the native function protocol. Use "
            "only exposed functions through the native interface, or return one "
            "WORKBENCH_TASK_COMPLETE message when the task is complete. Do not "
            "return prose, bare JSON, or WORKBENCH_TOOL_REQUEST."
        )
    return (
        "Your last reply was not a protocol message. Return exactly one "
        + TOOL_REQUEST_MARKER
        + " or "
        + TASK_COMPLETE_MARKER
        + " message now. Do not return prose or bare JSON."
    )


def _task_complete_correction_message(detail: str) -> str:
    return (
        "Your last "
        + TASK_COMPLETE_MARKER
        + " was invalid: "
        + f"{detail}. Return exactly one complete "
        + TASK_COMPLETE_MARKER
        + " JSON and nothing else."
    )


def _control_message_echoed_correction_message() -> str:
    return (
        "Your last reply echoed an internal control message. Do not repeat tool "
        "results or corrections. Continue from them and return only the next "
        "valid tool call or WORKBENCH_TASK_COMPLETE."
    )


def _tool_arguments_correction_message(
    detail: str,
) -> str:
    return (
        "Your last tool_request was rejected because its arguments did not match "
        f"the registered schema: {detail}. Continue autonomously with any valid "
        "next action and use a new unique call_id for another tool request."
    )


def _tool_request_correction_message(detail: str) -> str:
    return (
        "Your last reply was not accepted as a tool_request: "
        f"{detail}. Return exactly one complete tool_request JSON and nothing "
        "else; use a new unique call_id."
    )


def _native_tool_request_correction_message(detail: str) -> str:
    return (
        f"The last native function call was not accepted: {detail} Continue "
        "through the provider-native interface using only exposed functions and "
        "valid arguments. Do not emit tool-call JSON or WORKBENCH_TOOL_REQUEST "
        "text."
    )


def _tool_call_id_reused_message(*, native: bool = False) -> str:
    if native:
        return (
            "The last native function call reused a call id. Call the native "
            "function again so the provider assigns a new unique call id."
        )
    return (
        "Your last tool_request reused a call_id that was already used in this "
        "task. Return the corrected tool_request JSON only, with a new unique "
        "call_id."
    )


def _merge_usage(parts: list[dict[str, Any]]) -> dict[str, Any] | None:
    if not parts:
        return None

    def total(key: str) -> int | None:
        values = [part.get(key) for part in parts]
        integers = [
            value
            for value in values
            if isinstance(value, int) and not isinstance(value, bool)
        ]
        return sum(integers) if integers else None

    def provider_calls() -> int:
        calls = 0
        for part in parts:
            value = part.get("provider_calls")
            calls += (
                value
                if isinstance(value, int) and not isinstance(value, bool) and value >= 0
                else 1
            )
        return calls

    return {
        "input_tokens": total("input_tokens"),
        "output_tokens": total("output_tokens"),
        "total_tokens": total("total_tokens"),
        "provider_calls": provider_calls(),
    }


def _encoded_size(value: Any) -> int:
    try:
        return len(
            json.dumps(
                value,
                ensure_ascii=False,
                separators=(",", ":"),
                allow_nan=False,
            ).encode("utf-8")
        )
    except (TypeError, ValueError, RecursionError) as error:
        raise ProviderExecutionError(
            "llm.tool_session_invalid",
            "the registered-tool session is not serializable",
        ) from error


def _schema_has_finalize_action(schema: Any) -> bool:
    if isinstance(schema, dict):
        if schema.get("const") == "finalize":
            return True
        return any(_schema_has_finalize_action(value) for value in schema.values())
    if isinstance(schema, list):
        return any(_schema_has_finalize_action(value) for value in schema)
    return False


def _tool_request_is_finalize(tool: Any, arguments: dict[str, Any]) -> bool:
    if not _schema_has_finalize_action(tool.argument_schema):
        return False
    action = arguments.get("action")
    return isinstance(action, dict) and action.get("kind") == "finalize"


def _package_tool_succeeded(
    result: dict[str, Any],
    receipt: dict[str, Any],
) -> bool:
    if receipt.get("status") != "succeeded":
        return False
    business_states: list[bool] = []
    if "accepted" in result:
        business_states.append(result.get("accepted") is True)
    if "success" in result:
        business_states.append(result.get("success") is True)
    if "finalized" in result:
        business_states.append(result.get("finalized") is True)
    if "disposition" in result:
        business_states.append(
            result.get("disposition") in {
                "accepted",
                "applied",
                "completed",
                "replayed",
                "succeeded",
            }
        )
    if "status" in result:
        business_states.append(
            result.get("status") in {
                "accepted",
                "applied",
                "complete",
                "completed",
                "replayed",
                "succeeded",
            }
        )
    # A host result that declares business state must prove success through
    # every declared state. Only legacy results with no business-state field
    # fall back to the trusted execution receipt.
    return all(business_states) if business_states else True


def _terminal_tool_result_text(result: dict[str, Any]) -> str:
    for key in ("message", "text", "summary"):
        value = result.get(key)
        if isinstance(value, str) and value:
            return value
    return json.dumps(
        result,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    )


def _task_complete_requires_finalize_message(*, native: bool = False) -> str:
    if native:
        return (
            "WORKBENCH_PROTOCOL_CORRECTION: This task requires a successful "
            "finalize write before completion. Call the declared native write "
            "function with action.kind=finalize now, then return "
            "WORKBENCH_TASK_COMPLETE."
        )
    return (
        "WORKBENCH_PROTOCOL_CORRECTION: This task requires a successful "
        "finalize write before completion. Call the declared write tool with "
        "action.kind=finalize now, then return " + TASK_COMPLETE_MARKER + "."
    )


def create_v2_unified_tool_registry() -> Any:
    """Compatibility entrance; the legacy toolchain protocol is untouched."""

    from .v2.tools.registry import UnifiedToolRegistry

    return UnifiedToolRegistry()
