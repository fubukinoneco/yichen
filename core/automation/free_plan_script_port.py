"""Narrow execution port for one frozen free-plan capability call.

The scheduler owns occurrence durability and the capability executor owns
execution receipts, timeouts, and uncertain effects. This port intentionally
does neither job again: it validates the frozen call, checks any explicit
permission requirements, and forwards to the installed capability owner. That
owner reauthorizes the actual target action through current governance.
"""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass
from enum import StrEnum
from typing import Any, Protocol


_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")


class FreePlanScriptExecutionStatus(StrEnum):
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    EFFECT_UNKNOWN = "effect_unknown"
    BLOCKED = "blocked"


class CurrentBeichenAutomationAuthorizer(Protocol):
    """Reads current Beichen authority immediately before execution."""

    def authorize(self, required_hard_permissions: frozenset[str]) -> bool: ...


class FreePlanScriptRunner(Protocol):
    def run(self, request: "FreePlanScriptRequest") -> "FreePlanScriptRunnerOutcome": ...

    def reconcile(
        self,
        request: "FreePlanScriptRequest",
    ) -> "FreePlanScriptRunnerOutcome | None": ...


@dataclass(frozen=True, slots=True)
class FreePlanScriptRequest:
    """Immutable identity and exact capability call for one occurrence."""

    schedule_id: str
    schedule_revision: int
    occurrence_key: str
    script_content: str | bytes
    script_sha256: str
    required_hard_permissions: frozenset[str] = frozenset()
    timeout_seconds: float = 30.0
    scheduled_for: Any = None
    execution: Any = None
    missed_scheduled_for: tuple[Any, ...] = ()
    make_up_instructions: str | None = None
    goal: str = ""

    def __post_init__(self) -> None:
        if not isinstance(self.schedule_id, str) or not self.schedule_id.strip():
            raise ValueError("schedule_id cannot be blank")
        if isinstance(self.schedule_revision, bool) or self.schedule_revision < 0:
            raise ValueError("schedule_revision cannot be negative")
        if not isinstance(self.occurrence_key, str) or not self.occurrence_key.strip():
            raise ValueError("occurrence_key cannot be blank")
        if not isinstance(self.script_content, (str, bytes)) or not self.script_content:
            raise ValueError("script_content cannot be empty")
        if not isinstance(self.script_sha256, str):
            raise TypeError("script_sha256 must be a string")
        if isinstance(self.required_hard_permissions, (str, bytes)):
            raise TypeError("required_hard_permissions must be a collection")
        permissions = frozenset(str(item) for item in self.required_hard_permissions)
        if any(not item.strip() for item in permissions):
            raise ValueError("required_hard_permissions cannot contain blanks")
        object.__setattr__(self, "required_hard_permissions", permissions)

    @property
    def operation_id(self) -> str:
        return free_plan_script_operation_id(self)

    @property
    def frozen_call(self) -> dict[str, Any]:
        return decode_frozen_capability_call(self.script_content)


@dataclass(frozen=True, slots=True)
class FreePlanScriptRunnerOutcome:
    status: FreePlanScriptExecutionStatus
    reason_code: str
    message: str
    output: Any = None
    receipt: dict[str, Any] | None = None


@dataclass(frozen=True, slots=True)
class FreePlanScriptExecutionResult:
    operation_id: str
    status: FreePlanScriptExecutionStatus
    reason_code: str
    message: str
    output: Any = None
    receipt: dict[str, Any] | None = None


class FreePlanScriptRuntimeUnavailable(RuntimeError):
    code = "free_plan_script_runtime_unavailable"

    def __init__(self) -> None:
        super().__init__(self.code)


class UnavailableFreePlanScriptRunner:
    """Fail-closed placeholder used until the capability runner is composed."""

    def run(self, request: FreePlanScriptRequest) -> FreePlanScriptRunnerOutcome:
        del request
        raise FreePlanScriptRuntimeUnavailable()

    def reconcile(
        self,
        request: FreePlanScriptRequest,
    ) -> FreePlanScriptRunnerOutcome | None:
        del request
        raise FreePlanScriptRuntimeUnavailable()


class InMemoryFreePlanScriptReceiptStore:
    """Deprecated composition shim; occurrence receipts now belong to SQLite."""


class FreePlanScriptPort:
    """Validate and forward one exact, immutable capability call."""

    def __init__(
        self,
        *,
        runner: FreePlanScriptRunner,
        authorizer: CurrentBeichenAutomationAuthorizer,
        receipt_store: Any = None,
    ) -> None:
        del receipt_store
        self._runner = runner
        self._authorizer = authorizer

    def execute(
        self,
        request: FreePlanScriptRequest,
        cancellation_check: Any = None,
    ) -> FreePlanScriptExecutionResult:
        operation_id = request.operation_id
        validation_error = _validate_request(request)
        if validation_error is not None:
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.BLOCKED,
                validation_error,
                "The frozen capability call failed binding validation.",
            )
        if cancellation_check is not None and cancellation_check():
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.BLOCKED,
                "free_plan_cancelled_before_start",
                "The free-plan capability call was cancelled before it started.",
            )
        try:
            authorized = self._authorizer.authorize(request.required_hard_permissions)
        except Exception:
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.BLOCKED,
                "free_plan_authorization_unavailable",
                "Current Beichen automation authority could not be checked.",
            )
        if authorized is not True:
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.BLOCKED,
                "free_plan_authorization_denied",
                "Current Beichen automation authority does not allow this call.",
            )
        try:
            outcome = self._runner.run(request)
        except FreePlanScriptRuntimeUnavailable as exc:
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.FAILED,
                exc.code,
                "The free-plan capability runtime is unavailable.",
            )
        except Exception as exc:
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.FAILED,
                "free_plan_capability_runner_failed",
                f"The capability runner failed: {type(exc).__name__}.",
            )
        if not isinstance(outcome, FreePlanScriptRunnerOutcome):
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.FAILED,
                "free_plan_capability_runner_result_invalid",
                "The capability runner returned an invalid result.",
            )
        return FreePlanScriptExecutionResult(
            operation_id=operation_id,
            status=outcome.status,
            reason_code=outcome.reason_code,
            message=outcome.message,
            output=outcome.output,
            receipt=outcome.receipt,
        )

    def reconcile(
        self,
        request: FreePlanScriptRequest,
    ) -> FreePlanScriptExecutionResult:
        """Read a previously-started effect without authorizing a new one."""

        operation_id = request.operation_id
        validation_error = _validate_request(request)
        if validation_error is not None:
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.EFFECT_UNKNOWN,
                "free_plan_reconciliation_binding_invalid",
                "The started free-plan execution can no longer be reconciled safely.",
            )
        try:
            outcome = self._runner.reconcile(request)
        except Exception:
            outcome = None
        if outcome is None:
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.EFFECT_UNKNOWN,
                "free_plan_reconciliation_evidence_missing",
                "No durable execution result exists for the started free-plan call.",
            )
        if not isinstance(outcome, FreePlanScriptRunnerOutcome):
            return _result(
                operation_id,
                FreePlanScriptExecutionStatus.EFFECT_UNKNOWN,
                "free_plan_reconciliation_result_invalid",
                "The stored free-plan execution result could not be reconciled.",
            )
        return FreePlanScriptExecutionResult(
            operation_id=operation_id,
            status=outcome.status,
            reason_code=outcome.reason_code,
            message=outcome.message,
            output=outcome.output,
            receipt=outcome.receipt,
        )


def canonical_frozen_capability_call(
    capability_id: str,
    arguments: dict[str, Any],
) -> str:
    """Return the only script format accepted by free automation plans."""

    return json.dumps(
        {"capability_id": capability_id, "arguments": arguments},
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )


def decode_frozen_capability_call(script_content: str | bytes) -> dict[str, Any]:
    try:
        text = (
            script_content.decode("utf-8")
            if isinstance(script_content, bytes)
            else script_content
        )
        value = json.loads(text)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError("free_plan_capability_call_invalid") from exc
    if not isinstance(value, dict) or set(value) != {"capability_id", "arguments"}:
        raise ValueError("free_plan_capability_call_invalid")
    capability_id = value.get("capability_id")
    arguments = value.get("arguments")
    if not isinstance(capability_id, str) or not capability_id.strip():
        raise ValueError("free_plan_capability_call_invalid")
    if not isinstance(arguments, dict):
        raise ValueError("free_plan_capability_call_invalid")
    if text != canonical_frozen_capability_call(capability_id, arguments):
        raise ValueError("free_plan_capability_call_not_canonical")
    return {"capability_id": capability_id, "arguments": arguments}


def canonical_script_sha256(script_content: str | bytes) -> str:
    payload = (
        script_content.encode("utf-8")
        if isinstance(script_content, str)
        else bytes(script_content)
    )
    return hashlib.sha256(payload).hexdigest()


def free_plan_script_operation_id(request: FreePlanScriptRequest) -> str:
    identity = json.dumps(
        {
            "occurrence_key": request.occurrence_key,
            "schedule_id": request.schedule_id,
            "schedule_revision": request.schedule_revision,
            "script_sha256": request.script_sha256,
        },
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return f"freeplan_{hashlib.sha256(identity).hexdigest()[:32]}"


def _validate_request(request: FreePlanScriptRequest) -> str | None:
    if not _SHA256_RE.fullmatch(request.script_sha256):
        return "free_plan_script_hash_invalid"
    if canonical_script_sha256(request.script_content) != request.script_sha256:
        return "free_plan_script_hash_mismatch"
    try:
        decode_frozen_capability_call(request.script_content)
    except ValueError as exc:
        return str(exc)
    return None


def _result(
    operation_id: str,
    status: FreePlanScriptExecutionStatus,
    reason_code: str,
    message: str,
) -> FreePlanScriptExecutionResult:
    return FreePlanScriptExecutionResult(
        operation_id=operation_id,
        status=status,
        reason_code=reason_code,
        message=message,
    )
