from __future__ import annotations

import threading
import time
import json
from concurrent.futures import Future
from dataclasses import replace
from types import SimpleNamespace
from typing import Any

import pytest

from core.beichen_hub import (
    CapabilityCatalogSnapshot,
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityFailurePolicy,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    CapabilityRegistration,
    CapabilityRegistry,
    CapabilitySideEffect,
    InMemoryToolExecutionRepository,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    RuntimeStateConfig,
    RuntimeStateService,
    StaticCapabilityProvider,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.agent.messages import tool_results_to_messages
from core.beichen_hub.capabilities import executor as executor_module
from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
from core.beichen_hub.errors import (
    HUB_AGENT_CONFIRMATION_REJECTED,
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_CAPABILITY_CONFIRMATION_REQUIRED,
    HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_EXECUTOR_DEGRADED,
    HUB_CAPABILITY_HANDLER_FAILED,
    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
    HUB_CAPABILITY_RESULT_INVALID,
    HUB_CAPABILITY_RESULT_TOO_LARGE,
    HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED,
    HUB_CAPABILITY_UNKNOWN,
    HUB_ENGINEERING_PATH_INVALID,
    HubRuntimeError,
)
from core.beichen_hub.tool_failure_diagnostics import D3OmissionReason, safe_failure_metadata

from .runtime_factories import message_event
from core.beichen_hub.capabilities.approval_review import ToolApprovalReviews, REVIEW_REQUIRED


class RecordingRecorder:
    def __init__(
        self,
        *,
        fail_request: bool = False,
        fail_result: bool = False,
    ) -> None:
        self.fail_request = fail_request
        self.fail_result = fail_result
        self.requests = []
        self.results = []
        self.late = []
        self.request_root_events = []
        self.result_root_events = []
        self.late_root_events = []
        self.approval_decisions = []
        self.fail_approval = False

    def record_process_event(self, payload) -> None:
        if self.fail_approval:
            raise OSError("approval audit unavailable")
        self.approval_decisions.append(payload)

    def record_tool_execution_request(
        self,
        request,
        *,
        root_event=None,
        replayed: bool = False,
    ) -> None:
        self.request_root_events.append(root_event)
        if self.fail_request:
            raise OSError("trace request failed")
        self.requests.append((request, replayed))

    def record_tool_execution_result(
        self,
        result,
        *,
        root_event=None,
        internal_error=None,
    ) -> None:
        self.result_root_events.append(root_event)
        if self.fail_result:
            raise OSError("trace result failed")
        self.results.append((result, internal_error))

    def record_tool_late_result(
        self,
        request,
        payload,
        *,
        root_event=None,
    ) -> None:
        self.late_root_events.append(root_event)
        self.late.append((request, payload))


class FunctionHandler:
    def __init__(self, function) -> None:
        self.function = function
        self.calls = 0

    def execute(self, arguments, context) -> Any:
        self.calls += 1
        return self.function(arguments, context)


class ConfirmationPolicy:
    def evaluate(self, request, definition, context):
        del request, definition, context
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code=HUB_CAPABILITY_CONFIRMATION_REQUIRED,
            message="Confirm this capability.",
            confirmation_subject="test capability",
        )


class GatewayFailureGuard:
    def evaluate(self, request, definition, context):
        del request, definition, context
        raise HubRuntimeError(
            HUB_CAPABILITY_HANDLER_FAILED,
            "The YiChen host gateway request failed.",
            details={"dependency_code": "beichen.subagent_callback_invalid"},
        )


def definition(
    capability_id: str,
    llm_name: str,
    *,
    failure_policy: CapabilityFailurePolicy = (CapabilityFailurePolicy.CONTINUE),
    timeout_seconds: float | None = None,
) -> CapabilityDefinition:
    return CapabilityDefinition(
        capability_id=capability_id,
        llm_name=llm_name,
        description=capability_id,
        input_schema={
            "type": "object",
            "properties": {"value": {"type": "integer"}},
            "required": ["value"],
            "additionalProperties": False,
        },
        output_schema={
            "type": "object",
            "properties": {"value": {}},
            "required": ["value"],
            "additionalProperties": False,
        },
        failure_policy=failure_policy,
        timeout_seconds=timeout_seconds,
    )


def setup_executor(
    tmp_path,
    registrations,
    *,
    recorder=None,
    policy=None,
    config=None,
    repository=None,
    automatic_tool_approval=None,
    approval_reviews=None,
    execution_outcome_observer=None,
):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "test",
                tuple(registrations),
            ),
        ),
        persona_store=persona,
        config=config or CapabilitiesConfig(),
    )
    registry.start()
    actual_recorder = recorder or RecordingRecorder()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=actual_recorder,
        config=config,
        policy=policy,
        repository=repository,
        automatic_tool_approval=automatic_tool_approval,
        approval_reviews=approval_reviews,
        execution_outcome_observer=execution_outcome_observer,
    )
    executor.start()
    event = message_event("capability:executor")
    assert event.execution is not None
    mode = persona.resolve_work_mode(work_mode_scope_key(event))
    catalog = registry.snapshot(mode, event.execution.control_mode)
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=work_mode_scope_key(event),
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
        root_event=event,
    )
    return registry, executor, actual_recorder, catalog, context


def test_model_origin_defaults_to_fail_closed_without_d3_grant(tmp_path) -> None:
    handler = FunctionHandler(
        lambda arguments, context: {"value": arguments["value"]}
    )
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.protected", "test_protected"),
                handler=handler,
            ),
        ),
    )
    model_context = replace(
        context,
        logical_work_thread=LogicalWorkThreadRef(),
    )
    try:
        denied = executor.execute_ordered(
            [ToolCallItem(tool_name="test_protected", arguments={"value": 1})],
            catalog=catalog,
            context=model_context,
        ).results[0]
        assert denied.status == ToolExecutionStatus.DENIED
        assert denied.error_code == "HUB-CAPABILITY-CATALOG-MISMATCH"
        assert safe_failure_metadata(denied.output) == {
            "failure_stage": "invocation_grant", "failure_reason": "grant_missing",
        }
        assert handler.calls == 0

        legacy_context = replace(
            context,
            logical_work_thread=LogicalWorkThreadRef(),
            allow_legacy_model_without_invocation_grant=True,
        )
        succeeded = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_protected",
                    arguments={"value": 2},
                )
            ],
            catalog=catalog,
            context=legacy_context,
        ).results[0]
        assert succeeded.status == ToolExecutionStatus.SUCCEEDED
        assert handler.calls == 1
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize("omission", [None, *D3OmissionReason])
def test_unprovided_tool_result_is_not_an_approval_attempt(tmp_path, omission) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        (CapabilityRegistration(
            definition=definition("test.protected", "test_protected"),
            handler=handler, guard=ConfirmationPolicy(),
        ),),
    )
    try:
        pending_catalog = CapabilityCatalogSnapshot.create(
            generation=catalog.generation, work_mode_id=catalog.work_mode_id,
            control_mode=catalog.control_mode, capabilities=catalog.capabilities,
            packages=catalog.packages, provider_capability_ids=[],
            d3_omissions={"test.protected": omission} if omission else None,
        )
        call = ToolCallItem(tool_name="test_protected", arguments={"value": 1}, provider_call_id="provider-unprovided")
        result = executor.execute_ordered([call], catalog=pending_catalog,
            context=replace(context, catalog_snapshot=pending_catalog.model_copy(update={"d3_omissions": {}})),
        ).results[0]
        assert result.status == ToolExecutionStatus.FAILED
        assert result.error_code == HUB_CAPABILITY_UNKNOWN
        assert result.confirmation_subject is None
        assert not recorder.approval_decisions and handler.calls == 0
        payload = json.loads(tool_results_to_messages([call], [result])[0].content[0].text)
        assert payload["output"]["failure"]["stage"] == "disclosure"
        assert payload["output"]["failure"]["reason"] == (omission or "unknown")
        assert "No execution or approval decision was attempted" in payload["error"]
        assert "recovery_hint" in payload["output"]["failure"]
    finally:
        executor.stop()
        registry.stop()


def test_zip_failure_projects_only_safe_fields_to_the_model(tmp_path) -> None:
    def failed_archive(arguments, context):
        raise HubRuntimeError(HUB_ENGINEERING_PATH_INVALID, "Archive metadata violates a safety rule.",
            details={"archive_stage": "metadata", "archive_reason": "parent_traversal",
                     "member_index": 2, "member_name": "private-member", "path": "private-path",
                     "failure": {"stage": "policy", "reason": "denied"}})

    registry, executor, _, catalog, context = setup_executor(tmp_path, (CapabilityRegistration(
        definition=definition("engineering.fs.list_zip", "engineering_fs_list_zip"),
        handler=FunctionHandler(failed_archive),
    ),))
    try:
        call = ToolCallItem(tool_name="engineering_fs_list_zip", arguments={"value": 1}, provider_call_id="provider-zip")
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.FAILED
        assert result.error_code == HUB_ENGINEERING_PATH_INVALID
        assert safe_failure_metadata(result.output) == {
            "archive_stage": "metadata", "archive_reason": "parent_traversal", "member_index": 2,
        }
        tool_text = tool_results_to_messages([call], [result])[0].content[0].text
        assert "private-member" not in tool_text and "private-path" not in tool_text
        assert "Do not repeat" in tool_text and '"failure"' not in tool_text
    finally:
        executor.stop()
        registry.stop()


def test_handler_context_carries_runtime_owned_execution_id(tmp_path) -> None:
    handler = FunctionHandler(
        lambda arguments, context: {"value": context.current_execution_id}
    )
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.execution_id", "test_execution_id"),
                handler=handler,
            ),
        ),
    )
    try:
        result = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_execution_id",
                    arguments={"value": 1},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.output == {"value": result.execution_id}
    finally:
        executor.stop()
        registry.stop()


def test_argument_and_handler_failures_continue_in_order(tmp_path) -> None:
    failed = FunctionHandler(
        lambda arguments, context: (_ for _ in ()).throw(
            RuntimeError("handler exploded")
        )
    )
    succeeded = FunctionHandler(
        lambda arguments, context: {"value": arguments["value"]}
    )
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.fail", "test_fail"),
                handler=failed,
            ),
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=succeeded,
            ),
        ),
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="unknown_tool",
                    arguments={"value": 0},
                ),
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": "wrong"},
                ),
                ToolCallItem(
                    tool_name="test_fail",
                    arguments={"value": 1},
                ),
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 2},
                ),
            ],
            catalog=catalog,
            context=context,
        )
        assert [item.status for item in batch.results] == [
            ToolExecutionStatus.FAILED,
            ToolExecutionStatus.FAILED,
            ToolExecutionStatus.FAILED,
            ToolExecutionStatus.SUCCEEDED,
        ]
        assert batch.results[0].error_code == "HUB-CAPABILITY-UNKNOWN"
        assert safe_failure_metadata(batch.results[0].output) == {
            "failure_stage": "catalog", "failure_reason": "not_in_visible_catalog",
        }
        assert batch.results[1].error_code == (HUB_CAPABILITY_ARGUMENTS_INVALID)
        assert safe_failure_metadata(batch.results[1].output) == {
            "failure_stage": "arguments", "failure_reason": "invalid_arguments",
        }
        assert batch.results[2].error_code == (HUB_CAPABILITY_HANDLER_FAILED)
        assert batch.results[3].output == {"value": 2}
        assert batch.stopped is False
        internal = next(error for result, error in recorder.results
            if result.error_code == HUB_CAPABILITY_HANDLER_FAILED)
        assert internal["safe_evidence"]["exception_type"] == "RuntimeError"
        assert internal["safe_evidence"]["diagnostic_code"] is None
        assert "handler exploded" not in json.dumps(internal["safe_evidence"])
    finally:
        executor.stop()
        registry.stop()


def test_uncertain_handler_outcome_is_uncertain_and_stops_batch(tmp_path) -> None:
    uncertain = FunctionHandler(
        lambda arguments, context: (_ for _ in ()).throw(
            HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                "Protocol outcome is uncertain.",
                details={"protocol_status": "cancelled_partial"},
            )
        )
    )
    skipped = FunctionHandler(
        lambda arguments, context: {"value": arguments["value"]}
    )
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.uncertain", "test_uncertain"),
                handler=uncertain,
            ),
            CapabilityRegistration(
                definition=definition("test.skipped", "test_skipped"),
                handler=skipped,
            ),
        ),
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_uncertain",
                    arguments={"value": 1},
                ),
                ToolCallItem(
                    tool_name="test_skipped",
                    arguments={"value": 2},
                ),
            ],
            catalog=catalog,
            context=context,
        )
        assert batch.results[0].status == ToolExecutionStatus.UNCERTAIN
        assert batch.results[0].error_code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
        assert batch.results[0].output == {
            "protocol_status": "cancelled_partial"
        }
        assert batch.results[1].status == ToolExecutionStatus.SKIPPED
        assert uncertain.calls == 1
        assert skipped.calls == 0
    finally:
        executor.stop()
        registry.stop()


def test_gateway_failure_during_prepare_is_not_misreported_as_policy_denial(
    tmp_path,
) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.gateway", "test_gateway"),
                handler=handler,
                guard=GatewayFailureGuard(),
            ),
        ),
    )
    try:
        batch = executor.execute_ordered(
            [ToolCallItem(tool_name="test_gateway", arguments={"value": 1})],
            catalog=catalog,
            context=context,
        )

        result = batch.results[0]
        assert result.status == ToolExecutionStatus.FAILED
        assert result.error_code == HUB_CAPABILITY_HANDLER_FAILED
        assert result.output == {
            "dependency_code": "beichen.subagent_callback_invalid"
        }
        assert handler.calls == 0
    finally:
        executor.stop()
        registry.stop()


def test_response_attachments_are_separated_from_public_tool_output(
    tmp_path,
) -> None:
    artifact = tmp_path / "generated.png"
    artifact.write_bytes(b"png")
    handler = FunctionHandler(
        lambda arguments, context: {
            "value": arguments["value"],
            "_response_attachments": [
                {
                    "media_type": "image",
                    "filename": artifact.name,
                    "mime_type": "image/png",
                    "size_bytes": artifact.stat().st_size,
                    "locators": [
                        {
                            "kind": "local_path",
                            "value": str(artifact),
                            "temporary": True,
                        }
                    ],
                }
            ],
        }
    )
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.image", "test_image"),
                handler=handler,
            ),
        ),
    )
    try:
        batch = executor.execute_ordered(
            [ToolCallItem(tool_name="test_image", arguments={"value": 7})],
            catalog=catalog,
            context=context,
        )

        result = batch.results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.output == {"value": 7}
        assert len(result.response_attachments) == 1
        assert result.response_attachments[0].filename == "generated.png"
    finally:
        executor.stop()
        registry.stop()


def test_failure_policy_stops_and_traces_skipped_calls(tmp_path) -> None:
    failed = FunctionHandler(
        lambda arguments, context: (_ for _ in ()).throw(RuntimeError("stop"))
    )
    echo = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition(
                    "test.stop",
                    "test_stop",
                    failure_policy=CapabilityFailurePolicy.STOP,
                ),
                handler=failed,
            ),
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=echo,
            ),
        ),
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_stop",
                    arguments={"value": 1},
                ),
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 2},
                ),
            ],
            catalog=catalog,
            context=context,
        )
        assert batch.stopped is True
        assert batch.results[1].status == ToolExecutionStatus.SKIPPED
        assert echo.calls == 0
        assert recorder.requests[-1][0].tool_call_id == (batch.results[1].tool_call_id)
        assert recorder.results[-1][0].status == (ToolExecutionStatus.SKIPPED)
    finally:
        executor.stop()
        registry.stop()


def test_confirmation_is_structured_and_not_executed(tmp_path) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    reviews = ToolApprovalReviews()
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.confirm", "test_confirm"),
                handler=handler,
            ),
        ),
        policy=ConfirmationPolicy(),
        approval_reviews=reviews,
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_confirm",
                    arguments={"value": 1},
                )
            ],
            catalog=catalog,
            context=context,
        )
        result = batch.results[0]
        assert result.error_code == REVIEW_REQUIRED
        assert safe_failure_metadata(result.output) == {
            "failure_stage": "confirmation", "failure_reason": "review_required",
        }
        assert handler.calls == 0
        reviews.record({"review_reference":result.output["review_reference"],
            "necessity":"fixture confirmation", "planned_operations":"one exact test effect",
            "risks_and_boundaries":"fixture only", "self_review":"the frozen target is necessary and bounded"}, context)
        result = executor.execute_ordered([ToolCallItem(tool_name="test_confirm",arguments={"value":1})],
            catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.CONFIRMATION_REQUIRED
        assert result.confirmation_subject == "test capability"
        assert safe_failure_metadata(result.output) == {
            "failure_stage": "confirmation", "failure_reason": "confirmation_required",
        }
        rejected = executor.resolve_confirmation_without_execution(
            [result], confirmation_index=0, code=HUB_AGENT_CONFIRMATION_REJECTED, message="Declined.",
        ).results[0]
        assert rejected.status == ToolExecutionStatus.DENIED
        assert safe_failure_metadata(rejected.output) == {
            "failure_stage": "confirmation", "failure_reason": "confirmation_rejected",
        }
        assert handler.calls == 0
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize("mode", ["off", "on", "unavailable", "deny"])
def test_tool_auto_approval_is_live_and_cannot_override_hard_deny(tmp_path, mode) -> None:
    approved_contexts = []
    def approval(context):
        approved_contexts.append(context)
        if mode == "unavailable":
            raise OSError("authority unavailable")
        return mode in {"on", "deny"}

    class HardDeny:
        def evaluate(self, request, definition, context):
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY, code="hard.deny",
                                            message="Hard policy denial.")

    handler = FunctionHandler(
        lambda arguments, context: {"value": context.automatic_confirmation_approved}
    )
    reviews = ToolApprovalReviews()
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (CapabilityRegistration(
            definition=definition("test.auto", "test_auto"), handler=handler,
            guard=ConfirmationPolicy(),
        ),),
        policy=HardDeny() if mode == "deny" else None,
        automatic_tool_approval=approval,
        approval_reviews=reviews,
    )
    try:
        result = executor.execute_ordered(
            [ToolCallItem(tool_name="test_auto", arguments={"value": 1})],
            catalog=catalog, context=context,
        ).results[0]
        if mode != "deny":
            assert result.error_code == REVIEW_REQUIRED
            assert not approved_contexts and handler.calls == 0
            reviews.record({"review_reference":result.output["review_reference"],
                "necessity":"fixture approval", "planned_operations":"one exact effect",
                "risks_and_boundaries":"fixture only", "self_review":"reviewed before the automatic decision"}, context)
            result = executor.execute_ordered([ToolCallItem(tool_name="test_auto", arguments={"value":1})],
                catalog=catalog, context=context).results[0]
        expected = (ToolExecutionStatus.DENIED if mode == "deny" else
                    ToolExecutionStatus.SUCCEEDED if mode == "on" else
                    ToolExecutionStatus.CONFIRMATION_REQUIRED)
        assert result.status == expected
        assert handler.calls == int(mode == "on")
        assert context.automatic_confirmation_approved is False
        assert len(approved_contexts) == int(mode != "deny")
        if mode == "on":
            assert result.output == {"value": True}
        if mode == "deny":
            assert result.error_code == "hard.deny"
            assert safe_failure_metadata(result.output) == {
                "failure_stage": "policy", "failure_reason": "denied",
            }
    finally:
        executor.stop()
        registry.stop()


def test_idempotency_uses_canonical_argument_hash(tmp_path) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    repository = InMemoryToolExecutionRepository()
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=handler,
            ),
        ),
        repository=repository,
    )
    call = ToolCallItem(
        tool_name="test_echo",
        arguments={"value": 1},
    )
    try:
        first = executor.execute_ordered(
            [call],
            catalog=catalog,
            context=context,
        ).results[0]
        repeated = executor.execute_ordered(
            [call.model_copy(update={"arguments": dict([("value", 1)])})],
            catalog=catalog,
            context=context,
        ).results[0]
        assert repeated.execution_id == first.execution_id
        assert handler.calls == 1
        assert recorder.requests[-1][1] is True

        with pytest.raises(HubRuntimeError) as captured:
            executor.execute_ordered(
                [call.model_copy(update={"arguments": {"value": 2}})],
                catalog=catalog,
                context=context,
            )
        assert captured.value.code == HUB_CAPABILITY_IDEMPOTENCY_CONFLICT
    finally:
        executor.stop()
        registry.stop()


def test_timeout_abandons_wait_and_records_late_result(tmp_path) -> None:
    release = threading.Event()

    def delayed(arguments, context):
        del context
        release.wait(timeout=1)
        return {"value": arguments["value"]}

    slow = FunctionHandler(delayed)
    echo = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    config = CapabilitiesConfig(
        default_timeout_seconds=0.02,
        cancellation_poll_seconds=0.005,
    )
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.slow", "test_slow"),
                handler=slow,
            ),
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=echo,
            ),
        ),
        config=config,
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_slow",
                    arguments={"value": 1},
                ),
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 2},
                ),
            ],
            catalog=catalog,
            context=context,
        )
        assert batch.results[0].error_code == (HUB_CAPABILITY_EXECUTION_TIMEOUT)
        assert batch.results[1].status == ToolExecutionStatus.SKIPPED
        release.set()
        deadline = time.monotonic() + 1
        while not recorder.late and time.monotonic() < deadline:
            time.sleep(0.01)
        assert recorder.late[0][1]["output"] == {"value": 1}
        assert recorder.request_root_events
        assert recorder.result_root_events
        assert recorder.late_root_events == [context.root_event]
        assert all(
            root_event == context.root_event
            for root_event in (
                recorder.request_root_events + recorder.result_root_events
            )
        )
        assert echo.calls == 0
    finally:
        release.set()
        executor.stop()
        registry.stop()


@pytest.mark.parametrize("terminal", [ToolExecutionStatus.CANCELLED, ToolExecutionStatus.TIMED_OUT])
@pytest.mark.parametrize("already_done", [True, False])
def test_late_tool_evidence_survives_both_terminal_write_orders(
    tmp_path, monkeypatch, terminal, already_done,
) -> None:
    class Recorder(RecordingRecorder):
        def record_tool_late_result(self, request, payload, *, root_event=None):
            super().record_tool_late_result(request, payload, root_event=root_event)
            if already_done:
                raise OSError("optional late trace unavailable")

    class ControlledWorker:
        started = False

        def submit(self, invoke, *args):
            self.started = True
            self.future = Future()
            assert self.future.set_running_or_notify_cancel()
            self.output = invoke(*args)
            if already_done:
                self.complete()
            return self.future

        def complete(self):
            self.future.set_result(self.output)

    worker = ControlledWorker()
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    state.start()
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    config = CapabilitiesConfig(default_timeout_seconds=0.02)
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        (CapabilityRegistration(
            definition=definition("test.late_effect", "test_late_effect").model_copy(
                update={"side_effect": CapabilitySideEffect.WRITE}
            ),
            handler=handler,
        ),),
        config=config, repository=state.tool_executions, recorder=Recorder(),
    )
    context = replace(
        context, logical_work_thread=LogicalWorkThreadRef(),
        allow_legacy_model_without_invocation_grant=True,
    )
    call = ToolCallItem(tool_name="test_late_effect", arguments={"value": 1})
    try:
        with monkeypatch.context() as patch:
            patch.setattr(executor, "_executor", worker)
            if terminal == ToolExecutionStatus.CANCELLED:
                stopping_context = replace(context, cancellation_check=lambda: worker.started)
            else:
                stopping_context = context
                ticks = iter((0.0, 1.0))
                patch.setattr(executor_module, "time", SimpleNamespace(monotonic=lambda: next(ticks)))
            result = executor.execute_ordered([call], catalog=catalog, context=stopping_context).results[0]
        assert result.status == terminal
        repo = state.tool_executions
        expected_blocker = (
            "uncertain_tool_effect" if terminal == ToolExecutionStatus.CANCELLED
            else "timed_out_tool_execution"
        ) + f":{result.run_id}:{result.tool_call_id}"
        assert repo.release_blockers_for_runs((result.run_id,)) == (expected_blocker,)
        with state._database.transaction() as connection:
            assert repo.release_blockers_for_runs_in_transaction(connection, (result.run_id,)) == (expected_blocker,)
        if not already_done:
            assert not recorder.late
            assert repo.project_evidence(result.execution_id, ToolEvidenceTier.T0).content["late_result"] is None
            worker.complete()
        request, payload = recorder.late[0]
        assert payload == {"reason": terminal.value, "outcome": "completed", "output": {"value": 1}}
        evidence = repo.project_evidence(result.execution_id, ToolEvidenceTier.T0).content
        assert evidence["late_result"] == payload
        assert evidence["effect"]["stage"] == "uncertain"
        repo.record_late_result(request, payload)
        for other_request, other_payload in (
            (request.model_copy(update={"invocation_id": new_invocation_id()}), payload),
            (request, {**payload, "output": {"value": 2}}),
        ):
            with pytest.raises(HubRuntimeError) as conflict:
                repo.record_late_result(other_request, other_payload)
            assert conflict.value.code == HUB_CAPABILITY_IDEMPOTENCY_CONFLICT
        assert repo.project_evidence(result.execution_id, ToolEvidenceTier.T0).content == evidence
        assert repo.release_blockers_for_runs((result.run_id,)) == (expected_blocker,)
        assert executor.health()["late_results"] == 1
        assert executor.health()["late_trace_failures"] == int(already_done)
        replay = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert replay == result and handler.calls == 1

        before_dispatch = replace(context, cancellation_check=lambda: True, run_id=new_run_id())
        cancelled = executor.execute_ordered([call], catalog=catalog, context=before_dispatch).results[0]
        assert cancelled.status == ToolExecutionStatus.CANCELLED
        assert repo.release_blockers_for_runs((cancelled.run_id,)) == ()
        assert handler.calls == 1
    finally:
        executor.stop()
        registry.stop()
        state.stop()


def test_stuck_handlers_exhaust_only_bounded_tool_capacity_and_recover(
    tmp_path,
) -> None:
    release = threading.Event()
    entered = [threading.Event(), threading.Event()]

    def stuck(index, arguments, context):
        del arguments, context
        entered[index].set()
        release.wait()
        return {"value": 1}

    config = CapabilitiesConfig(
        worker_threads=2,
        default_timeout_seconds=0.02,
        cancellation_poll_seconds=0.005,
        shutdown_wait_seconds=0,
    )
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.stuck_a", "test_stuck_a"),
                handler=FunctionHandler(lambda args, ctx: stuck(0, args, ctx)),
            ),
            CapabilityRegistration(
                definition=definition("test.stuck_b", "test_stuck_b"),
                handler=FunctionHandler(lambda args, ctx: stuck(1, args, ctx)),
            ),
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=FunctionHandler(
                    lambda arguments, context: {"value": arguments["value"]}
                ),
            ),
        ),
        config=config,
    )
    try:
        results_by_tool = {}

        def invoke_stuck(tool_name):
            results_by_tool[tool_name] = executor.execute_ordered(
                [ToolCallItem(tool_name=tool_name, arguments={"value": 1})],
                catalog=catalog,
                context=context,
            ).results[0]

        attackers = [
            threading.Thread(target=invoke_stuck, args=(tool_name,), daemon=True)
            for tool_name in ("test_stuck_a", "test_stuck_b")
        ]
        for attacker in attackers:
            attacker.start()
        for event in entered:
            assert event.wait(timeout=1)
        for attacker in attackers:
            attacker.join(timeout=1)
            assert not attacker.is_alive()

        stuck_results = [
            results_by_tool["test_stuck_a"],
            results_by_tool["test_stuck_b"],
        ]
        assert all(event.is_set() for event in entered)
        assert [item.error_code for item in stuck_results] == [
            HUB_CAPABILITY_EXECUTION_TIMEOUT,
            HUB_CAPABILITY_EXECUTION_TIMEOUT,
        ]

        started = time.monotonic()
        saturated = executor.execute_ordered(
            [ToolCallItem(tool_name="test_echo", arguments={"value": 3})],
            catalog=catalog,
            context=context,
        ).results[0]
        assert time.monotonic() - started < 0.1
        assert saturated.error_code == HUB_CAPABILITY_EXECUTOR_DEGRADED
        assert executor.health()["status"] == "degraded"

        release.set()
        deadline = time.monotonic() + 1
        while (
            executor.health()["abandoned_running_executions"]
            and time.monotonic() < deadline
        ):
            time.sleep(0.005)

        recovered = executor.execute_ordered(
            [ToolCallItem(tool_name="test_echo", arguments={"value": 4})],
            catalog=catalog,
            context=context,
        ).results[0]
        assert recovered.status == ToolExecutionStatus.SUCCEEDED
        assert recovered.output == {"value": 4}
        assert executor.health()["status"] == "healthy"
    finally:
        release.set()
        executor.stop()
        registry.stop()


def test_large_result_fails_without_truncation(tmp_path) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": "x" * 2000})
    config = CapabilitiesConfig(max_result_bytes=1024)
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.large", "test_large"),
                handler=handler,
            ),
        ),
        config=config,
    )
    try:
        result = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_large",
                    arguments={"value": 1},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert result.error_code == HUB_CAPABILITY_RESULT_TOO_LARGE
        assert result.output is None
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize(
    "bad_output",
    [
        {"not-json"},
        {"unexpected": 1},
    ],
    ids=["non-json", "schema-mismatch"],
)
def test_invalid_tool_result_isolated_and_next_call_continues(
    tmp_path,
    bad_output,
) -> None:
    invalid = FunctionHandler(lambda arguments, context: bad_output)
    healthy = FunctionHandler(
        lambda arguments, context: {"value": arguments["value"]}
    )
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.invalid", "test_invalid"),
                handler=invalid,
            ),
            CapabilityRegistration(
                definition=definition("test.healthy", "test_healthy"),
                handler=healthy,
            ),
        ),
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(tool_name="test_invalid", arguments={"value": 1}),
                ToolCallItem(tool_name="test_healthy", arguments={"value": 2}),
            ],
            catalog=catalog,
            context=context,
        )
        assert batch.stopped is False
        assert batch.results[0].error_code == HUB_CAPABILITY_RESULT_INVALID
        assert batch.results[1].status == ToolExecutionStatus.SUCCEEDED
        assert batch.results[1].output == {"value": 2}
    finally:
        executor.stop()
        registry.stop()


def test_trace_failure_stops_and_marks_uncertain(tmp_path) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    recorder = RecordingRecorder(fail_result=True)
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=handler,
            ),
        ),
        recorder=recorder,
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 1},
                ),
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 2},
                ),
            ],
            catalog=catalog,
            context=context,
        )
        assert batch.stopped is True
        assert batch.results[0].status == ToolExecutionStatus.UNCERTAIN
        assert batch.results[1].status == ToolExecutionStatus.SKIPPED
        assert handler.calls == 1
    finally:
        executor.stop()
        registry.stop()


def test_request_trace_failure_prevents_handler_execution(tmp_path) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    recorder = RecordingRecorder(fail_request=True)
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=handler,
            ),
        ),
        recorder=recorder,
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 1},
                ),
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 2},
                ),
            ],
            catalog=catalog,
            context=context,
        )
        assert batch.results[0].status == ToolExecutionStatus.UNCERTAIN
        assert batch.results[1].status == ToolExecutionStatus.SKIPPED
        assert handler.calls == 0
    finally:
        executor.stop()
        registry.stop()


def test_run_cancellation_stops_before_handler_and_skips_rest(
    tmp_path,
) -> None:
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        (
            CapabilityRegistration(
                definition=definition("test.echo", "test_echo"),
                handler=handler,
            ),
        ),
    )
    cancelled_context = ToolExecutionContext(
        run_id=context.run_id,
        invocation_id=context.invocation_id,
        event_id=context.event_id,
        source=context.source,
        actor=context.actor,
        session=context.session,
        control_mode=context.control_mode,
        work_mode=context.work_mode,
        work_mode_scope_key=context.work_mode_scope_key,
        catalog_snapshot=context.catalog_snapshot,
        reply_target=context.reply_target,
        cancellation_check=lambda: True,
    )
    try:
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 1},
                ),
                ToolCallItem(
                    tool_name="test_echo",
                    arguments={"value": 2},
                ),
            ],
            catalog=catalog,
            context=cancelled_context,
        )
        assert [item.status for item in batch.results] == [
            ToolExecutionStatus.CANCELLED,
            ToolExecutionStatus.SKIPPED,
        ]
        assert handler.calls == 0
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize(
    "reason",
    ["later_same_path_input", "direct_user_interaction", "personality_model_switch"],
)
def test_safe_boundary_receipts_explicitly_report_unstarted_tools(tmp_path, reason):
    handler = FunctionHandler(lambda arguments, context: {"value": arguments["value"]})
    registry, executor, recorder, catalog, context = setup_executor(
        tmp_path,
        (CapabilityRegistration(
            definition=definition("test.echo", "test_echo"), handler=handler,
        ),),
    )
    calls = [
        ToolCallItem(
            tool_name="test_echo", arguments={"value": index},
            provider_call_id=f"call-{index}",
        )
        for index in (1, 2)
    ]
    try:
        batch = executor.execute_ordered(
            calls, catalog=catalog, context=replace(context, effect_gate=lambda: reason),
        )
        assert batch.stop_code == HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED
        assert batch.stopped is True
        assert handler.calls == 0
        assert [item.status for item in batch.results] == [
            ToolExecutionStatus.CANCELLED, ToolExecutionStatus.SKIPPED,
        ]
        assert len(recorder.results) == 2
        messages = tool_results_to_messages(calls, batch.results)
        first, second = [json.loads(item.content[0].text) for item in messages]
        assert first == {
            "status": "cancelled",
            "output": {"safe_boundary_reason": reason},
            "error": (
                "Tool execution was deferred at a runtime safe boundary before "
                "the handler started. This tool was not run."
            ),
        }
        assert second == {
            "status": "skipped", "output": None,
            "error": (
                "This tool was not run because an earlier call stopped this batch: "
                "HUB-CAPABILITY-SAFE-BOUNDARY-DEFERRED."
            ),
        }
        assert [item.tool_call_id for item in messages] == ["call-1", "call-2"]
    finally:
        executor.stop()
        registry.stop()
