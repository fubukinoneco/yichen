from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityRegistry,
    JsonPersonaStateStore,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.capabilities.execution_repository import (
    InMemoryToolExecutionRepository,
)
from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider
from core.beichen_hub.errors import HUB_CAPABILITY_HANDLER_FAILED, HubRuntimeError

from .runtime_factories import message_event
from .test_yichen_gateway_capabilities import (
    INVOCATION_ID,
    RUN_ID,
    AllowPolicy,
    FailingBridge,
    RecordingExecutionRecorder,
)


STATUS_ARGUMENTS = {"action": "status", "run_id": "xrun_status_fixture"}
FORMAL_STATUS_CODES = (
    "xingshi.formal_clock_invalid",
    "xingshi.formal_database_unavailable",
    "xingshi.formal_job_read_failed",
    "xingshi.formal_run_not_found",
    "xingshi.formal_settings_initialize_failed",
    "xingshi.formal_storage_integrity",
    "xingshi.formal_timezone_unsupported",
    "xingshi.organizer_schedule_status_failed",
)
UNKNOWN_CODES = (
    "xingshi.formal_unknown_internal_failure",
    "xingshi.formal_database_unavailable: private SQL and secret identity",
    "xingshi.formal_run_not_found\nsecret stack trace",
    "password=secret",
)


@pytest.mark.parametrize("code", FORMAL_STATUS_CODES)
def test_formal_status_retains_only_the_defined_host_error_code(code):
    observed = []
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(
            FailingBridge(code),
            formal_task_observer=lambda *_args: observed.append(True),
        ).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(STATUS_ARGUMENTS, SimpleNamespace(run_id=RUN_ID))

    error = captured.value
    assert error.code == HUB_CAPABILITY_HANDLER_FAILED
    assert error.details == {"dependency_code": code}
    assert error.message == "The YiChen host gateway request failed."
    assert error.retryable is False
    assert not observed


@pytest.mark.parametrize("code", UNKNOWN_CODES)
def test_formal_status_keeps_unknown_or_sensitive_host_errors_generic(code):
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(FailingBridge(code)).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(STATUS_ARGUMENTS, SimpleNamespace(run_id=RUN_ID))

    error = captured.value
    assert error.code == HUB_CAPABILITY_HANDLER_FAILED
    assert error.details == {"dependency_code": "yichen.tool_gateway_failed"}
    assert error.message == "The YiChen host gateway request failed."
    assert error.retryable is False
    assert code not in json.dumps(error.details)
    assert "secret" not in str(error)


@pytest.mark.parametrize(
    "code,expected_code",
    [
        ("xingshi.formal_database_unavailable", "xingshi.formal_database_unavailable"),
        ("xingshi.formal_job_read_failed", "xingshi.formal_job_read_failed"),
        ("xingshi.formal_storage_integrity", "xingshi.formal_storage_integrity"),
        ("xingshi.formal_run_not_found", "xingshi.formal_run_not_found"),
        (UNKNOWN_CODES[1], "yichen.tool_gateway_failed"),
    ],
)
def test_formal_status_failure_keeps_structured_evidence_and_never_reports_success(
    tmp_path, code, expected_code
):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(YichenGatewayCapabilityProvider(FailingBridge(code)),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    recorder = RecordingExecutionRecorder()
    repository = InMemoryToolExecutionRepository()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=recorder,
        policy=AllowPolicy(),
        repository=repository,
    )
    registry.start()
    executor.start()
    try:
        event = message_event("formal-status-error")
        assert event.execution is not None
        mode_scope = work_mode_scope_key(event)
        mode = persona.resolve_work_mode(mode_scope)
        catalog = registry.snapshot(mode, event.execution.control_mode)
        context = ToolExecutionContext(
            run_id=RUN_ID,
            invocation_id=INVOCATION_ID,
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=event.execution.control_mode,
            work_mode=mode,
            work_mode_scope_key=mode_scope,
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
        )
        batch = executor.execute_ordered(
            [ToolCallItem(tool_name="xingshi_run_formal", arguments=STATUS_ARGUMENTS)],
            catalog=catalog,
            context=context,
        )

        assert len(batch.results) == 1
        result = batch.results[0]
        assert result.status == ToolExecutionStatus.FAILED
        assert result.error_code == HUB_CAPABILITY_HANDLER_FAILED
        assert result.output == {"dependency_code": expected_code}
        assert (
            repository.lookup_by_identity(result.run_id, result.tool_call_id) == result
        )
        assert recorder.results[0][0] == result
        assert "secret" not in result.model_dump_json()
        assert "secret" not in json.dumps(recorder.results[0][1])
    finally:
        executor.stop()
        registry.stop()
