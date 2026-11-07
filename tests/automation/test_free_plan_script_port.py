from __future__ import annotations

from typing import Any

from core.automation.free_plan_script_port import (
    FreePlanScriptExecutionStatus,
    FreePlanScriptPort,
    FreePlanScriptRequest,
    FreePlanScriptRunnerOutcome,
    canonical_frozen_capability_call,
    canonical_script_sha256,
)


class Authorizer:
    def __init__(self, allowed: bool = True) -> None:
        self.allowed = allowed
        self.calls: list[frozenset[str]] = []

    def authorize(self, permissions: frozenset[str]) -> bool:
        self.calls.append(permissions)
        return self.allowed


class Runner:
    def __init__(self) -> None:
        self.calls: list[FreePlanScriptRequest] = []
        self.reconcile_calls: list[FreePlanScriptRequest] = []

    def run(self, request: FreePlanScriptRequest) -> FreePlanScriptRunnerOutcome:
        self.calls.append(request)
        return FreePlanScriptRunnerOutcome(
            status=FreePlanScriptExecutionStatus.SUCCEEDED,
            reason_code="ok",
            message="done",
            output={"ok": True},
        )

    def reconcile(
        self,
        request: FreePlanScriptRequest,
    ) -> FreePlanScriptRunnerOutcome:
        self.reconcile_calls.append(request)
        return FreePlanScriptRunnerOutcome(
            status=FreePlanScriptExecutionStatus.SUCCEEDED,
            reason_code="reconciled",
            message="stored result",
            output={"ok": True},
        )


def request(**updates: Any) -> FreePlanScriptRequest:
    content = canonical_frozen_capability_call("test.echo", {"value": 1})
    values = {
        "schedule_id": "plan-1",
        "schedule_revision": 2,
        "occurrence_key": "2026-08-28T10:00:00+08:00",
        "script_content": content,
        "script_sha256": canonical_script_sha256(content),
        "required_hard_permissions": frozenset({"automation.manage"}),
    }
    values.update(updates)
    return FreePlanScriptRequest(**values)


def test_port_checks_hash_and_current_authority_before_runner() -> None:
    runner = Runner()
    authorizer = Authorizer()
    port = FreePlanScriptPort(runner=runner, authorizer=authorizer)

    invalid = port.execute(request(script_sha256="0" * 64))
    assert invalid.status == FreePlanScriptExecutionStatus.BLOCKED
    assert invalid.reason_code == "free_plan_script_hash_mismatch"
    assert authorizer.calls == []

    authorizer.allowed = False
    denied = port.execute(request())
    assert denied.reason_code == "free_plan_authorization_denied"
    assert runner.calls == []

    authorizer.allowed = True
    succeeded = port.execute(request())
    assert succeeded.status == FreePlanScriptExecutionStatus.SUCCEEDED
    assert succeeded.output == {"ok": True}
    assert len(runner.calls) == 1


def test_frozen_call_must_use_exact_canonical_shape() -> None:
    runner = Runner()
    port = FreePlanScriptPort(runner=runner, authorizer=Authorizer())
    noncanonical = '{"capability_id": "test.echo", "arguments": {"value": 1}}'

    result = port.execute(
        request(
            script_content=noncanonical,
            script_sha256=canonical_script_sha256(noncanonical),
        )
    )

    assert result.status == FreePlanScriptExecutionStatus.BLOCKED
    assert result.reason_code == "free_plan_capability_call_not_canonical"
    assert runner.calls == []


def test_reconciliation_reads_prior_fact_without_current_authority() -> None:
    runner = Runner()
    authorizer = Authorizer(allowed=False)
    port = FreePlanScriptPort(runner=runner, authorizer=authorizer)

    result = port.reconcile(request())

    assert result.status == FreePlanScriptExecutionStatus.SUCCEEDED
    assert result.reason_code == "reconciled"
    assert authorizer.calls == []
    assert len(runner.reconcile_calls) == 1


def test_operation_id_is_stable_and_bound_to_revision_and_hash() -> None:
    original = request()
    same = request()
    changed = request(schedule_revision=3)

    assert original.operation_id == same.operation_id
    assert original.operation_id != changed.operation_id
