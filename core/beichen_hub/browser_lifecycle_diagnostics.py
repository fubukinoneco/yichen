from __future__ import annotations

import re
from collections.abc import Mapping, Sequence
from typing import Any

from core.beichen_hub.contracts import TraceCategory, TraceRecord


_BROWSER_OPERATIONS = {
    "browser.service.browser_acquire": "acquire",
    "browser.service.browser_release": "release",
}
_BROWSER_SERVICE_DISPOSITIONS = {
    "authentication_required",
    "access_challenge",
    "automation_prohibited",
    "backend_unavailable",
    "cancelled",
    "failed",
    "lease_expired",
    "network_policy_denied",
    "financial_policy_denied",
    "recipe_not_configured",
    "outcome_unknown",
    "site_policy_denied",
    "stale_generation",
    "succeeded",
    "timed_out",
    "user_authorization_required",
}
_CLEANUP_DISPOSITIONS = {"released", "already_released", "outcome_unknown"}
_EXECUTION_ID = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}")
_SAFE_REF = re.compile(r"[A-Za-z0-9@._-]{1,192}")
_MAX_SAFE_GENERATION = 9_007_199_254_740_991
_BROWSER_SERVICE_SCHEMA_VERSION = 2
_MISSING = object()


def browser_lifecycle_projection(
    tool_records: Sequence[TraceRecord],
    attempt_ordinals: Mapping[str, int],
) -> list[dict[str, object]]:
    """Project bounded browser acquire/release facts without exposing lease values."""

    attempts: dict[str, dict[str, Any]] = {}
    for record in tool_records:
        payload = record.payload if isinstance(record.payload, dict) else {}
        execution_id = payload.get("execution_id")
        if not (
            isinstance(execution_id, str)
            and _EXECUTION_ID.fullmatch(execution_id)
            and execution_id in attempt_ordinals
        ):
            continue
        attempt = attempts.setdefault(
            execution_id,
            {"operation": None, "tool_id": None, "request": None, "result": None},
        )
        if record.category == TraceCategory.TOOL_CALL:
            request = _browser_request(payload)
            if request is None:
                continue
            operation, tool_id, arguments = request
            if attempt["operation"] not in {None, operation}:
                attempt["operation"] = "invalid"
                attempt["request"] = None
                continue
            attempt["operation"] = operation
            attempt["tool_id"] = tool_id
            attempt["request"] = arguments
        elif record.category == TraceCategory.TOOL_RESULT:
            attempt["result"] = payload

    observed_acquires: dict[str, tuple[str, int]] = {}
    projected: list[dict[str, object]] = []
    ordered = sorted(
        attempts.items(), key=lambda item: attempt_ordinals[item[0]]
    )
    for execution_id, attempt in ordered:
        operation = attempt["operation"]
        if operation not in {"acquire", "release"}:
            continue
        request = attempt["request"]
        if not isinstance(request, dict):
            continue
        entry = _empty_entry(attempt_ordinals[execution_id], operation, request)
        request_lease = _request_lease(request) if operation == "release" else None
        if operation == "release" and request_lease is not None:
            prior = observed_acquires.get(request_lease[0])
            entry["same_observed_acquire"] = (
                prior == request_lease if prior is not None else None
            )
        successful_data = _successful_browser_data(
            attempt["result"], str(attempt["tool_id"])
        )
        if successful_data is not None:
            if operation == "acquire":
                acquired = _project_acquire(successful_data, entry)
                if acquired is not None:
                    observed_acquires[acquired[0]] = acquired
            else:
                _project_release(successful_data, request_lease, entry)
        projected.append(entry)
    return projected[-32:]


def _browser_request(
    payload: Mapping[str, object],
) -> tuple[str, str, dict[str, Any]] | None:
    if payload.get("llm_name") != "yichen_invoke_tool":
        return None
    wrapped = payload.get("arguments")
    call = wrapped.get("call") if isinstance(wrapped, dict) else None
    tool_id = call.get("tool_id") if isinstance(call, dict) else None
    arguments = call.get("arguments") if isinstance(call, dict) else None
    operation = _BROWSER_OPERATIONS.get(tool_id) if isinstance(tool_id, str) else None
    if operation is None or not isinstance(arguments, dict):
        return None
    return operation, tool_id, arguments


def _empty_entry(
    attempt_ordinal: int,
    operation: str,
    request: Mapping[str, object],
) -> dict[str, object]:
    if operation == "acquire":
        lease_type = "not_applicable"
        generation_type = "not_applicable"
        returned_generation_type = "missing"
    else:
        lease = request.get("lease", _MISSING)
        lease_type = _json_type(lease)
        generation = lease.get("generation", _MISSING) if isinstance(lease, dict) else _MISSING
        generation_type = _json_type(generation)
        returned_generation_type = "not_applicable"
    return {
        "attempt_ordinal": attempt_ordinal,
        "operation": operation,
        "request_lease_type": lease_type,
        "request_generation_type": generation_type,
        "returned_generation_type": returned_generation_type,
        "same_observed_acquire": None,
        "service_disposition": None,
        "cleanup_disposition": None,
        "cleanup_matches_request": None,
    }


def _successful_browser_data(
    result: object,
    expected_tool_id: str,
) -> dict[str, Any] | None:
    if not (
        isinstance(result, dict)
        and result.get("status") == "succeeded"
        and result.get("llm_name") == "yichen_invoke_tool"
    ):
        return None
    gateway = result.get("output")
    if not (
        isinstance(gateway, dict)
        and gateway.get("status") == "succeeded"
        and gateway.get("tool_id") == expected_tool_id
    ):
        return None
    command = gateway.get("output")
    outcome = command.get("outcome") if isinstance(command, dict) else None
    data = outcome.get("data") if isinstance(outcome, dict) else None
    if not (
        isinstance(outcome, dict)
        and outcome.get("status") == "succeeded"
        and isinstance(data, dict)
    ):
        return None
    return data


def _project_acquire(
    data: Mapping[str, object],
    entry: dict[str, object],
) -> tuple[str, int] | None:
    disposition = _service_disposition(data)
    snapshot = data.get("lease", _MISSING)
    lease = snapshot.get("lease") if isinstance(snapshot, dict) else None
    generation = lease.get("generation", _MISSING) if isinstance(lease, dict) else _MISSING
    entry["returned_generation_type"] = _json_type(generation)
    acquired = _valid_acquire_snapshot(snapshot)
    if disposition == "succeeded":
        if acquired is None:
            return None
        entry["service_disposition"] = disposition
        return acquired
    if snapshot is _MISSING or snapshot is None:
        entry["service_disposition"] = disposition
    return None


def _project_release(
    data: Mapping[str, object],
    request_lease: tuple[str, int] | None,
    entry: dict[str, object],
) -> None:
    disposition = _service_disposition(data)
    cleanup = data.get("cleanup", _MISSING)
    if isinstance(cleanup, dict):
        cleanup_disposition = cleanup.get("disposition")
        cleanup_lease = _valid_cleanup(cleanup)
        if (
            isinstance(cleanup_disposition, str)
            and cleanup_disposition in _CLEANUP_DISPOSITIONS
        ):
            entry["cleanup_disposition"] = cleanup_disposition
        if request_lease is not None and cleanup_lease is not None:
            entry["cleanup_matches_request"] = cleanup_lease == request_lease
        consistent = entry["cleanup_matches_request"] is True and (
            (
                disposition == "succeeded"
                and cleanup_disposition in {"released", "already_released"}
            )
            or (
                disposition == "outcome_unknown"
                and cleanup_disposition == "outcome_unknown"
            )
        )
        if consistent:
            entry["service_disposition"] = disposition
        return
    if (cleanup is _MISSING or cleanup is None) and request_lease is not None:
        if disposition not in {"succeeded", "outcome_unknown"}:
            entry["service_disposition"] = disposition


def _service_disposition(data: Mapping[str, object]) -> str | None:
    context = data.get("context")
    if not isinstance(context, dict):
        return None
    disposition = context.get("disposition")
    outcome_known = context.get("outcome_known")
    receipt_ref = context.get("receipt_ref")
    if not (
        context.get("schema_version") == _BROWSER_SERVICE_SCHEMA_VERSION
        and isinstance(disposition, str)
        and disposition in _BROWSER_SERVICE_DISPOSITIONS
        and type(outcome_known) is bool
        and outcome_known == (disposition != "outcome_unknown")
        and _valid_ref(receipt_ref)
    ):
        return None
    return str(disposition)


def _request_lease(request: Mapping[str, object]) -> tuple[str, int] | None:
    return _valid_lease(request.get("lease"))


def _valid_lease(value: object) -> tuple[str, int] | None:
    if not isinstance(value, dict) or set(value) != {"lease_ref", "generation"}:
        return None
    lease_ref = value.get("lease_ref")
    generation = value.get("generation")
    if not _valid_ref(lease_ref) or not _valid_generation(generation):
        return None
    return str(lease_ref), int(generation)


def _valid_acquire_snapshot(value: object) -> tuple[str, int] | None:
    if not (
        isinstance(value, dict)
        and set(value) == {"lease", "pages", "expires_at_unix_ms"}
        and isinstance(value.get("pages"), list)
        and _valid_generation(value.get("expires_at_unix_ms"))
    ):
        return None
    return _valid_lease(value.get("lease"))


def _valid_cleanup(value: object) -> tuple[str, int] | None:
    if not (
        isinstance(value, dict)
        and set(value)
        == {"lease", "disposition", "closed_pages", "completed_at_unix_ms"}
        and isinstance(value.get("disposition"), str)
        and value.get("disposition") in _CLEANUP_DISPOSITIONS
        and isinstance(value.get("closed_pages"), list)
        and _valid_generation(value.get("completed_at_unix_ms"))
    ):
        return None
    return _valid_lease(value.get("lease"))


def _valid_ref(value: object) -> bool:
    return (
        isinstance(value, str)
        and _SAFE_REF.fullmatch(value) is not None
        and not value.startswith(".")
        and not value.endswith(".")
        and ".." not in value
    )


def _valid_generation(value: object) -> bool:
    return type(value) is int and 1 <= value <= _MAX_SAFE_GENERATION


def _json_type(value: object) -> str:
    if value is _MISSING:
        return "missing"
    if value is None:
        return "null"
    if type(value) is bool:
        return "boolean"
    if type(value) is int:
        return "integer"
    if type(value) is float:
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    return "missing"
