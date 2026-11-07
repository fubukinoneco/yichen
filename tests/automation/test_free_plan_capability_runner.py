from __future__ import annotations

from dataclasses import replace
from datetime import datetime, timezone
from typing import Any

import pytest

from core.automation.free_plan_script_port import (
    FreePlanScriptExecutionStatus,
    FreePlanScriptRequest,
    canonical_frozen_capability_call,
    canonical_script_sha256,
)
from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityKind,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    CapabilityRegistration,
    CapabilityRegistry,
    ControlMode,
    ExecutionContext,
    JsonPersonaStateStore,
    StaticCapabilityProvider,
)
from core.beichen_hub.errors import (
    HUB_CAPABILITY_CONFIRMATION_REQUIRED,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_HANDLER_FAILED,
    HubRuntimeError,
)
from core.beichen_hub.scheduling.capability_script_runner import (
    CapabilityFreePlanScriptRunner,
)


class Recorder:
    def record_tool_execution_request(self, request, *, root_event=None, replayed=False):
        del request, root_event, replayed

    def record_tool_execution_result(self, result, *, root_event=None, internal_error=None):
        del result, root_event, internal_error

    def record_tool_late_result(self, request, payload, *, root_event=None):
        del request, payload, root_event


class Handler:
    def __init__(self, result: Any = None, error: Exception | None = None) -> None:
        self.result = result
        self.error = error
        self.calls = []

    def execute(self, arguments, context):
        self.calls.append((arguments, context))
        if self.error is not None:
            raise self.error
        return self.result


class ConfirmationGuard:
    def evaluate(self, request, definition, context):
        del request, definition, context
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code=HUB_CAPABILITY_CONFIRMATION_REQUIRED,
            message="confirmation required",
            confirmation_subject="test effect",
        )


def definition(capability_id: str = "test.echo") -> CapabilityDefinition:
    return CapabilityDefinition(
        capability_id=capability_id,
        llm_name="test_echo",
        description="test",
        input_schema={
            "type": "object",
            "properties": {"value": {"type": "integer"}},
            "required": ["value"],
            "additionalProperties": False,
        },
        output_schema={
            "type": "object",
            "properties": {"value": {"type": "integer"}},
            "required": ["value"],
            "additionalProperties": False,
        },
    )


def setup_runner(tmp_path, handler, *, guard=None):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "test",
                (
                    CapabilityRegistration(
                        definition=definition(),
                        handler=handler,
                        guard=guard,
                    ),
                ),
            ),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    executor = CapabilityExecutor(registry=registry, recorder=Recorder())
    executor.start()
    return (
        CapabilityFreePlanScriptRunner(
            registry=registry,
            executor=executor,
            persona_store=persona,
        ),
        registry,
        executor,
        persona,
    )


def request() -> FreePlanScriptRequest:
    content = canonical_frozen_capability_call("test.echo", {"value": 7})
    return FreePlanScriptRequest(
        schedule_id="sched_11111111111111111111111111111111",
        schedule_revision=1,
        occurrence_key="2026-08-28T08:00:00Z",
        script_content=content,
        script_sha256=canonical_script_sha256(content),
        execution=ExecutionContext(control_mode=ControlMode.WORKSPACE),
        goal="run echo",
    )


def test_runner_uses_real_executor_current_catalog_and_trusted_ids(tmp_path) -> None:
    handler = Handler({"value": 7})
    runner, registry, executor, persona = setup_runner(tmp_path, handler)
    try:
        first = runner.run(request())
        replay = runner.run(request())

        assert first.status == FreePlanScriptExecutionStatus.SUCCEEDED
        assert first.output == {"value": 7}
        assert replay.status == FreePlanScriptExecutionStatus.SUCCEEDED
        assert len(handler.calls) == 1
        arguments, context = handler.calls[0]
        assert arguments == {"value": 7}
        assert context.run_id.startswith("run_")
        assert context.invocation_id.startswith("inv_")
        assert context.root_event.metadata["beichen_automation_task"] is True
        assert context.caller_binding.origin_operation_id == request().operation_id

        persona.set_capability_enabled(1, CapabilityKind.TOOL, "test.echo", False)
        reconciled = runner.reconcile(request())
        assert reconciled is not None
        assert reconciled.status == FreePlanScriptExecutionStatus.SUCCEEDED
        assert reconciled.output == {"value": 7}
        assert len(handler.calls) == 1

        invisible_request = replace(
            request(),
            occurrence_key="2026-08-28T09:00:00Z",
        )
        invisible = runner.run(invisible_request)
        assert invisible.status == FreePlanScriptExecutionStatus.BLOCKED
        assert invisible.reason_code == "free_plan_capability_not_visible"
    finally:
        executor.stop()
        registry.stop()


def test_runner_exposes_trusted_make_up_context_to_handler(tmp_path) -> None:
    handler = Handler({"value": 7})
    runner, registry, executor, _ = setup_runner(tmp_path, handler)
    missed = (
        datetime(2026, 8, 27, 8, tzinfo=timezone.utc),
        datetime(2026, 8, 28, 8, tzinfo=timezone.utc),
    )
    scheduled_for = datetime(2026, 8, 28, 8, tzinfo=timezone.utc)
    planned = replace(
        request(),
        scheduled_for=scheduled_for,
        missed_scheduled_for=missed,
        make_up_instructions="Combine both missed times into one refresh.",
    )
    try:
        outcome = runner.run(planned)
        assert outcome.status == FreePlanScriptExecutionStatus.SUCCEEDED
        _, context = handler.calls[0]
        metadata = context.root_event.payload.metadata
        assert metadata["scheduled_for"] == scheduled_for.isoformat()
        assert metadata["missed_scheduled_for"] == [
            value.isoformat() for value in missed
        ]
        assert metadata["missed_count"] == 2
        assert metadata["make_up_instructions"] == (
            "Combine both missed times into one refresh."
        )
        assert metadata["goal"] == "run echo"
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize(
    ("handler", "guard", "expected_status", "expected_code"),
    [
        (
            Handler(error=ValueError("failed")),
            None,
            FreePlanScriptExecutionStatus.FAILED,
            HUB_CAPABILITY_HANDLER_FAILED,
        ),
        (
            Handler(
                error=HubRuntimeError(
                    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                    "effect unknown",
                )
            ),
            None,
            FreePlanScriptExecutionStatus.EFFECT_UNKNOWN,
            HUB_CAPABILITY_EXECUTION_UNCERTAIN,
        ),
        (
            Handler({"value": 7}),
            ConfirmationGuard(),
            FreePlanScriptExecutionStatus.BLOCKED,
            HUB_CAPABILITY_CONFIRMATION_REQUIRED,
        ),
    ],
)
def test_runner_preserves_failure_uncertain_and_confirmation(
    tmp_path,
    handler,
    guard,
    expected_status,
    expected_code,
) -> None:
    runner, registry, executor, _ = setup_runner(tmp_path, handler, guard=guard)
    try:
        outcome = runner.run(request())
        assert outcome.status == expected_status
        assert outcome.reason_code == expected_code
    finally:
        executor.stop()
        registry.stop()
