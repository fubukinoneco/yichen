"""Shareable operational metadata, not a scrubbed copy of the private trace."""

from __future__ import annotations

import hashlib
import hmac
import re
import secrets
from typing import Any

from .system_event_vocabulary import (
    CORE_STAGES, PUBLIC_COMPONENTS, PUBLIC_EVENT_NAMES, PUBLIC_METADATA_VALUES, PUBLIC_TOOLS,
    PUBLIC_BUDGET_REASON_CODES,
)
from .tool_failure_diagnostics import filter_failure_metadata

_CORRELATION_IDS = {key: re.compile(prefix + r"[0-9a-f]{32}") for key, prefix in {
    "run_id": "run_", "event_id": "evt_", "invocation_id": "inv_", "tool_call_id": "call_",
    "task_id": "", "trace_id": r"(?:run_)?", "request_id": "", "response_id": "resp_",
    "execution_id": "exec_", "trace_record_id": "trc_", "snapshot_id": "snap_",
    "schedule_id": "sched_", "gateway_request_id": "gateway-",
    "source_run_id": "run_", "target_run_id": "run_",
    "source_invocation_id": "inv_", "target_event_id": "evt_",
}.items()}
_PRIVATE_IDENTIFIERS = frozenset({
    "parent_request_id", "job_id", "step_id", "node_id", "period_key", "scope",
    "origin_module", "origin_function", "diagnostic_stack_fingerprint",
    "logical_work_thread_id",
})
_COUNTER_FIELDS = frozenset({
    "elapsed_ms", "duration_ms", "input_bytes", "output_bytes", "count", "attempt",
    "sequence", "generation", "revision", "queue_depth", "queue_ms", "text_chars", "row_count", "changed_count",
    "result_count", "source_count", "item_count", "item_index", "message_count", "tool_count",
    "result_bytes", "origin_line", "os_error", "work_mode_id", "runtime_generation",
    "active_workers", "worker_limit", "consecutive_failures", "deleted_count",
    "capability_catalog_generation", "sequence_protocol_catalog_generation",
    "timed_out", "feedback_submitted", "feedback_pending", "feedback_failed", "feedback_skipped",
    "post_ack_release_checked", "post_ack_release_released", "post_ack_release_pending", "post_ack_release_failed",
    "estimated_request_tokens", "input_budget_tokens", "input_limit_tokens", "remaining_input_tokens",
    "reserved_output_tokens", "tool_schema_tokens", "tool_call_count", "tool_call_limit",
    "remaining_tool_calls", "logical_work_thread_generation",
    "repeated_windows", "window_limit", "account_revision",
})
_FLAG_FIELDS = frozenset({
    "sources_exhausted", "finish_sealed", "business_committed", "ledger_cleanup",
    "stream", "retry", "retryable", "has_pending_interaction", "was_running",
})
_HEALTH_MODULES = frozenset({
    "module01_runtime_evidence", "xingshi_graph", "runtime_state", "llm_gateway", "capability_registry",
    "scheduler", "response_delivery", "onebot_reverse_websocket",
})


def _number(value: Any) -> int | float | None:
    if type(value) in {int, float} and 0 <= value <= 2**53 - 1:
        return value
    return None


def _milliseconds(value: Any) -> int | None:
    seconds = _number(value)
    return round(seconds * 1000) if seconds is not None and seconds <= 2**43 else None


def _object(value: Any) -> dict[str, Any]:
    return value if type(value) is dict else {}


def _usage(value: Any) -> dict[str, int]:
    raw = _object(value)
    result = {key: raw[key] for key in ("input_tokens", "output_tokens", "total_tokens")
              if type(raw.get(key)) is int and _number(raw[key]) is not None}
    provider = _object(raw.get("provider_usage"))
    cached = (
        _object(provider.get("input_tokens_details")).get("cached_tokens"),
        _object(provider.get("prompt_tokens_details")).get("cached_tokens"),
        provider.get("prompt_cache_hit_tokens"),
    )
    reasoning = (
        _object(provider.get("output_tokens_details")).get("reasoning_tokens"),
        _object(provider.get("completion_tokens_details")).get("reasoning_tokens"),
    )
    for field, candidates in (("cached_input_tokens", cached), ("reasoning_output_tokens", reasoning)):
        for number in candidates:
            if type(number) is int and _number(number) is not None:
                result[field] = number
                break
    return result


class DiagnosticProjection:
    def __init__(self) -> None:
        # Equality is useful during one process run; do not export raw hashes
        # of user values or persistent secrets that enable offline guessing.
        self._key = secrets.token_bytes(32)

    def _ref(self, kind: str, value: Any) -> str | None:
        if type(value) is not str or not value or len(value) > 1024:
            return None
        digest = hmac.new(self._key, f"{kind}\0{value}".encode("utf-8", errors="surrogatepass"),
                          hashlib.sha256).hexdigest()[:24]
        return f"{kind}:{digest}"

    def _tool(self, value: Any) -> str | None:
        if type(value) is str and value in PUBLIC_TOOLS:
            return value
        return self._ref("tool", value)

    def _label_field(self, result: dict[str, Any], key: str, value: Any) -> None:
        if type(value) is str and value in PUBLIC_METADATA_VALUES[key]:
            result[key] = value
        elif (ref := self._ref(key, value)) is not None:
            result[f"{key}_ref"] = ref

    def event_identity(self, name: str, source_component: str) -> dict[str, str]:
        identity = {"name": "system_events.unclassified", "source_component": "beichen.unknown_component"}
        if type(name) is str and name in PUBLIC_EVENT_NAMES:
            identity["name"] = name
        elif (ref := self._ref("event", name)) is not None:
            identity["event_name_ref"] = ref
        if type(source_component) is str and source_component in PUBLIC_COMPONENTS:
            identity["source_component"] = source_component
        elif (ref := self._ref("component", source_component)) is not None:
            identity["source_component_ref"] = ref
        return identity

    def metadata(self, payload: Any) -> dict[str, Any]:
        raw = _object(payload)
        result = {}
        for key, pattern in _CORRELATION_IDS.items():
            value = raw.get(key)
            if type(value) is str and pattern.fullmatch(value):
                result[key] = value
        for key in PUBLIC_METADATA_VALUES:
            self._label_field(result, key, raw.get(key))
        for key in _PRIVATE_IDENTIFIERS:
            if (ref := self._ref(key, raw.get(key))) is not None:
                result[f"{key}_ref"] = ref
        for key in _COUNTER_FIELDS:
            if (value := _number(raw.get(key))) is not None:
                result[key] = value
        for key in _FLAG_FIELDS:
            if type(value := raw.get(key)) is bool:
                result[key] = value
        for key in ("llm_name", "capability_id", "definition_target", "tool_id"):
            if (value := self._tool(raw.get(key))) is not None:
                result[key] = value
        if (value := self._ref("arguments", raw.get("arguments_hash"))) is not None:
            result["arguments_ref"] = value
        result.update(filter_failure_metadata(raw))
        if type(reasons := raw.get("reason_codes")) is list:
            result["reason_codes"] = list(dict.fromkeys(
                item for item in reasons[:16]
                if type(item) is str and item in PUBLIC_BUDGET_REASON_CODES
            ))
        return result

    def route(self, raw: Any) -> dict[str, str]:
        route = _object(raw)
        return {f"{kind}_ref": value for kind in ("channel", "model")
                if (value := self._ref(kind, route.get(f"{kind}_id"))) is not None}

    def trace_detail(self, name: str, payload: Any) -> dict[str, Any]:
        raw = _object(payload)
        result = self.metadata(raw)
        if name.startswith("llm."):
            result.update(self.route(raw.get("route")))
        if name == "module_health.heartbeat" and isinstance(raw.get("modules"), list):
            modules = raw["modules"]
            unhealthy = []
            repairs = 0
            for entry in modules[:32]:
                module = _object(entry)
                repaired = isinstance(module.get("repair_result"), dict)
                repairs += int(repaired)
                if module.get("healthy") is True:
                    continue
                module_id = module.get("module_id")
                safe_id = module_id if type(module_id) is str and module_id in _HEALTH_MODULES else self._ref("module", module_id)
                summary = {"module": safe_id}
                self._label_field(summary, "status", module.get("status"))
                self._label_field(summary, "exception_type", module.get("error"))
                unhealthy.append(summary)
            result["unhealthy_modules"] = unhealthy
            result["repair_count"] = repairs
            if len(modules) > 32:
                result["modules_truncated"] = True
        elif name == "llm.request.submitting":
            tools = raw.get("tool_names")
            if isinstance(tools, list):
                # Keep the request count even when the name list is shortened.
                result["tool_names"] = [name for item in tools[:64]
                                        if (name := self._tool(item)) is not None]
                result["tool_names_truncated"] = len(result["tool_names"]) < len(tools)
        elif name in {"llm.task.completed", "llm.task.failed"}:
            usage = _usage(raw.get("usage"))
            result["usage"] = usage or None
            timing = _object(raw.get("timing"))
            for field, key in (("queue_ms", "queue_seconds"), ("total_ms", "total_seconds")):
                if (value := _milliseconds(timing.get(key))) is not None:
                    result[field] = value
            error = _object(raw.get("error"))
            self._label_field(result, "error_code", error.get("code"))
            if type(value := error.get("retryable")) is bool:
                result["retryable"] = value
        return result

    def core_detail(self, payload: dict[str, Any]) -> tuple[str, str, dict[str, Any]] | None:
        raw_stage = payload.get("stage")
        stage = CORE_STAGES.get(raw_stage) if type(raw_stage) is str else None
        if stage is None:
            return None
        raw = _object(payload.get("details"))
        detail = self.metadata({**raw, **{key: payload.get(key) for key in (
            "task_id", "request_id", "trace_id", "operation", "generation",
        )}})
        if detail.get("trace_id", "").startswith("run_"):
            detail["run_id"] = detail["trace_id"]
        detail.update(self.route(payload))
        provider = raw.get("provider_id")
        if type(provider) is str and provider in {"openai", "deepseek", "qwen", "glm", "ollama"}:
            detail["provider"] = provider
        if (value := self._ref("provider-model", raw.get("provider_model"))) is not None:
            detail["provider_model_ref"] = value
        if (value := _milliseconds(raw.get("retry_delay_seconds"))) is not None:
            detail["retry_delay_ms"] = value
        error = _object(raw.get("error"))
        self._label_field(detail, "error_code", error.get("code"))
        severity = "error" if stage.endswith(("failed", "rejected")) else "info"
        return f"llm.core.{stage}", severity, detail
