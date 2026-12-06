"""Durable Workbench-owned lifecycle for local OCR tasks."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import threading
import time
from typing import Any, Callable, Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, model_validator

from .ocr import (
    DEFAULT_MAX_INPUT_BYTES,
    DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MAX_RSS_BYTES,
    DEEPSEEK_DEFAULT_MAX_RSS_BYTES,
    MAX_MAX_RSS_BYTES,
    MAX_TIMEOUT_MS,
    MIN_MAX_RSS_BYTES,
    OCR_PROTOCOL,
    OcrExecuteRequest,
    OcrExecutionPolicy,
    OcrExecutionResult,
    OcrModelDescriptor,
    PP_OCR_MODEL_ID,
    DEEPSEEK_OCR_MODEL_ID,
    WorkbenchOcrError,
    WorkbenchOcrRegistry,
)


MAX_ACTIVE_TASKS = 128
MAX_RETAINED_TASKS = 1_000
MAX_TASK_STATE_BYTES = 128 * 1024
MAX_RESULT_BYTES = DEFAULT_MAX_OUTPUT_BYTES
TERMINAL_RETENTION_DAYS = 7
RETENTION_CHECK_INTERVAL_SECONDS = 7 * 24 * 60 * 60
_TERMINAL_STATES = frozenset({"succeeded", "failed", "cancelled"})
_TASK_STATES = frozenset(
    {"queued", "running", "cancelling", "succeeded", "failed", "cancelled"}
)
_IDENTIFIER_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$"
_SHA256_PATTERN = r"^[0-9a-f]{64}$"
_RETIRED_DEEPSEEK_CPU_MODEL_ID = "deepseek-ocr-cpu-experiment"
_MODEL_PREPARING_CODE = "llm.workbench.ocr.model_preparing"
_MODEL_PREPARATION_TIMED_OUT_CODE = (
    "llm.workbench.ocr.model_preparation_timed_out"
)

OcrChatRouteResolver = Callable[[dict[str, Any]], dict[str, str]]
OcrChatForwardExecutor = Callable[
    [dict[str, Any], threading.Event],
    dict[str, Any],
]
OcrChatForwardCompleter = Callable[[str], None]


class OcrTaskStartRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    request_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    model_id: str | None = Field(default=None, pattern=_IDENTIFIER_PATTERN)
    input_path: str = Field(min_length=1, max_length=32_768)
    source_sha256: str = Field(pattern=_SHA256_PATTERN)
    continuation_hint: str | None = Field(default=None, max_length=40)
    chat_channel_id: str | None = Field(default=None, pattern=_IDENTIFIER_PATTERN)
    chat_model_id: str | None = Field(default=None, pattern=_IDENTIFIER_PATTERN)
    chat_definition_fingerprint: str | None = Field(
        default=None,
        pattern=_SHA256_PATTERN,
    )

    @model_validator(mode="after")
    def validate_chat_route(self) -> "OcrTaskStartRequest":
        if (self.chat_channel_id is None) != (self.chat_model_id is None):
            raise ValueError("chat channel and model must be supplied together")
        if self.chat_channel_id is None and self.chat_definition_fingerprint is not None:
            raise ValueError("default chat route cannot carry a fingerprint")
        return self


class OcrTaskReference(BaseModel):
    model_config = ConfigDict(extra="forbid")

    task_id: str = Field(pattern=_IDENTIFIER_PATTERN)


class OcrTaskListRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    limit: int = Field(default=50, ge=1, le=100)


class OcrTaskCancelRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    task_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    expected_revision: int | None = Field(default=None, gt=0)


class OcrPolicyUpdateRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    model_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    expected_revision: int = Field(gt=0)
    timeout_ms: int = Field(gt=0, le=MAX_TIMEOUT_MS)
    max_input_bytes: int = Field(gt=0, le=DEFAULT_MAX_INPUT_BYTES)
    max_output_bytes: int = Field(gt=0, le=DEFAULT_MAX_OUTPUT_BYTES)
    max_rss_bytes: int = Field(ge=MIN_MAX_RSS_BYTES, le=MAX_MAX_RSS_BYTES)


class OcrSettingsUpdateRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    expected_revision: int = Field(gt=0)
    enabled: bool


class OcrFrozenExecution(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    engine_version: str = Field(min_length=1, max_length=128)
    model_revision: str | None = Field(default=None, max_length=256)
    model_digest_sha256: str = Field(pattern=_SHA256_PATTERN)
    dependency_digest_sha256: str = Field(pattern=_SHA256_PATTERN)
    policy: OcrExecutionPolicy


class OcrFrozenChatRoute(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    channel_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    model_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    definition_fingerprint: str = Field(pattern=_SHA256_PATTERN)


class _OcrTaskRecord(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal[2] = 2
    task_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    request_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    request_fingerprint: str = Field(pattern=_SHA256_PATTERN)
    state: Literal[
        "queued", "running", "cancelling", "succeeded", "failed", "cancelled"
    ]
    revision: int = Field(gt=0)
    model_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    source_sha256: str = Field(pattern=_SHA256_PATTERN)
    source_size_bytes: int = Field(gt=0, le=DEFAULT_MAX_INPUT_BYTES)
    managed_input_name: str = Field(pattern=r"^[A-Za-z0-9._-]{1,192}$")
    execution_kind: Literal["local_ocr", "chat_forward"] = "local_ocr"
    continuation_hint: str | None = Field(default=None, max_length=40)
    frozen_execution: OcrFrozenExecution | None = None
    frozen_chat_route: OcrFrozenChatRoute | None = None
    chat_timeout_ms: int | None = Field(default=None, gt=0, le=MAX_TIMEOUT_MS)
    pending_policy: OcrExecutionPolicy | None = None
    preparation_deadline_unix_ms: int | None = Field(default=None, gt=0)
    attempt_count: int = Field(ge=0, le=100)
    created_at_unix_ms: int = Field(gt=0)
    updated_at_unix_ms: int = Field(gt=0)
    started_at_unix_ms: int | None = Field(default=None, gt=0)
    completed_at_unix_ms: int | None = Field(default=None, gt=0)
    cancel_requested: bool = False
    error_code: str | None = Field(default=None, max_length=128)
    result_store_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    transport_released: bool = True

    @model_validator(mode="before")
    @classmethod
    def migrate_v1(cls, value: Any) -> Any:
        if isinstance(value, dict):
            migrated = dict(value)
            migrated.pop("config_sha256", None)
            migrated.setdefault(
                "transport_released",
                migrated.get("execution_kind", "local_ocr") != "chat_forward",
            )
            if migrated.get("schema_version", 1) != 1:
                return migrated
            migrated["schema_version"] = 2
            migrated.setdefault("execution_kind", "local_ocr")
            migrated.setdefault("continuation_hint", None)
            migrated.setdefault("frozen_chat_route", None)
            migrated.setdefault("chat_timeout_ms", None)
            return migrated
        return value

    @model_validator(mode="after")
    def validate_state(self) -> "_OcrTaskRecord":
        pending = self.pending_policy is not None
        if pending != (self.preparation_deadline_unix_ms is not None):
            raise ValueError("OCR preparation policy and deadline must be frozen together")
        if (
            self.preparation_deadline_unix_ms is not None
            and self.preparation_deadline_unix_ms <= self.created_at_unix_ms
        ):
            raise ValueError("OCR preparation deadline must follow task creation")
        if self.execution_kind == "local_ocr":
            if self.frozen_chat_route is not None or self.chat_timeout_ms is not None:
                raise ValueError("local OCR task cannot freeze a chat route")
            if self.state == "queued":
                if (self.frozen_execution is None) != pending:
                    raise ValueError(
                        "queued local OCR task requires one frozen or pending execution"
                    )
            elif pending:
                raise ValueError("only queued local OCR tasks may await preparation")
            if self.state in {"running", "cancelling", "succeeded"} and (
                self.frozen_execution is None
            ):
                raise ValueError("active local OCR task requires a frozen execution")
        if self.execution_kind == "chat_forward" and (
            self.frozen_execution is not None
            or self.frozen_chat_route is None
            or self.chat_timeout_ms is None
            or pending
        ):
            raise ValueError("chat-forward OCR task requires one chat route snapshot")
        if self.execution_kind == "local_ocr" and not self.transport_released:
            raise ValueError("local OCR task cannot retain a chat transport")
        terminal = self.state in _TERMINAL_STATES
        if self.state not in _TASK_STATES:
            raise ValueError("invalid OCR task state")
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("invalid OCR task update time")
        if terminal != (self.completed_at_unix_ms is not None):
            raise ValueError("invalid OCR task completion time")
        if self.state == "queued" and self.started_at_unix_ms is not None:
            raise ValueError("invalid OCR task start time")
        if self.state in {"running", "cancelling", "succeeded"} and (
            self.started_at_unix_ms is None
        ):
            raise ValueError("invalid OCR task start time")
        if (self.state == "succeeded") != (self.result_store_sha256 is not None):
            raise ValueError("invalid OCR task result fence")
        if (self.state in {"failed", "cancelled"}) != (self.error_code is not None):
            raise ValueError("invalid OCR task error projection")
        if (self.state in {"cancelling", "cancelled"}) != self.cancel_requested:
            raise ValueError("invalid OCR cancellation projection")
        if self.error_code is not None and not _stable_code(self.error_code):
            raise ValueError("invalid OCR task error code")
        return self


class _PolicyState(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal[2] = 2
    policies: dict[str, OcrExecutionPolicy]
    default_engine_id: str | None = Field(default=None, max_length=128)
    settings_revision: int = Field(default=1, gt=0)
    enabled: bool = True

    @model_validator(mode="before")
    @classmethod
    def migrate_v1(cls, value: Any) -> Any:
        if isinstance(value, dict):
            migrated = dict(value)
            policies = dict(migrated.get("policies") or {})
            retired_policy = policies.pop(_RETIRED_DEEPSEEK_CPU_MODEL_ID, None)
            if DEEPSEEK_OCR_MODEL_ID not in policies and isinstance(
                retired_policy, dict
            ):
                gpu_policy = dict(retired_policy)
                gpu_policy["max_rss_bytes"] = max(
                    int(gpu_policy.get("max_rss_bytes") or 0),
                    DEEPSEEK_DEFAULT_MAX_RSS_BYTES,
                )
                policies[DEEPSEEK_OCR_MODEL_ID] = gpu_policy
            policies.setdefault(
                DEEPSEEK_OCR_MODEL_ID,
                {
                    "policy_revision": 1,
                    "timeout_ms": 120_000,
                    "max_input_bytes": DEFAULT_MAX_INPUT_BYTES,
                    "max_output_bytes": DEFAULT_MAX_OUTPUT_BYTES,
                    "max_rss_bytes": DEEPSEEK_DEFAULT_MAX_RSS_BYTES,
                },
            )
            migrated["policies"] = policies
            if migrated.get("default_engine_id") == _RETIRED_DEEPSEEK_CPU_MODEL_ID:
                migrated["default_engine_id"] = DEEPSEEK_OCR_MODEL_ID
        if isinstance(value, dict) and value.get("schema_version", 1) == 1:
            migrated["schema_version"] = 2
            migrated.setdefault("settings_revision", 1)
            migrated.setdefault("enabled", True)
            return migrated
        return migrated if isinstance(value, dict) else value

    @model_validator(mode="after")
    def validate_models(self) -> "_PolicyState":
        if set(self.policies) != {PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID}:
            raise ValueError("OCR policy registry is incomplete")
        if (
            self.default_engine_id is not None
            and self.default_engine_id not in self.policies
        ):
            raise ValueError("OCR default engine is not registered")
        return self


class WorkbenchOcrTaskManager:
    """Owns staging, persistence, recovery, execution, and result access."""

    def __init__(
        self,
        state_root: str | Path,
        registry: WorkbenchOcrRegistry,
        *,
        poll_interval_seconds: float = 0.05,
        chat_route_resolver: OcrChatRouteResolver | None = None,
        chat_forward_executor: OcrChatForwardExecutor | None = None,
        chat_forward_completer: OcrChatForwardCompleter | None = None,
        owns_registry: bool = True,
        frozen_registry: bool = False,
        preserved_snapshot_pins: set[tuple[str, str]] | None = None,
        runtime_instance_ref: str | None = None,
    ) -> None:
        self._state_root = Path(state_root).resolve()
        self._task_root = self._state_root / "tasks"
        self._input_root = self._state_root / "inputs"
        self._result_root = self._state_root / "results"
        self._policy_path = self._state_root / "policies.json"
        self._registry = registry
        self._chat_route_resolver = chat_route_resolver
        self._chat_forward_executor = chat_forward_executor
        self._chat_forward_completer = chat_forward_completer
        self._owns_registry = owns_registry
        self._frozen_registry = frozen_registry
        self._preserved_snapshot_pins = frozenset(preserved_snapshot_pins or ())
        if runtime_instance_ref is not None:
            from .v2.runtime_instances import validate_runtime_instance_ref

            runtime_instance_ref = validate_runtime_instance_ref(
                runtime_instance_ref
            )
        self._runtime_instance_ref = runtime_instance_ref
        self._poll_interval_seconds = max(0.01, poll_interval_seconds)
        self._lock = threading.RLock()
        self._wake = threading.Event()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._running_cancellations: dict[str, threading.Event] = {}
        self._tasks: dict[str, _OcrTaskRecord] = {}
        self._policies = self._default_policies()
        self._default_engine_id: str | None = None
        self._settings_revision = 1
        self._enabled = True
        self._fatal_error: str | None = None
        self._stopping = False
        self._quarantined_state_files = 0
        self._next_retention_check_monotonic = 0.0

    def start(self) -> None:
        if not self._frozen_registry:
            self._registry.start()
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return
            self._fatal_error = None
            self._stopping = False
            self._quarantined_state_files = 0
            try:
                for root in (
                    self._state_root,
                    self._task_root,
                    self._input_root,
                    self._result_root,
                ):
                    root.mkdir(parents=True, exist_ok=True)
                policy_state = self._load_policy_state_locked()
                self._policies = dict(policy_state.policies)
                self._default_engine_id = policy_state.default_engine_id
                self._settings_revision = policy_state.settings_revision
                self._enabled = policy_state.enabled
                self._tasks = self._load_and_recover_locked()
                self._prune_locked()
                self._remove_orphans_locked()
                self._next_retention_check_monotonic = (
                    time.monotonic() + RETENTION_CHECK_INTERVAL_SECONDS
                )
                self._sync_snapshot_pins_locked()
            except Exception as error:
                self._tasks = {}
                self._fatal_error = (
                    str(error)
                    if isinstance(error, WorkbenchOcrError)
                    else "llm.workbench.ocr.store_unavailable"
                )
                self._thread = None
                return
            self._stop.clear()
            self._wake.clear()
            self._thread = threading.Thread(
                target=self._run_loop,
                name="yichen-workbench-ocr-controller",
                daemon=True,
            )
            self._thread.start()
            self._wake.set()

    def stop(self) -> None:
        with self._lock:
            thread = self._thread
            self._stopping = True
            self._stop.set()
            self._wake.set()
            for cancellation in self._running_cancellations.values():
                cancellation.set()
        if thread is not None:
            thread.join(timeout=5)
            if thread.is_alive():
                raise RuntimeError("llm.workbench.ocr.runtime_stop_timeout")
        with self._lock:
            if self._thread is thread:
                self._thread = None
            self._running_cancellations.clear()
        if self._owns_registry:
            self._registry.stop()

    def health(self) -> dict[str, Any]:
        with self._lock:
            active = sum(task.state not in _TERMINAL_STATES for task in self._tasks.values())
            return {
                "status": (
                    "unavailable"
                    if self._fatal_error is not None
                    else "healthy"
                    if self._thread is not None and self._thread.is_alive()
                    else "stopped"
                ),
                "registered_models": 2,
                "task_count": len(self._tasks),
                "active_tasks": active,
                "quarantined_state_files": self._quarantined_state_files,
            }

    def catalog(self, payload: dict[str, Any] | None = None) -> dict[str, Any]:
        with self._lock:
            self._require_available_locked()
            policies = dict(self._policies)
        return self._registry.catalog(
            payload,
            policies=policies,
            frozen_only=self._frozen_registry,
        )

    def start_task(self, payload: dict[str, Any]) -> dict[str, Any]:
        request = OcrTaskStartRequest.model_validate(payload)
        task_identity = request.request_id
        if self._runtime_instance_ref is not None:
            task_identity = f"{self._runtime_instance_ref}\0{task_identity}"
        task_id = f"ocr-{_sha256(task_identity.encode('utf-8'))[:32]}"
        with self._lock:
            self._require_available_locked()
            existing = self._tasks.get(task_id)
            if existing is not None:
                if (
                    existing.request_id != request.request_id
                    or existing.source_sha256 != request.source_sha256
                    or existing.continuation_hint != request.continuation_hint
                    or (
                        existing.execution_kind == "local_ocr"
                        and request.model_id is not None
                        and request.model_id != existing.model_id
                    )
                ):
                    raise WorkbenchOcrError("llm.workbench.ocr.task_conflict")
                return self._snapshot(existing)
            enabled = self._enabled
            selected_ocr_model_id = request.model_id or (
                self._default_engine_id or PP_OCR_MODEL_ID
            )
            policy = self._policies.get(selected_ocr_model_id)
            if policy is None:
                raise WorkbenchOcrError("llm.workbench.ocr.model_unknown")

        execution_kind: Literal["local_ocr", "chat_forward"] = (
            "local_ocr" if enabled else "chat_forward"
        )
        frozen_chat_route: OcrFrozenChatRoute | None = None
        if execution_kind == "chat_forward":
            if self._chat_route_resolver is None:
                raise WorkbenchOcrError("llm.workbench.ocr.chat_route_unavailable")
            try:
                frozen_chat_route = OcrFrozenChatRoute.model_validate(
                    self._chat_route_resolver(
                        {
                            "channel_id": request.chat_channel_id,
                            "model_id": request.chat_model_id,
                            "definition_fingerprint": (
                                request.chat_definition_fingerprint
                            ),
                        }
                    )
                )
            except WorkbenchOcrError:
                raise
            except Exception as error:
                code = str(error)
                raise WorkbenchOcrError(
                    code
                    if _stable_code(code)
                    else "llm.workbench.ocr.chat_route_unavailable"
                ) from error
        model_id = (
            selected_ocr_model_id
            if execution_kind == "local_ocr"
            else frozen_chat_route.model_id
            if frozen_chat_route is not None
            else selected_ocr_model_id
        )
        fingerprint = _sha256(
            _canonical_bytes(
                {
                    "execution_kind": execution_kind,
                    "model_id": model_id,
                    "source_sha256": request.source_sha256,
                    "continuation_hint": request.continuation_hint,
                    "frozen_chat_route": (
                        frozen_chat_route.model_dump(mode="json")
                        if frozen_chat_route is not None
                        else None
                    ),
                }
            )
        )
        with self._lock:
            self._require_available_locked()
            existing = self._tasks.get(task_id)
            if existing is not None:
                if (
                    existing.request_id != request.request_id
                    or existing.request_fingerprint != fingerprint
                ):
                    raise WorkbenchOcrError("llm.workbench.ocr.task_conflict")
                return self._snapshot(existing)
            if (
                sum(task.state not in _TERMINAL_STATES for task in self._tasks.values())
                >= MAX_ACTIVE_TASKS
                or len(self._tasks) >= MAX_RETAINED_TASKS
            ):
                raise WorkbenchOcrError("llm.workbench.ocr.task_capacity_full")
        frozen: OcrFrozenExecution | None = None
        pending_policy: OcrExecutionPolicy | None = None
        if execution_kind == "local_ocr":
            descriptor = self._registry.probe(
                selected_ocr_model_id,
                policy=policy,
                frozen_only=self._frozen_registry,
            )
            if descriptor.availability == "unavailable":
                reason_code = (
                    descriptor.reason_code or "llm.workbench.ocr.model_unavailable"
                )
                if reason_code != _MODEL_PREPARING_CODE:
                    raise WorkbenchOcrError(reason_code)
                pending_policy = policy
            else:
                frozen = _freeze_local_execution(
                    model_id=selected_ocr_model_id,
                    policy=policy,
                    descriptor=descriptor,
                )

        source_path = Path(request.input_path)
        if not source_path.is_absolute():
            raise WorkbenchOcrError("llm.workbench.ocr.input_path_invalid")
        try:
            source_path = source_path.resolve(strict=True)
            if not source_path.is_file():
                raise OSError("OCR source is not a non-empty file")
            with source_path.open("rb") as handle:
                source = handle.read(policy.max_input_bytes + 1)
        except WorkbenchOcrError:
            raise
        except OSError as error:
            raise WorkbenchOcrError("llm.workbench.ocr.input_unreadable") from error
        if not source or len(source) > policy.max_input_bytes:
            raise WorkbenchOcrError("llm.workbench.ocr.input_size_invalid")
        if _sha256(source) != request.source_sha256:
            raise WorkbenchOcrError("llm.workbench.ocr.source_changed")

        suffix = _safe_suffix(source_path.suffix)
        managed_input_name = f"{task_id}{suffix}"
        managed_input_path = self._input_root / managed_input_name
        now = _now_ms()
        record = _OcrTaskRecord(
            task_id=task_id,
            request_id=request.request_id,
            request_fingerprint=fingerprint,
            state="queued",
            revision=1,
            model_id=model_id,
            source_sha256=request.source_sha256,
            source_size_bytes=len(source),
            managed_input_name=managed_input_name,
            execution_kind=execution_kind,
            continuation_hint=request.continuation_hint,
            frozen_execution=frozen,
            frozen_chat_route=frozen_chat_route,
            chat_timeout_ms=(
                policy.timeout_ms if execution_kind == "chat_forward" else None
            ),
            pending_policy=pending_policy,
            preparation_deadline_unix_ms=(
                now + policy.timeout_ms if pending_policy is not None else None
            ),
            attempt_count=0,
            created_at_unix_ms=now,
            updated_at_unix_ms=now,
            transport_released=execution_kind != "chat_forward",
        )

        with self._lock:
            self._require_available_locked()
            existing = self._tasks.get(task_id)
            if existing is not None:
                if (
                    existing.request_id != request.request_id
                    or existing.request_fingerprint != fingerprint
                ):
                    raise WorkbenchOcrError("llm.workbench.ocr.task_conflict")
                return self._snapshot(existing)
            if (
                sum(task.state not in _TERMINAL_STATES for task in self._tasks.values())
                >= MAX_ACTIVE_TASKS
                or len(self._tasks) >= MAX_RETAINED_TASKS
            ):
                raise WorkbenchOcrError("llm.workbench.ocr.task_capacity_full")
            try:
                _atomic_write(
                    managed_input_path,
                    source,
                    "llm.workbench.ocr.store_unavailable",
                )
                self._tasks[task_id] = record
                self._persist_task_locked(record)
                self._sync_snapshot_pins_locked()
            except Exception:
                self._tasks.pop(task_id, None)
                _unlink_quietly(managed_input_path)
                raise
            self._wake.set()
            return self._snapshot(record)

    def status(self, payload: dict[str, Any]) -> dict[str, Any]:
        reference = OcrTaskReference.model_validate(payload)
        with self._lock:
            self._require_available_locked()
            return self._snapshot(self._task_locked(reference.task_id))

    def list_recent(self, payload: dict[str, Any] | None = None) -> dict[str, Any]:
        request = OcrTaskListRequest.model_validate(payload or {})
        with self._lock:
            self._require_available_locked()
            ordered = sorted(
                self._tasks.values(),
                key=lambda task: (-task.updated_at_unix_ms, task.task_id),
            )
            return {
                "protocol": OCR_PROTOCOL,
                "tasks": [self._snapshot(task) for task in ordered[: request.limit]],
                "total_count": len(ordered),
            }

    def cancel(self, payload: dict[str, Any]) -> dict[str, Any]:
        request = OcrTaskCancelRequest.model_validate(payload)
        with self._lock:
            self._require_available_locked()
            record = self._task_locked(request.task_id)
            if (
                request.expected_revision is not None
                and request.expected_revision != record.revision
            ):
                raise WorkbenchOcrError("llm.workbench.ocr.task_revision_conflict")
            if record.state in _TERMINAL_STATES:
                return self._snapshot(record)
            record.cancel_requested = True
            record.error_code = None
            if record.state == "queued":
                record.state = "cancelled"
                record.completed_at_unix_ms = _now_ms()
                record.error_code = "llm.workbench.ocr.cancelled"
                record.pending_policy = None
                record.preparation_deadline_unix_ms = None
            else:
                record.state = "cancelling"
                cancellation = self._running_cancellations.get(record.task_id)
                if cancellation is not None:
                    cancellation.set()
            self._touch_and_persist_locked(record)
            if record.state == "cancelled":
                _unlink_quietly(self._input_path(record))
            self._wake.set()
            return self._snapshot(record)

    def result(self, payload: dict[str, Any]) -> dict[str, Any]:
        reference = OcrTaskReference.model_validate(payload)
        with self._lock:
            self._require_available_locked()
            record = self._task_locked(reference.task_id)
            if record.state != "succeeded" or record.result_store_sha256 is None:
                raise WorkbenchOcrError("llm.workbench.ocr.result_not_ready")
            result_path = self._result_path(record.task_id)
            expected_store_sha256 = record.result_store_sha256
            expected = {
                "request_id": record.request_id,
                "source_sha256": record.source_sha256,
                "model_id": record.model_id,
                "execution_kind": record.execution_kind,
            }
            if record.frozen_execution is not None:
                expected.update(
                    {
                        "engine_version": record.frozen_execution.engine_version,
                        "model_revision": record.frozen_execution.model_revision,
                        "model_digest_sha256": (
                            record.frozen_execution.model_digest_sha256
                        ),
                        "dependency_digest_sha256": (
                            record.frozen_execution.dependency_digest_sha256
                        ),
                    }
                )
        try:
            if result_path.is_symlink():
                raise OSError("invalid OCR result file")
            with result_path.open("rb") as handle:
                encoded = handle.read(MAX_RESULT_BYTES + 1)
            if len(encoded) > MAX_RESULT_BYTES:
                raise OSError("invalid OCR result file")
            if _sha256(encoded) != expected_store_sha256:
                raise ValueError("OCR result store digest mismatch")
            result = OcrExecutionResult.model_validate_json(encoded)
        except (OSError, ValueError, ValidationError) as error:
            raise WorkbenchOcrError("llm.workbench.ocr.result_corrupt") from error
        result_payload = result.model_dump(mode="json", exclude_none=True)
        if any(result_payload.get(field) != value for field, value in expected.items()):
            raise WorkbenchOcrError("llm.workbench.ocr.result_fence_mismatch")
        return result_payload

    def update_policy(self, payload: dict[str, Any]) -> dict[str, Any]:
        request = OcrPolicyUpdateRequest.model_validate(payload)
        with self._lock:
            self._require_available_locked()
            current = self._policies.get(request.model_id)
            if current is None:
                raise WorkbenchOcrError("llm.workbench.ocr.model_unknown")
            if current.policy_revision != request.expected_revision:
                raise WorkbenchOcrError("llm.workbench.ocr.policy_conflict")
            updated = OcrExecutionPolicy(
                policy_revision=current.policy_revision + 1,
                timeout_ms=request.timeout_ms,
                max_input_bytes=request.max_input_bytes,
                max_output_bytes=request.max_output_bytes,
                max_rss_bytes=request.max_rss_bytes,
            )
            policies = dict(self._policies)
            policies[request.model_id] = updated
            self._persist_policies_locked(policies)
            self._policies = policies
        return self._registry.probe(
            request.model_id,
            policy=updated,
            frozen_only=self._frozen_registry,
        ).model_dump(mode="json")

    def default_engine_snapshot(self) -> dict[str, Any]:
        with self._lock:
            self._require_available_locked()
            return {
                "default_engine_id": self._default_engine_id or PP_OCR_MODEL_ID,
                "model_ids": [PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID],
            }

    def settings_snapshot(self) -> dict[str, Any]:
        with self._lock:
            self._require_available_locked()
            return {
                "protocol": OCR_PROTOCOL,
                "revision": self._settings_revision,
                "enabled": self._enabled,
            }

    def update_settings(self, payload: dict[str, Any]) -> dict[str, Any]:
        request = OcrSettingsUpdateRequest.model_validate(payload)
        with self._lock:
            self._require_available_locked()
            if request.expected_revision != self._settings_revision:
                raise WorkbenchOcrError("llm.workbench.ocr.settings_conflict")
            if request.enabled != self._enabled:
                self._enabled = request.enabled
                self._settings_revision += 1
                self._persist_policies_locked(self._policies)
            return {
                "protocol": OCR_PROTOCOL,
                "revision": self._settings_revision,
                "enabled": self._enabled,
            }

    def set_default_engine(self, payload: dict[str, Any]) -> dict[str, Any]:
        model_id = payload.get("model_id")
        if set(payload) != {"model_id"} or not isinstance(model_id, str) or not re.fullmatch(_IDENTIFIER_PATTERN, model_id):
            raise WorkbenchOcrError("llm.workbench.ocr.request_invalid")
        with self._lock:
            self._require_available_locked()
            if model_id not in self._policies:
                raise WorkbenchOcrError("llm.workbench.ocr.model_unknown")
            if model_id != (self._default_engine_id or PP_OCR_MODEL_ID):
                model = next(row for row in self.catalog()["models"] if row["model_id"] == model_id)
                if model["availability"] != "available":
                    raise WorkbenchOcrError("llm.workbench.ocr.model_unavailable")
                previous = self._default_engine_id
                self._default_engine_id = model_id
                try:
                    self._persist_policies_locked(self._policies)
                except Exception:
                    self._default_engine_id = previous
                    raise
            return {
                "default_engine_id": self._default_engine_id or PP_OCR_MODEL_ID,
                "model_ids": [PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID],
            }

    def _run_loop(self) -> None:
        while not self._stop.is_set():
            with self._lock:
                if time.monotonic() >= self._next_retention_check_monotonic:
                    self._prune_locked()
                    self._remove_orphans_locked()
                    self._next_retention_check_monotonic = (
                        time.monotonic() + RETENTION_CHECK_INTERVAL_SECONDS
                    )
                pending_releases = sorted(
                    (
                        task
                        for task in self._tasks.values()
                        if task.execution_kind == "chat_forward"
                        and task.state in _TERMINAL_STATES
                        and not task.transport_released
                    ),
                    key=lambda task: (task.updated_at_unix_ms, task.task_id),
                )
                release_task_id = (
                    pending_releases[0].task_id if pending_releases else None
                )
                queued = sorted(
                    (task for task in self._tasks.values() if task.state == "queued"),
                    key=lambda task: (task.created_at_unix_ms, task.task_id),
                )
                task_id = (
                    None
                    if release_task_id is not None
                    else queued[0].task_id if queued else None
                )
                if task_id is not None:
                    record = self._tasks[task_id]
                    awaiting_preparation = (
                        record.execution_kind == "local_ocr"
                        and record.frozen_execution is None
                    )
                    if awaiting_preparation:
                        cancellation = None
                    else:
                        record.state = "running"
                        record.started_at_unix_ms = _now_ms()
                        record.attempt_count += 1
                        cancellation = threading.Event()
                        self._running_cancellations[task_id] = cancellation
                        self._touch_and_persist_locked(record)
                else:
                    awaiting_preparation = False
                    cancellation = None
            if release_task_id is not None:
                if not self._complete_chat_forward_transport(release_task_id):
                    self._wake.wait(max(1.0, self._poll_interval_seconds))
                    self._wake.clear()
                continue
            if task_id is None:
                self._wake.wait(self._poll_interval_seconds)
                self._wake.clear()
                continue
            if awaiting_preparation:
                still_preparing = self._prepare_queued_local_task(task_id)
                if still_preparing:
                    self._wake.wait(self._poll_interval_seconds)
                    self._wake.clear()
                continue
            assert cancellation is not None
            self._execute_task(task_id, cancellation)

    def _prepare_queued_local_task(self, task_id: str) -> bool:
        with self._lock:
            record = self._tasks.get(task_id)
            if (
                record is None
                or record.state != "queued"
                or record.execution_kind != "local_ocr"
                or record.frozen_execution is not None
                or record.pending_policy is None
                or record.preparation_deadline_unix_ms is None
            ):
                return False
            model_id = record.model_id
            policy = record.pending_policy
            deadline_unix_ms = record.preparation_deadline_unix_ms

        if _now_ms() >= deadline_unix_ms:
            self._complete_failed(task_id, _MODEL_PREPARATION_TIMED_OUT_CODE)
            return False
        try:
            descriptor = self._registry.probe(
                model_id,
                policy=policy,
                frozen_only=self._frozen_registry,
            )
        except WorkbenchOcrError as error:
            self._complete_failed(task_id, error.code)
            return False
        except Exception as error:
            code = str(error)
            self._complete_failed(
                task_id,
                code if _stable_code(code) else "llm.workbench.ocr.operation_failed",
            )
            return False

        if descriptor.availability == "unavailable":
            reason_code = (
                descriptor.reason_code or "llm.workbench.ocr.model_unavailable"
            )
            if reason_code == _MODEL_PREPARING_CODE:
                if _now_ms() >= deadline_unix_ms:
                    self._complete_failed(task_id, _MODEL_PREPARATION_TIMED_OUT_CODE)
                    return False
                return True
            self._complete_failed(task_id, reason_code)
            return False
        if _now_ms() >= deadline_unix_ms:
            self._complete_failed(task_id, _MODEL_PREPARATION_TIMED_OUT_CODE)
            return False
        try:
            frozen = _freeze_local_execution(
                model_id=model_id,
                policy=policy,
                descriptor=descriptor,
            )
        except WorkbenchOcrError as error:
            self._complete_failed(task_id, error.code)
            return False

        with self._lock:
            record = self._tasks.get(task_id)
            if (
                record is None
                or record.state != "queued"
                or record.execution_kind != "local_ocr"
                or record.frozen_execution is not None
                or record.pending_policy != policy
                or record.preparation_deadline_unix_ms != deadline_unix_ms
                or self._stopping
            ):
                return False
            record.frozen_execution = frozen
            record.pending_policy = None
            record.preparation_deadline_unix_ms = None
            self._touch_and_persist_locked(record)
            self._wake.set()
        return False

    def _execute_task(self, task_id: str, cancellation: threading.Event) -> None:
        with self._lock:
            record = self._tasks.get(task_id)
            if record is None or record.state not in {"running", "cancelling"}:
                self._running_cancellations.pop(task_id, None)
                return
            input_path = self._input_path(record)
            frozen_execution = record.frozen_execution
            frozen_chat_route = record.frozen_chat_route
            is_chat_forward = record.execution_kind == "chat_forward"
        try:
            if record.execution_kind == "local_ocr":
                if frozen_execution is None:
                    raise WorkbenchOcrError(
                        "llm.workbench.ocr.task_state_invalid"
                    )
                request = OcrExecuteRequest(
                    request_id=record.request_id,
                    model_id=record.model_id,
                    input_path=str(input_path),
                    source_sha256=record.source_sha256,
                    expected_engine_version=frozen_execution.engine_version,
                    expected_model_revision=frozen_execution.model_revision,
                    model_digest_sha256=frozen_execution.model_digest_sha256,
                    dependency_digest_sha256=(
                        frozen_execution.dependency_digest_sha256
                    ),
                    policy_revision=frozen_execution.policy.policy_revision,
                    timeout_ms=frozen_execution.policy.timeout_ms,
                    max_input_bytes=frozen_execution.policy.max_input_bytes,
                    max_output_bytes=frozen_execution.policy.max_output_bytes,
                    max_rss_bytes=frozen_execution.policy.max_rss_bytes,
                    continuation_hint=record.continuation_hint,
                )
                result = self._registry.execute(
                    request.model_dump(mode="json"),
                    cancelled=cancellation,
                    frozen_only=self._frozen_registry,
                )
            else:
                if (
                    frozen_chat_route is None
                    or self._chat_forward_executor is None
                ):
                    raise WorkbenchOcrError(
                        "llm.workbench.ocr.chat_route_unavailable"
                    )
                result = self._chat_forward_executor(
                    {
                        "task_id": record.task_id,
                        "request_id": record.request_id,
                        "input_path": str(input_path),
                        "source_sha256": record.source_sha256,
                        "source_size_bytes": record.source_size_bytes,
                        "continuation_hint": record.continuation_hint,
                        "timeout_ms": record.chat_timeout_ms,
                        "route": frozen_chat_route.model_dump(mode="json"),
                    },
                    cancellation,
                )
                result = OcrExecutionResult.model_validate(result).model_dump(
                    mode="json",
                    exclude_none=True,
                )
            encoded = _canonical_bytes(result)
            if len(encoded) > MAX_RESULT_BYTES:
                raise WorkbenchOcrError("llm.workbench.ocr.worker_output_too_large")
        except WorkbenchOcrError as error:
            terminal_durable = self._complete_failed(task_id, error.code)
            if is_chat_forward and terminal_durable:
                self._complete_chat_forward_transport(task_id)
            return
        except Exception as error:
            code = str(error)
            terminal_durable = self._complete_failed(
                task_id,
                code
                if _stable_code(code)
                else "llm.workbench.ocr.operation_failed",
            )
            if is_chat_forward and terminal_durable:
                self._complete_chat_forward_transport(task_id)
            return

        terminal_durable = False
        with self._lock:
            record = self._tasks.get(task_id)
            if record is None:
                self._running_cancellations.pop(task_id, None)
                return
            if record.cancel_requested or self._stopping:
                self._complete_interrupted_locked(record)
                terminal_durable = record.state in _TERMINAL_STATES
            else:
                try:
                    result_path = self._result_path(task_id)
                    _atomic_write(
                        result_path,
                        encoded,
                        "llm.workbench.ocr.store_unavailable",
                    )
                    record.result_store_sha256 = _sha256(encoded)
                    record.state = "succeeded"
                    record.completed_at_unix_ms = _now_ms()
                    record.error_code = None
                    self._touch_and_persist_locked(record)
                except Exception:
                    _unlink_quietly(self._result_path(task_id))
                    record.result_store_sha256 = None
                    record.state = "failed"
                    record.completed_at_unix_ms = _now_ms()
                    record.error_code = "llm.workbench.ocr.store_unavailable"
                    self._touch_and_persist_locked(record)
                terminal_durable = True
            self._running_cancellations.pop(task_id, None)
            _unlink_quietly(self._input_path(record))
            self._wake.set()
        if is_chat_forward and terminal_durable:
            self._complete_chat_forward_transport(task_id)

    def _complete_failed(self, task_id: str, code: str) -> bool:
        with self._lock:
            record = self._tasks.get(task_id)
            if record is None:
                self._running_cancellations.pop(task_id, None)
                return False
            if self._stopping:
                self._complete_interrupted_locked(record)
                return record.state in _TERMINAL_STATES
            record.state = "cancelled" if record.cancel_requested else "failed"
            record.completed_at_unix_ms = _now_ms()
            record.error_code = (
                "llm.workbench.ocr.cancelled" if record.cancel_requested else code
            )
            record.result_store_sha256 = None
            record.pending_policy = None
            record.preparation_deadline_unix_ms = None
            self._touch_and_persist_locked(record)
            self._running_cancellations.pop(task_id, None)
            _unlink_quietly(self._input_path(record))
            self._wake.set()
            return True

    def _complete_chat_forward_transport(self, task_id: str) -> bool:
        completer = self._chat_forward_completer
        if completer is None:
            return False
        try:
            completer(task_id)
        except Exception:
            return False
        with self._lock:
            record = self._tasks.get(task_id)
            if record is None:
                return True
            if (
                record.execution_kind != "chat_forward"
                or record.state not in _TERMINAL_STATES
            ):
                return False
            if record.transport_released:
                return True
            record.transport_released = True
            self._touch_and_persist_locked(record)
            self._wake.set()
        return True

    def _complete_interrupted_locked(self, record: _OcrTaskRecord) -> None:
        self._running_cancellations.pop(record.task_id, None)
        if record.cancel_requested:
            record.state = "cancelled"
            record.completed_at_unix_ms = _now_ms()
            record.error_code = "llm.workbench.ocr.cancelled"
            record.pending_policy = None
            record.preparation_deadline_unix_ms = None
            _unlink_quietly(self._input_path(record))
        else:
            record.state = "queued"
            record.started_at_unix_ms = None
            record.completed_at_unix_ms = None
            record.cancel_requested = False
            record.error_code = None
        record.result_store_sha256 = None
        self._touch_and_persist_locked(record)

    def _load_policies_locked(self) -> dict[str, OcrExecutionPolicy]:
        return dict(self._load_policy_state_locked().policies)

    def _load_policy_state_locked(self) -> _PolicyState:
        if not self._policy_path.exists():
            policies = self._default_policies()
            self._persist_policies_locked(policies)
            return _PolicyState(
                policies=policies,
                default_engine_id=self._default_engine_id,
                settings_revision=self._settings_revision,
                enabled=self._enabled,
            )
        try:
            if self._policy_path.is_symlink() or self._policy_path.stat().st_size > 64 * 1024:
                raise OSError("invalid OCR policy file")
            raw = json.loads(self._policy_path.read_text(encoding="utf-8"))
            state = _PolicyState.model_validate(raw)
            raw_policies = raw.get("policies") if isinstance(raw, dict) else None
            if (
                isinstance(raw, dict)
                and (
                    raw.get("schema_version", 1) == 1
                    or (
                        isinstance(raw_policies, dict)
                        and _RETIRED_DEEPSEEK_CPU_MODEL_ID in raw_policies
                    )
                )
            ):
                _atomic_write(
                    self._policy_path,
                    _canonical_bytes(state.model_dump(mode="json")),
                    "llm.workbench.ocr.policy_store_unavailable",
                )
            return state
        except (OSError, ValueError, ValidationError) as error:
            raise WorkbenchOcrError("llm.workbench.ocr.policy_store_unavailable") from error

    def _load_and_recover_locked(self) -> dict[str, _OcrTaskRecord]:
        tasks: dict[str, _OcrTaskRecord] = {}
        for path in sorted(self._task_root.glob("*.json")):
            try:
                if path.is_symlink() or path.stat().st_size > MAX_TASK_STATE_BYTES:
                    raise OSError("invalid OCR task state file")
                record = _OcrTaskRecord.model_validate_json(
                    path.read_text(encoding="utf-8")
                )
                if record.task_id in tasks or self._task_path(record.task_id) != path:
                    raise ValueError("invalid OCR task state identity")
                changed = False
                if record.state not in _TERMINAL_STATES:
                    record.state = "failed"
                    record.completed_at_unix_ms = _now_ms()
                    record.error_code = (
                        "llm.workbench.ocr.interrupted_by_restart"
                    )
                    record.cancel_requested = False
                    record.pending_policy = None
                    record.preparation_deadline_unix_ms = None
                    changed = True
                if record.state == "succeeded":
                    result_path = self._result_path(record.task_id)
                    result_bytes = b""
                    if result_path.is_file() and not result_path.is_symlink():
                        with result_path.open("rb") as handle:
                            result_bytes = handle.read(MAX_RESULT_BYTES + 1)
                    if not result_bytes or (
                        len(result_bytes) > MAX_RESULT_BYTES
                        or _sha256(result_bytes) != record.result_store_sha256
                    ):
                        record.state = "failed"
                        record.result_store_sha256 = None
                        record.error_code = "llm.workbench.ocr.result_corrupt"
                        record.completed_at_unix_ms = _now_ms()
                        changed = True
                if record.state not in _TERMINAL_STATES:
                    input_path = self._input_path(record)
                    if (
                        not input_path.is_file()
                        or input_path.is_symlink()
                        or input_path.stat().st_size != record.source_size_bytes
                    ):
                        record.state = "failed"
                        record.completed_at_unix_ms = _now_ms()
                        record.error_code = "llm.workbench.ocr.managed_input_missing"
                        record.pending_policy = None
                        record.preparation_deadline_unix_ms = None
                        changed = True
                if changed:
                    record.revision += 1
                    record.updated_at_unix_ms = _now_ms()
                    self._persist_task_locked(record)
                if record.state in _TERMINAL_STATES:
                    _unlink_quietly(self._input_path(record))
                tasks[record.task_id] = record
            except (OSError, ValueError, ValidationError, WorkbenchOcrError):
                self._quarantine_state_file_locked(path)
        return tasks

    def _prune_locked(self) -> None:
        cutoff = _now_ms() - TERMINAL_RETENTION_DAYS * 86_400_000
        expired = sorted(
            (
                task
                for task in self._tasks.values()
                if task.state in _TERMINAL_STATES
                and task.transport_released
                and task.updated_at_unix_ms < cutoff
            ),
            key=lambda task: (task.updated_at_unix_ms, task.task_id),
        )
        for task in expired:
            _unlink_quietly(self._task_path(task.task_id))
            _unlink_quietly(self._input_path(task))
            _unlink_quietly(self._result_path(task.task_id))
            self._tasks.pop(task.task_id, None)

    def _remove_orphans_locked(self) -> None:
        input_names = {
            task.managed_input_name
            for task in self._tasks.values()
            if task.state not in _TERMINAL_STATES
        }
        result_names = {
            self._result_path(task.task_id).name
            for task in self._tasks.values()
            if task.state == "succeeded"
        }
        for path in self._input_root.iterdir():
            if path.name not in input_names:
                _unlink_quietly(path)
        for path in self._result_root.iterdir():
            if path.name not in result_names:
                _unlink_quietly(path)

    def _quarantine_state_file_locked(self, path: Path) -> None:
        target = path.with_name(f"{path.name}.corrupt.{_now_ms()}")
        suffix = 0
        while target.exists():
            suffix += 1
            target = path.with_name(f"{path.name}.corrupt.{_now_ms()}.{suffix}")
        try:
            os.replace(path, target)
        except OSError as error:
            raise WorkbenchOcrError("llm.workbench.ocr.store_unavailable") from error
        self._quarantined_state_files += 1

    def _persist_task_locked(self, record: _OcrTaskRecord) -> None:
        encoded = _canonical_bytes(record.model_dump(mode="json"))
        if len(encoded) > MAX_TASK_STATE_BYTES:
            raise WorkbenchOcrError("llm.workbench.ocr.task_state_too_large")
        _atomic_write(
            self._task_path(record.task_id),
            encoded,
            "llm.workbench.ocr.store_unavailable",
        )

    def _persist_policies_locked(
        self,
        policies: dict[str, OcrExecutionPolicy],
    ) -> None:
        state = _PolicyState(
            policies=policies,
            default_engine_id=self._default_engine_id,
            settings_revision=self._settings_revision,
            enabled=self._enabled,
        )
        _atomic_write(
            self._policy_path,
            _canonical_bytes(state.model_dump(mode="json")),
            "llm.workbench.ocr.policy_store_unavailable",
        )

    def _touch_and_persist_locked(self, record: _OcrTaskRecord) -> None:
        record.revision += 1
        record.updated_at_unix_ms = _now_ms()
        self._persist_task_locked(record)
        self._sync_snapshot_pins_locked()

    def _sync_snapshot_pins_locked(self) -> None:
        self._registry.update_snapshot_pins(
            set(self._preserved_snapshot_pins)
            | {
                (
                    task.model_id,
                    task.frozen_execution.model_digest_sha256,
                )
                for task in self._tasks.values()
                if task.state not in _TERMINAL_STATES
                and task.execution_kind == "local_ocr"
                and task.frozen_execution is not None
            }
        )

    def _task_locked(self, task_id: str) -> _OcrTaskRecord:
        record = self._tasks.get(task_id)
        if record is None:
            raise KeyError("llm.workbench.ocr.task_not_found")
        return record

    def _require_available_locked(self) -> None:
        if self._thread is None or not self._thread.is_alive() or self._stopping:
            if self._fatal_error is not None:
                raise WorkbenchOcrError(self._fatal_error)
            raise WorkbenchOcrError("llm.workbench.ocr.runtime_not_started")

    def _task_path(self, task_id: str) -> Path:
        return self._task_root / f"{_sha256(task_id.encode('utf-8'))}.json"

    def _input_path(self, record: _OcrTaskRecord) -> Path:
        path = (self._input_root / record.managed_input_name).resolve()
        if path.parent != self._input_root:
            raise WorkbenchOcrError("llm.workbench.ocr.managed_input_invalid")
        return path

    def _result_path(self, task_id: str) -> Path:
        return self._result_root / f"{_sha256(task_id.encode('utf-8'))}.json"

    @staticmethod
    def _default_policies() -> dict[str, OcrExecutionPolicy]:
        return {
            model_id: OcrExecutionPolicy(
                policy_revision=1,
                timeout_ms=120_000,
                max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
                max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
                max_rss_bytes=(
                    DEEPSEEK_DEFAULT_MAX_RSS_BYTES
                    if model_id == DEEPSEEK_OCR_MODEL_ID
                    else DEFAULT_MAX_RSS_BYTES
                ),
            )
            for model_id in (PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID)
        }

    @staticmethod
    def _snapshot(record: _OcrTaskRecord) -> dict[str, Any]:
        return {
            "protocol": OCR_PROTOCOL,
            "task_id": record.task_id,
            "request_id": record.request_id,
            "state": record.state,
            "revision": record.revision,
            "model_id": record.model_id,
            "source_sha256": record.source_sha256,
            "source_size_bytes": record.source_size_bytes,
            "execution_kind": record.execution_kind,
            "frozen_execution": (
                record.frozen_execution.model_dump(mode="json")
                if record.frozen_execution is not None
                else None
            ),
            "frozen_chat_route": (
                record.frozen_chat_route.model_dump(mode="json")
                if record.frozen_chat_route is not None
                else None
            ),
            "attempt_count": record.attempt_count,
            "created_at_unix_ms": record.created_at_unix_ms,
            "updated_at_unix_ms": record.updated_at_unix_ms,
            "started_at_unix_ms": record.started_at_unix_ms,
            "completed_at_unix_ms": record.completed_at_unix_ms,
            "cancel_requested": record.cancel_requested,
            "resources_released": record.transport_released,
            "error_code": record.error_code,
            "result_available": record.state == "succeeded",
        }


def _freeze_local_execution(
    *,
    model_id: str,
    policy: OcrExecutionPolicy,
    descriptor: OcrModelDescriptor,
) -> OcrFrozenExecution:
    if descriptor.model_id != model_id or descriptor.availability == "unavailable":
        raise WorkbenchOcrError("llm.workbench.ocr.model_snapshot_unavailable")
    if (
        descriptor.engine_version is None
        or descriptor.model_digest_sha256 is None
        or descriptor.dependency_digest_sha256 is None
    ):
        raise WorkbenchOcrError("llm.workbench.ocr.model_snapshot_unavailable")
    return OcrFrozenExecution(
        engine_version=descriptor.engine_version,
        model_revision=descriptor.model_revision,
        model_digest_sha256=descriptor.model_digest_sha256,
        dependency_digest_sha256=descriptor.dependency_digest_sha256,
        policy=policy,
    )


def _atomic_write(path: Path, data: bytes, error_code: str) -> None:
    temporary = path.with_name(
        f".{path.name}.{os.getpid()}.{threading.get_ident()}.tmp"
    )
    try:
        with temporary.open("wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except OSError as error:
        raise WorkbenchOcrError(error_code) from error
    finally:
        _unlink_quietly(temporary)


def _canonical_bytes(payload: Any) -> bytes:
    return json.dumps(
        payload,
        ensure_ascii=False,
        allow_nan=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")


def _safe_suffix(value: str) -> str:
    suffix = value.lower()
    if (
        not suffix
        or len(suffix) > 10
        or not suffix.isascii()
        or any(character not in ".abcdefghijklmnopqrstuvwxyz0123456789" for character in suffix)
    ):
        return ".bin"
    return suffix


def _stable_code(value: str) -> bool:
    return (
        1 <= len(value) <= 128
        and value.count(".") >= 1
        and all(
            part
            and all(character.isalnum() or character == "_" for character in part)
            for part in value.split(".")
        )
    )


def _sha256(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def _now_ms() -> int:
    return max(1, int(time.time() * 1_000))


def _unlink_quietly(path: Path) -> None:
    try:
        path.unlink(missing_ok=True)
    except OSError:
        pass


__all__ = [
    "OcrPolicyUpdateRequest",
    "OcrTaskCancelRequest",
    "OcrTaskListRequest",
    "OcrTaskReference",
    "OcrTaskStartRequest",
    "WorkbenchOcrTaskManager",
]
