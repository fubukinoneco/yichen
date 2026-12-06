from __future__ import annotations

import hashlib
import json
from pathlib import Path
import re
import sys
import threading
import time
from collections import deque
from collections.abc import Callable, Mapping
from typing import get_args, get_origin

from pydantic import BaseModel, ValidationError

from ..ocr import OcrCatalogRequest, WorkbenchOcrError
from ..ocr_tasks import OcrPolicyUpdateRequest, OcrSettingsUpdateRequest
from .config import ConfigError
from .control_settings import ControlSettingsError
from .desktop_settings_management import (
    DesktopManagedCatalogSnapshotRequest,
    DesktopWebManagementApplyRequest,
    DesktopWebManagementSnapshotRequest,
)
from .provider_management import (
    ProviderCatalogApplyRequest,
    ProviderCatalogSnapshotRequest,
    ProviderManagementError,
)
from .standard_port_contracts import StandardControlApplyRequest, StandardTaskSubmitRequest
from .web_management import WebManagementError


REQUEST_FAILURES_OPERATION = "llm.observation.request.failures"
REQUEST_FAILURES_RESULT_OPERATION = f"{REQUEST_FAILURES_OPERATION}.result"
REQUEST_FAILURE_DIAGNOSTIC_CAPACITY = 8
REQUEST_FAILURE_DIAGNOSTIC_TTL_MS = 10 * 60 * 1_000

_SUBMIT_OPERATION = "llm.task.submit"
_REQUEST_INVALID = "llm.workbench.request_invalid"
_LOWER_HEX_32 = re.compile(r"^[0-9a-f]{32}$")
_SAFE_TOKEN = re.compile(r"^[A-Za-z0-9_.-]{1,128}$")
_SAFE_ISSUE_TYPE = re.compile(r"^[a-z][a-z0-9_]{0,127}$")
_SAFE_EXCEPTION_TYPES = {
    "StandardPortProtocolError",
    "TypeError",
    "ValidationError",
    "ValueError",
}
_VALIDATION_MODEL = "StandardTaskSubmitRequest"
_OPERATION_FAILED = "llm.workbench.operation_failed"
_FIRST_PARTY_MODULE_PREFIX = "core.yichen_llm_workbench.v2"
_FIRST_PARTY_SOURCE_ROOT = Path(__file__).resolve().parent
_PUBLIC_TASK_REF = re.compile(r"^task:[0-9a-f]{64}$")
_OPERATION_EXCEPTION_TYPES = frozenset(
    {
        "AssertionError",
        "LifecycleCommandConflictError",
        "LifecycleConflictError",
        "LifecycleError",
        "OSError",
        "RuntimeError",
        "StandardPortFailure",
        "StoreUnavailableError",
        "TimeoutError",
        "TypeError",
        "UnknownError",
        "ValueError",
    }
)

MANAGEMENT_DIAGNOSTIC_MODELS = {
    "llm.management.providers.snapshot": ProviderCatalogSnapshotRequest,
    "llm.management.providers.apply": ProviderCatalogApplyRequest,
    "llm.management.catalog.snapshot": DesktopManagedCatalogSnapshotRequest,
    "llm.management.web.snapshot": DesktopWebManagementSnapshotRequest,
    "llm.management.web.apply": DesktopWebManagementApplyRequest,
    "llm.control.apply": StandardControlApplyRequest,
    "llm.ocr.catalog": OcrCatalogRequest,
    "llm.ocr.policy.update": OcrPolicyUpdateRequest,
    "llm.ocr.settings.get": None,
    "llm.ocr.settings.update": OcrSettingsUpdateRequest,
}
MANAGEMENT_DIAGNOSTIC_FIELDS = frozenset(
    {
        "field", "schema_version", "operation", "caller_idempotency_key",
        "expected_revision", "mutation", "mutation_kind", "channel", "channel_id",
        "provider_id", "adapter", "channel_role", "system_managed", "enabled",
        "native_web_search_enabled", "base_url", "auth_kind", "max_concurrent",
        "headers", "models", "options", "model_id", "provider_model", "operations",
        "capabilities", "default_parameters", "credential_action",
        "expected_credential_generation", "credential_value", "backend", "default_limit",
        "default_region", "default_safesearch", "default_time_range", "request_timeout_seconds",
        "expected_settings_revision", "patch", "default_main_model_ref", "role_default_model_refs",
        "allowed_child_model_refs", "child_model_selection_policy", "default_reasoning_option_ref",
        "active_main_slots", "child_slots_per_main", "compression_target_tokens",
        "agent_name_display_locale", "chat", "vision", "embedding", "rerank", "image_generation",
        "video_generation", "speech_to_text", "text_to_speech", "checked_at_unix_ms",
        "timeout_ms", "max_input_bytes", "max_output_bytes", "max_rss_bytes",
    }
)
MANAGEMENT_DIAGNOSTIC_ISSUE_TYPES = frozenset(
    {
        "bool_type", "bool_parsing", "dict_type", "enum", "extra_forbidden", "float_type",
        "float_parsing", "finite_number", "greater_than", "greater_than_equal", "int_type",
        "int_parsing", "int_from_float", "less_than", "less_than_equal", "list_type", "literal_error",
        "missing", "model_type", "model_attributes_type", "set_type", "string_type", "string_too_short",
        "string_too_long", "string_pattern_mismatch", "too_long", "too_short", "tuple_type",
        "union_tag_invalid", "union_tag_not_found", "value_error", "validation_error",
        "provider_model_invalid", "provider_adapter_unsupported", "provider_channel_invalid",
        "provider_authentication_invalid", "provider_credential_invalid", "provider_base_url_invalid",
        "provider_base_url_insecure", "provider_models_required", "provider_credential_required",
        "provider_models_duplicate",
    }
)
_MANAGEMENT_EXCEPTION_TYPES = frozenset(
    {
        "ConfigError", "ProviderManagementError", "ControlSettingsError", "WebManagementError",
        "WorkbenchOcrError", "StandardPortProtocolError", "ProductionHostError", "ValidationError",
        "RuntimeError", "TypeError", "ValueError", "KeyError", "OSError", "UnknownError",
    }
)
_PROVIDER_ERROR_REASONS = frozenset(
    {
        "request_invalid", "models_required", "model_invalid", "models_duplicate", "base_url_invalid",
        "base_url_insecure", "adapter_unsupported", "authentication_invalid", "concurrency_invalid",
        "channel_invalid", "credential_invalid", "credential_required", "credential_not_supported",
        "auth_kind_immutable", "system_managed", "channel_not_found", "receipt_capacity_exhausted",
        "partial_commit", "revision_conflict", "credential_conflict", "idempotency_conflict",
        "settings_conflict", "nonchat_unsupported", "unavailable", "rebuild_failed", "beichen_managed",
    }
)
_WEB_ERROR_REASONS = frozenset(
    {
        "request_invalid", "unavailable", "settings_conflict", "credential_conflict",
        "credential_not_supported", "active_tasks", "rebuild_failed", "persisted_rebuild_failed",
        "apply_failed", "beichen_managed",
    }
)
_OCR_MANAGEMENT_ERROR_REASONS = frozenset(
    {
        "request_invalid", "model_unknown", "model_unavailable", "model_preparing", "probe_required",
        "policy_conflict", "policy_store_unavailable", "settings_conflict", "runtime_not_started",
        "store_unavailable", "worker_unavailable", "probe_response_invalid", "probe_identity_mismatch",
        "model_snapshot_changed", "probe_failed", "operation_failed",
    }
)
_MANAGEMENT_GENERIC_CODES = frozenset(
    {
        "llm.workbench.settings.request_invalid", "llm.workbench.request_invalid",
        "llm.workbench.runtime_not_started", "llm.workbench.operation_forbidden",
        "llm.workbench.operation_failed", "settings_revision_conflict", "control_idempotency_conflict",
        "settings_receipt_capacity_exhausted", "settings_apply_rejected", "settings_patch_invalid",
        "settings_model_unavailable", "settings_authority_exceeded",
    }
)


def _management_error_code(operation: str, code: object) -> str:
    if isinstance(code, str) and code in _MANAGEMENT_GENERIC_CODES:
        return code
    reasons, prefix = (
        (_PROVIDER_ERROR_REASONS, "llm.workbench.providers.")
        if operation.startswith("llm.management.providers.")
        else (
            (_WEB_ERROR_REASONS, "llm.workbench.web.")
            if operation.startswith("llm.management.web.")
            else (_OCR_MANAGEMENT_ERROR_REASONS, "llm.workbench.ocr.")
        )
    )
    if isinstance(code, str) and code.startswith(prefix) and code[len(prefix):] in reasons:
        return code
    return _OPERATION_FAILED


def _unix_ms() -> int:
    return time.time_ns() // 1_000_000


def _monotonic_ms() -> int:
    return time.monotonic_ns() // 1_000_000


def _encode_json(value: object) -> bytes:
    return json.dumps(
        value,
        ensure_ascii=True,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")


def _safe_token(value: object, *, fallback: str) -> str:
    if isinstance(value, str) and _SAFE_TOKEN.fullmatch(value) is not None:
        return value
    return fallback


def _trace_ref(trace: object) -> str | None:
    if not isinstance(trace, Mapping):
        return None
    trace_id = trace.get("trace_id")
    if not isinstance(trace_id, str) or _LOWER_HEX_32.fullmatch(trace_id) is None:
        return None
    return hashlib.sha256(trace_id.encode("ascii")).hexdigest()[:20]


def _exception_chain(error: BaseException) -> tuple[BaseException, ...]:
    chain: list[BaseException] = []
    current = error
    seen: set[int] = set()
    for _ in range(16):
        if id(current) in seen:
            break
        seen.add(id(current))
        chain.append(current)
        nested = current.__cause__
        if nested is None and not current.__suppress_context__:
            nested = current.__context__
        if nested is None:
            break
        current = nested
    return tuple(chain)


def _model_type(annotation: object) -> type[BaseModel] | None:
    if isinstance(annotation, type) and issubclass(annotation, BaseModel):
        return annotation
    for argument in get_args(annotation):
        model = _model_type(argument)
        if model is not None:
            return model
    return None


def _collection_item_type(annotation: object) -> object | None:
    origin = get_origin(annotation)
    arguments = get_args(annotation)
    if origin in {list, tuple, set, frozenset} and arguments:
        return arguments[0]
    return None


def _safe_location(
    value: object,
    *,
    root_model: type[BaseModel],
    allowed_location_fields: frozenset[str] | None = None,
    max_location_index: int | None = None,
    max_location_parts: int = 16,
    resolve_union_tags: bool = False,
) -> list[str | int]:
    if not isinstance(value, (tuple, list)):
        return ["field"]
    current: object = root_model
    result: list[str | int] = []
    for part in value[:max_location_parts]:
        if resolve_union_tags and isinstance(part, str):
            # Pydantic inserts static discriminator tags into nested locations;
            # select their schema branch without publishing them as user fields.
            branch = next(
                (
                    argument
                    for argument in get_args(current)
                    if isinstance(argument, type)
                    and issubclass(argument, BaseModel)
                    and "mutation_kind" in argument.model_fields
                    and part in get_args(argument.model_fields["mutation_kind"].annotation)
                ),
                None,
            )
            if branch is not None:
                current = branch
                continue
        if (
            type(part) is int
            and part >= 0
            and (max_location_index is None or part <= max_location_index)
        ):
            result.append(part)
            current = _collection_item_type(current)
            continue
        model = _model_type(current)
        if (
            isinstance(part, str)
            and model is not None
            and part in model.model_fields
            and (
                allowed_location_fields is None
                or part in allowed_location_fields
            )
        ):
            result.append(part)
            current = model.model_fields[part].annotation
        else:
            result.append("field")
            current = None
    return result


def _safe_issues(
    error: ValidationError | None,
    *,
    root_model: type[BaseModel] | None,
    allowed_location_fields: frozenset[str] | None = None,
    allowed_issue_types: frozenset[str] | None = None,
    max_location_index: int | None = None,
    max_location_parts: int = 16,
    resolve_union_tags: bool = False,
) -> list[dict[str, object]]:
    if error is None or root_model is None:
        return []
    try:
        raw_issues = error.errors(
            include_url=False,
            include_context=False,
            include_input=False,
        )
    except Exception:
        return []
    issues: list[dict[str, object]] = []
    for issue in raw_issues[:8] if isinstance(raw_issues, list) else []:
        if not isinstance(issue, Mapping):
            continue
        issue_type = issue.get("type")
        issues.append(
            {
                "location": _safe_location(
                    issue.get("loc"),
                    root_model=root_model,
                    allowed_location_fields=allowed_location_fields,
                    max_location_index=max_location_index,
                    max_location_parts=max_location_parts,
                    resolve_union_tags=resolve_union_tags,
                ),
                "type": (
                    issue_type
                    if isinstance(issue_type, str)
                    and _SAFE_ISSUE_TYPE.fullmatch(issue_type) is not None
                    and (
                        allowed_issue_types is None
                        or issue_type in allowed_issue_types
                    )
                    else "validation_error"
                ),
            }
        )
    return issues


def _safe_frame(
    *,
    selected: BaseException,
    chain: tuple[BaseException, ...],
    first_party_module_prefix: str | None,
    first_party_source_root: Path | None,
    allow_packaged_source_suffix: bool,
) -> tuple[str, str, int]:
    frame_owner = "unknown"
    frame_function = "unknown"
    frame_line = 0
    sources = (selected,) if first_party_module_prefix is None else tuple(reversed(chain))
    for source in sources:
        frames = []
        traceback_frame = source.__traceback__
        while traceback_frame is not None:
            frames.append(traceback_frame)
            traceback_frame = traceback_frame.tb_next
        for candidate in reversed(frames):
            owner = _safe_token(
                candidate.tb_frame.f_globals.get("__name__"),
                fallback="unknown",
            )
            function = _safe_token(
                candidate.tb_frame.f_code.co_name,
                fallback="unknown",
            )
            line = candidate.tb_lineno
            if first_party_module_prefix is not None and not (
                owner == first_party_module_prefix
                or owner.startswith(first_party_module_prefix + ".")
            ):
                continue
            if first_party_source_root is not None:
                source_matches = False
                try:
                    source_path = Path(candidate.tb_frame.f_code.co_filename).resolve()
                    source_matches = source_path.is_relative_to(first_party_source_root)
                except (OSError, RuntimeError, ValueError):
                    source_path = None
                if (
                    not source_matches
                    and allow_packaged_source_suffix
                    and source_path is not None
                    and first_party_module_prefix is not None
                ):
                    # Frozen bytecode can retain its build-source filename while
                    # __file__ moves under the runtime extraction root.
                    normalized = source_path.as_posix().casefold()
                    module_path = owner.replace(".", "/").casefold()
                    source_matches = normalized.endswith(f"/{module_path}.py") or (
                        normalized.endswith(f"/{module_path}/__init__.py")
                    )
                if not source_matches:
                    continue
            if (
                owner == "unknown"
                or function == "unknown"
                or type(line) is not int
                or not 0 < line <= 2_147_483_647
            ):
                continue
            return owner, function, line
    return frame_owner, frame_function, frame_line


def safe_exception_diagnostic(
    error: BaseException,
    *,
    validation_models: Mapping[str, type[BaseModel]],
    allowed_exception_types: frozenset[str],
    exception_type_aliases: tuple[
        tuple[type[BaseException], str], ...
    ] = (),
    first_party_module_prefix: str | None = None,
    first_party_source_root: Path | None = None,
    allow_packaged_source_suffix: bool = False,
    select_outer_non_validation: bool = False,
    allowed_location_fields: frozenset[str] | None = None,
    allowed_issue_types: frozenset[str] | None = None,
    max_location_index: int | None = None,
    max_location_parts: int = 16,
    resolve_union_tags: bool = False,
) -> dict[str, object]:
    """Project bounded exception coordinates without messages, values, or paths."""

    chain = _exception_chain(error)
    validation = next(
        (item for item in chain if isinstance(item, ValidationError)),
        None,
    )
    selected = (
        validation
        if validation is not None
        else (error if select_outer_non_validation else chain[-1])
    )
    exception_type = type(selected).__name__
    if validation is None:
        alias_source = error if select_outer_non_validation else selected
        exception_type = next(
            (
                alias
                for exception_class, alias in exception_type_aliases
                if isinstance(alias_source, exception_class)
            ),
            exception_type,
        )
    if exception_type not in allowed_exception_types:
        exception_type = "UnknownError"
    validation_model = None
    root_model = None
    if validation is not None:
        root_model = validation_models.get(validation.title)
        if root_model is not None:
            validation_model = validation.title
    frame_owner, frame_function, frame_line = _safe_frame(
        selected=selected,
        chain=chain,
        first_party_module_prefix=first_party_module_prefix,
        first_party_source_root=first_party_source_root,
        allow_packaged_source_suffix=allow_packaged_source_suffix,
    )
    return {
        "exception_type": exception_type,
        "validation_model": validation_model,
        "frame_owner": frame_owner,
        "frame_function": frame_function,
        "frame_line": frame_line,
        "issues": _safe_issues(
            validation,
            root_model=root_model,
            allowed_location_fields=allowed_location_fields,
            allowed_issue_types=allowed_issue_types,
            max_location_index=max_location_index,
            max_location_parts=max_location_parts,
            resolve_union_tags=resolve_union_tags,
        ),
    }


def _safe_exception(error: BaseException) -> dict[str, object]:
    return safe_exception_diagnostic(
        error,
        validation_models={_VALIDATION_MODEL: StandardTaskSubmitRequest},
        allowed_exception_types=frozenset(
            {*_SAFE_EXCEPTION_TYPES, "UnknownError"}
        ),
    )


class RecentRequestFailureDiagnostics:
    """A bounded view of safe standard-port failure coordinates."""

    def __init__(
        self,
        *,
        wall_clock: Callable[[], int] = _unix_ms,
        monotonic_clock: Callable[[], int] = _monotonic_ms,
        serializer: Callable[[object], bytes] = _encode_json,
    ) -> None:
        self._wall_clock = wall_clock
        self._monotonic_clock = monotonic_clock
        self._serializer = serializer
        self._entries: deque[tuple[int, dict[str, object]]] = deque(
            maxlen=REQUEST_FAILURE_DIAGNOSTIC_CAPACITY
        )
        self._lock = threading.Lock()

    def record_submit_rejection(
        self,
        *,
        trace: object,
        error: BaseException,
    ) -> None:
        try:
            occurred_at = self._wall_clock()
            observed_at = self._monotonic_clock()
            trace_ref = _trace_ref(trace)
            if (
                type(occurred_at) is not int
                or occurred_at < 0
                or type(observed_at) is not int
                or observed_at < 0
                or trace_ref is None
            ):
                return
            entry: dict[str, object] = {
                "occurred_at_unix_ms": occurred_at,
                "operation": _SUBMIT_OPERATION,
                "trace_ref": trace_ref,
                "error_code": _REQUEST_INVALID,
                **_safe_exception(error),
            }
            self._serializer(entry)
            with self._lock:
                self._prune_locked(observed_at)
                self._entries.append(
                    (observed_at + REQUEST_FAILURE_DIAGNOSTIC_TTL_MS, entry)
                )
        except Exception:
            return

    def record_operation_failure(
        self,
        *,
        request_id: object,
        operation: object,
        execution_ref: object,
        error: BaseException,
    ) -> None:
        try:
            safe_request_id = _safe_token(request_id, fallback="unknown")
            safe_operation = _safe_token(operation, fallback="unknown")
            safe_execution_ref = (
                execution_ref
                if isinstance(execution_ref, str)
                and _PUBLIC_TASK_REF.fullmatch(execution_ref) is not None
                else None
            )
            occurred_at = self._wall_clock()
            observed_at = self._monotonic_clock()
            if (
                type(occurred_at) is not int
                or not 0 <= occurred_at <= 9_007_199_254_740_991
                or type(observed_at) is not int
                or observed_at < 0
                or safe_request_id == "unknown"
                or safe_operation == "unknown"
            ):
                return
            diagnostic = safe_exception_diagnostic(
                error,
                validation_models={},
                allowed_exception_types=_OPERATION_EXCEPTION_TYPES,
                first_party_module_prefix=_FIRST_PARTY_MODULE_PREFIX,
                first_party_source_root=_FIRST_PARTY_SOURCE_ROOT,
                allow_packaged_source_suffix=bool(getattr(sys, "frozen", False)),
                select_outer_non_validation=True,
            )
            entry: dict[str, object] = {
                "occurred_at_unix_ms": occurred_at,
                "operation": safe_operation,
                "request_id": safe_request_id,
                "execution_ref": safe_execution_ref,
                "error_code": _OPERATION_FAILED,
                "exception_type": diagnostic["exception_type"],
                "frame_owner": diagnostic["frame_owner"],
                "frame_function": diagnostic["frame_function"],
                "frame_line": diagnostic["frame_line"],
            }
            self._serializer(entry)
            with self._lock:
                self._prune_locked(observed_at)
                self._entries.append(
                    (observed_at + REQUEST_FAILURE_DIAGNOSTIC_TTL_MS, entry)
                )
        except Exception:
            return

    def record_management_failure(
        self,
        *,
        trace: object,
        operation: object,
        error_code: object,
        error: BaseException | None = None,
    ) -> None:
        try:
            if not isinstance(operation, str) or operation not in MANAGEMENT_DIAGNOSTIC_MODELS:
                return
            occurred_at = self._wall_clock()
            observed_at = self._monotonic_clock()
            trace_ref = _trace_ref(trace)
            if (
                type(occurred_at) is not int
                or not 0 <= occurred_at <= 9_007_199_254_740_991
                or type(observed_at) is not int
                or observed_at < 0
                or trace_ref is None
            ):
                return
            model = MANAGEMENT_DIAGNOSTIC_MODELS[operation]
            diagnostic = (
                safe_exception_diagnostic(
                    error,
                    validation_models={model.__name__: model} if model is not None else {},
                    allowed_exception_types=_MANAGEMENT_EXCEPTION_TYPES,
                    exception_type_aliases=(
                        (ProviderManagementError, "ProviderManagementError"),
                        (ControlSettingsError, "ControlSettingsError"),
                        (WebManagementError, "WebManagementError"),
                        (WorkbenchOcrError, "WorkbenchOcrError"),
                        (ConfigError, "ConfigError"),
                    ),
                    first_party_module_prefix=_FIRST_PARTY_MODULE_PREFIX,
                    first_party_source_root=_FIRST_PARTY_SOURCE_ROOT,
                    allow_packaged_source_suffix=bool(getattr(sys, "frozen", False)),
                    select_outer_non_validation=True,
                    allowed_location_fields=MANAGEMENT_DIAGNOSTIC_FIELDS,
                    allowed_issue_types=MANAGEMENT_DIAGNOSTIC_ISSUE_TYPES,
                    max_location_index=4_095,
                    resolve_union_tags=True,
                )
                if error is not None
                else {
                    "exception_type": "UnknownError", "validation_model": None,
                    "frame_owner": "unknown", "frame_function": "unknown", "frame_line": 0, "issues": [],
                }
            )
            entry = {
                "occurred_at_unix_ms": occurred_at,
                "operation": operation,
                "trace_ref": trace_ref,
                "error_code": _management_error_code(operation, error_code),
                **diagnostic,
            }
            self._serializer(entry)
            with self._lock:
                self._prune_locked(observed_at)
                self._entries.append((observed_at + REQUEST_FAILURE_DIAGNOSTIC_TTL_MS, entry))
        except Exception:
            return

    def recent(self, *, limit: int) -> tuple[list[dict[str, object]], bool]:
        if type(limit) is not int or not 1 <= limit <= REQUEST_FAILURE_DIAGNOSTIC_CAPACITY:
            return [], False
        try:
            now = self._monotonic_clock()
            if type(now) is not int or now < 0:
                return [], False
            with self._lock:
                self._prune_locked(now)
                live = [entry for _deadline, entry in reversed(self._entries)]
            selected = live[:limit]
            copies = [json.loads(self._serializer(item)) for item in selected]
            if not all(isinstance(item, dict) for item in copies):
                return [], False
            return copies, len(live) > limit
        except Exception:
            return [], False

    def _prune_locked(self, now: int) -> None:
        while self._entries:
            expires_at, _entry = self._entries[0]
            if now >= expires_at:
                self._entries.popleft()
                continue
            break


__all__ = [
    "MANAGEMENT_DIAGNOSTIC_FIELDS",
    "MANAGEMENT_DIAGNOSTIC_ISSUE_TYPES",
    "MANAGEMENT_DIAGNOSTIC_MODELS",
    "REQUEST_FAILURES_OPERATION",
    "REQUEST_FAILURES_RESULT_OPERATION",
    "REQUEST_FAILURE_DIAGNOSTIC_CAPACITY",
    "REQUEST_FAILURE_DIAGNOSTIC_TTL_MS",
    "RecentRequestFailureDiagnostics",
]
