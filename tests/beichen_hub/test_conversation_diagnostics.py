from __future__ import annotations

import json
import re
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    EventType,
    HubRunState,
    HubRunStatus,
    InteractionKind,
    InteractionResponsePayload,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    TraceCategory,
    TraceRecord,
    canonical_json_hash,
    new_execution_id,
    new_invocation_id,
    new_tool_call_id,
    new_wait_id,
    utc_now,
)
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.run_repository import RunRecord
from core.beichen_hub.sidecar_application import (
    SidecarApplicationRuntime,
    _conversation_diagnostics_error_code,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder


class _Responder:
    def __init__(self) -> None:
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> bool:
        self.result = payload
        return True

    def fail(self, code: str, *, retryable: bool = False) -> bool:
        self.failure = (code, retryable)
        return True


class _Repository:
    def __init__(self, record: RunRecord | None) -> None:
        self.record = record
        self.keys: list[str] = []

    def find_by_deduplication_key(self, key: str) -> RunRecord | None:
        self.keys.append(key)
        return self.record


class _TraceReader:
    def __init__(self, records: tuple[TraceRecord, ...]) -> None:
        self.records = records
        self.calls: list[tuple[str, int]] = []

    def trace_for_run(self, run_id: str, *, limit: int) -> tuple[TraceRecord, ...]:
        self.calls.append((run_id, limit))
        return self.records[:limit]


class _TraceCapture:
    def __init__(self) -> None:
        self.records: list[TraceRecord] = []

    def save(self, record: TraceRecord) -> None:
        self.records.append(record)

    def is_xingshi_run(self, run_id: str) -> bool:
        return False


def _native_message(
    request_id: str,
    *,
    owner: str = "person-01",
    workspace: str = "workspace-01",
):
    native = NativeInteractionConnector()
    scope = {
        "owner_id": owner,
        "principal_id": f"principal-{owner}",
        "workspace_id": workspace,
        "desktop_session_id": "desktop-conversation",
        "desktop_worker_generation": 2,
    }
    information = native.text_information(
        text="private prompt",
        channel_id="unused",
        model_id="unused",
        session_id="desktop-conversation",
        workspace_id=workspace,
        actor_id=owner,
        external_event_id=request_id,
        trusted_host_scope=scope,
    )
    event = native.bridge.to_inbound_event(information)
    return native, event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "beichen_trusted_host_scope": scope,
                    }
                }
            )
        }
    )


def _record(
    request_id: str,
    *,
    interaction_id: str | None = None,
) -> tuple[NativeInteractionConnector, RunRecord]:
    native, root = _native_message(request_id)
    state = HubRunState.create(root.event_id)
    if interaction_id is None:
        return native, RunRecord(
            state=state,
            root_event=root,
            trigger_event=root,
            scheduling_key="native:test",
        )
    _, interaction_seed = _native_message(interaction_id)
    interaction = interaction_seed.model_copy(
        update={
            "event_type": EventType.INTERACTION_RESPONSE,
            "execution": None,
            "payload": InteractionResponsePayload(
                run_id=state.run_id,
                interaction_id=new_wait_id(),
                interaction_kind=InteractionKind.INPUT,
                content=interaction_seed.payload.content,
            ),
            "deduplication_key": f"native.interaction.main:interaction:{interaction_id}",
        }
    )
    return native, RunRecord(
        state=state,
        root_event=root,
        trigger_event=interaction,
        scheduling_key="native:test",
        interaction_events=(interaction,),
    )


def _request(
    request_id: str,
    *,
    flow: str = "message",
    owner: str = "person-01",
    workspace: str = "workspace-01",
    generation: int = 9,
) -> SidecarRequest:
    return SidecarRequest(
        request_id="diagnostic-read-01",
        operation="beichen.conversation.diagnostics",
        trace={"trace_id": "0" * 32, "span_id": "0" * 16},
        payload={
            "schema_version": 1,
            "request_id": request_id,
            "flow": flow,
            "current_owner_person_id": owner,
            "current_workspace_id": workspace,
            "current_worker_generation": generation,
        },
        max_output_bytes=64_000,
    )


def _sidecar(
    record: RunRecord | None,
    records: tuple[TraceRecord, ...] = (),
) -> tuple[SidecarApplicationRuntime, _Repository, _TraceReader]:
    native = NativeInteractionConnector()
    repository = _Repository(record)
    traces = _TraceReader(records)
    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = SimpleNamespace(
        native_connector=native,
        runtime_state=SimpleNamespace(run_repository=repository),
        xingshi_graph=traces,
    )
    return sidecar, repository, traces


def _browser_request_record(
    record: RunRecord,
    *,
    execution_id: str,
    tool_id: str,
    arguments: dict[str, object],
    replayed: bool = False,
) -> TraceRecord:
    request = ToolExecutionRequest(
        execution_id=execution_id,
        run_id=record.state.run_id,
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        item_index=0,
        llm_name="yichen_invoke_tool",
        arguments={"call": {"tool_id": tool_id, "arguments": arguments}},
        arguments_hash=canonical_json_hash(
            {"call": {"tool_id": tool_id, "arguments": arguments}}
        ),
        catalog_generation=1,
        catalog_hash="0" * 64,
    )
    capture = _TraceCapture()
    XingshiRecorder(capture).record_tool_execution_request(  # type: ignore[arg-type]
        request,
        root_event=record.root_event,
        replayed=replayed,
    )
    return capture.records[0]


def _browser_result_record(
    record: RunRecord,
    *,
    request_record: TraceRecord,
    status: ToolExecutionStatus,
    output: object = None,
) -> TraceRecord:
    payload = request_record.payload
    assert isinstance(payload, dict)
    result = ToolExecutionResult(
        execution_id=payload["execution_id"],
        run_id=record.state.run_id,
        invocation_id=payload["invocation_id"],
        tool_call_id=payload["tool_call_id"],
        item_index=0,
        llm_name="yichen_invoke_tool",
        status=status,
        output=output,
        error_code=(None if status == ToolExecutionStatus.SUCCEEDED else "test.failed"),
        error_message=(
            None if status == ToolExecutionStatus.SUCCEEDED else "private failure"
        ),
        confirmation_subject=(
            "confirm browser release"
            if status == ToolExecutionStatus.CONFIRMATION_REQUIRED
            else None
        ),
        catalog_generation=1,
        catalog_hash="0" * 64,
        started_at=utc_now(),
        finished_at=utc_now(),
    )
    capture = _TraceCapture()
    XingshiRecorder(capture).record_tool_execution_result(  # type: ignore[arg-type]
        result,
        root_event=record.root_event,
    )
    return capture.records[0]


def _browser_context(
    disposition: str = "succeeded",
    *,
    schema_version: int = 2,
    receipt_ref: str = "browser-receipt-01",
) -> dict[str, object]:
    return {
        "schema_version": schema_version,
        "disposition": disposition,
        "outcome_known": disposition != "outcome_unknown",
        "receipt_ref": receipt_ref,
    }


def test_browser_diagnostic_schema_version_matches_rust_contract() -> None:
    source = (
        Path(__file__).resolve().parents[2]
        / "crates/yichen-contracts/src/browser_service.rs"
    ).read_text(encoding="utf-8")
    match = re.search(
        r"pub const BROWSER_SERVICE_SCHEMA_VERSION: u16 = (\d+);", source
    )
    assert match is not None
    assert int(match.group(1)) == 2


def _browser_gateway_result(tool_id: str, data: dict[str, object]) -> dict[str, object]:
    return {
        "call_id": "browser-call-01",
        "tool_id": tool_id,
        "status": "succeeded",
        "output": {
            "protocol_version": {"major": 0, "minor": 1},
            "trace": {"trace_id": "1" * 32, "span_id": "2" * 16},
            "command_id": "browser-command-01",
            "outcome": {"status": "succeeded", "data": data},
        },
        "task_id": None,
        "confirmation": None,
        "error": None,
        "result_bytes": 1,
    }


def _diagnose_browser_records(
    record: RunRecord,
    chronological: list[TraceRecord],
) -> dict[str, object]:
    sidecar, _, _ = _sidecar(record, tuple(reversed(chronological)))
    responder = _Responder()
    sidecar._handle_conversation_diagnostics(
        _request(record.root_event.source.external_event_id), responder
    )
    assert responder.failure is None
    assert responder.result is not None
    return responder.result


def test_conversation_diagnostics_returns_safe_latest_tool_failure() -> None:
    _, record = _record("conversation-01")
    arguments = {
        "call": {
            "tool_id": "yichen.workbench.task_submit",
            "arguments": {"goal": "PRIVATE-GOAL", "token": "PRIVATE-TOKEN"},
        }
    }
    execution_id = new_execution_id()
    invocation_id = new_invocation_id()
    tool_call_id = new_tool_call_id()
    request = ToolExecutionRequest(
        execution_id=execution_id,
        run_id=record.state.run_id,
        invocation_id=invocation_id,
        tool_call_id=tool_call_id,
        item_index=0,
        llm_name="yichen_invoke_tool",
        arguments=arguments,
        arguments_hash=canonical_json_hash(arguments),
        catalog_generation=1,
        catalog_hash="0" * 64,
    )
    confirmation = ToolExecutionResult(
        execution_id=execution_id,
        run_id=record.state.run_id,
        invocation_id=invocation_id,
        tool_call_id=tool_call_id,
        item_index=0,
        llm_name="yichen_invoke_tool",
        status=ToolExecutionStatus.CONFIRMATION_REQUIRED,
        error_code="hub.capability_confirmation_required",
        error_message="PRIVATE-OLD-ERROR",
        confirmation_subject="private confirmation subject",
        catalog_generation=1,
        catalog_hash="0" * 64,
        started_at=utc_now(),
        finished_at=utc_now(),
    )
    failed = confirmation.model_copy(
        update={
            "status": ToolExecutionStatus.FAILED,
            "error_code": "HUB-CAPABILITY-UNKNOWN",
            "error_message": "PRIVATE-ERROR C:\\PRIVATE\\trace.db",
            "output": {
                "disclosed_schema_hint": {
                    "path": "/acceptance_contract/output_schema_ref",
                    "schema": {"type": "null"},
                },
                "invocation_schema_hint": {
                    "path": "/call",
                },
                "secret": "PRIVATE-OUTPUT",
            },
        }
    )
    capture = _TraceCapture()
    recorder = XingshiRecorder(capture)  # type: ignore[arg-type]
    recorder.record_tool_execution_request(request, root_event=record.root_event)
    recorder.record_tool_execution_result(confirmation, root_event=record.root_event)
    recorder.record_tool_execution_request(
        request,
        root_event=record.root_event,
        replayed=True,
    )
    recorder.record_tool_execution_result(failed, root_event=record.root_event)
    assert [item.name for item in capture.records] == [
        "tool.execution.requested",
        "tool.execution.confirmation_required",
        "tool.execution.replayed",
        "tool.execution.failed",
    ]
    sidecar, repository, traces = _sidecar(record, tuple(reversed(capture.records)))
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(_request("conversation-01"), responder)

    assert responder.failure is None
    assert responder.result is not None
    assert repository.keys == ["native.interaction.main:conversation-01"]
    assert traces.calls == [(str(record.state.run_id), 129)]
    assert responder.result["lookup_status"] == "found"
    assert responder.result["schema_version"] == 2
    assert responder.result["source"]["generation_match"] is False
    assert responder.result["source"]["generation_policy"] == "historical_same_owner"
    assert responder.result["tools"] == [
        {
            "attempt_ordinal": 1,
            "tool_name": "yichen_invoke_tool",
            "tool_id": "yichen.workbench.task_submit",
            "request_record_count": 2,
            "result_record_count": 2,
            "replayed": True,
            "result_status": "failed",
            "error_code": "HUB-CAPABILITY-UNKNOWN",
            "safe_field_paths": [
                "/acceptance_contract/output_schema_ref",
                "/call",
            ],
        }
    ]
    assert responder.result["browser_lifecycle"] == []
    encoded = json.dumps(responder.result)
    for protected in ("PRIVATE-GOAL", "PRIVATE-TOKEN", "PRIVATE-ERROR", "PRIVATE-OUTPUT", "trace.db"):
        assert protected not in encoded


def test_conversation_diagnostics_projects_verified_browser_acquire_and_release() -> None:
    _, record = _record("conversation-browser-lifecycle")
    lease = {"lease_ref": "PRIVATE-BROWSER-LEASE", "generation": 7}
    acquire_id = new_execution_id()
    acquire_request = _browser_request_record(
        record,
        execution_id=acquire_id,
        tool_id="browser.service.browser_acquire",
        arguments={"intent": "structured_reading"},
    )
    acquire_result = _browser_result_record(
        record,
        request_record=acquire_request,
        status=ToolExecutionStatus.SUCCEEDED,
        output=_browser_gateway_result(
            "browser.service.browser_acquire",
            {
                "context": _browser_context(),
                "lease": {
                    "lease": lease,
                    "pages": [],
                    "expires_at_unix_ms": 10,
                },
            },
        ),
    )
    release_id = new_execution_id()
    release_request = _browser_request_record(
        record,
        execution_id=release_id,
        tool_id="browser.service.browser_release",
        arguments={"lease": lease, "reason": "caller_finished"},
    )
    confirmation = _browser_result_record(
        record,
        request_record=release_request,
        status=ToolExecutionStatus.CONFIRMATION_REQUIRED,
    )
    replay = _browser_request_record(
        record,
        execution_id=release_id,
        tool_id="browser.service.browser_release",
        arguments={"lease": lease, "reason": "caller_finished"},
        replayed=True,
    )
    release_result = _browser_result_record(
        record,
        request_record=replay,
        status=ToolExecutionStatus.SUCCEEDED,
        output=_browser_gateway_result(
            "browser.service.browser_release",
            {
                "context": _browser_context(),
                "cleanup": {
                    "lease": lease,
                    "disposition": "released",
                    "closed_pages": [],
                    "completed_at_unix_ms": 11,
                },
            },
        ),
    )

    result = _diagnose_browser_records(
        record,
        [
            acquire_request,
            acquire_result,
            release_request,
            confirmation,
            replay,
            release_result,
        ],
    )

    assert result["browser_lifecycle"] == [
        {
            "attempt_ordinal": 1,
            "operation": "acquire",
            "request_lease_type": "not_applicable",
            "request_generation_type": "not_applicable",
            "returned_generation_type": "integer",
            "same_observed_acquire": None,
            "service_disposition": "succeeded",
            "cleanup_disposition": None,
            "cleanup_matches_request": None,
        },
        {
            "attempt_ordinal": 2,
            "operation": "release",
            "request_lease_type": "object",
            "request_generation_type": "integer",
            "returned_generation_type": "not_applicable",
            "same_observed_acquire": True,
            "service_disposition": "succeeded",
            "cleanup_disposition": "released",
            "cleanup_matches_request": True,
        },
    ]
    tools = result["tools"]
    assert isinstance(tools, list)
    assert [item["attempt_ordinal"] for item in tools] == [1, 2]
    assert tools[1]["request_record_count"] == 2
    assert tools[1]["result_record_count"] == 2
    assert tools[1]["replayed"] is True
    assert "PRIVATE-BROWSER-LEASE" not in json.dumps(result)


def test_conversation_diagnostics_rejects_legacy_browser_context_schema() -> None:
    _, record = _record("conversation-browser-legacy-schema")
    request = _browser_request_record(
        record,
        execution_id=new_execution_id(),
        tool_id="browser.service.browser_acquire",
        arguments={"intent": "structured_reading"},
    )
    result = _diagnose_browser_records(
        record,
        [
            request,
            _browser_result_record(
                record,
                request_record=request,
                status=ToolExecutionStatus.SUCCEEDED,
                output=_browser_gateway_result(
                    "browser.service.browser_acquire",
                    {
                        "context": _browser_context(schema_version=1),
                        "lease": {
                            "lease": {
                                "lease_ref": "PRIVATE-LEGACY-LEASE",
                                "generation": 7,
                            },
                            "pages": [],
                            "expires_at_unix_ms": 10,
                        },
                    },
                ),
            ),
        ],
    )

    assert result["browser_lifecycle"][0]["service_disposition"] is None
    assert "PRIVATE-LEGACY-LEASE" not in json.dumps(result)


def test_conversation_diagnostics_accepts_maximum_rust_opaque_reference_length() -> None:
    _, record = _record("conversation-browser-reference-boundary")
    lease_ref = "L" * 192
    receipt_ref = "R" * 192
    lease = {"lease_ref": lease_ref, "generation": 9_007_199_254_740_991}
    acquire = _browser_request_record(
        record,
        execution_id=new_execution_id(),
        tool_id="browser.service.browser_acquire",
        arguments={"intent": "structured_reading"},
    )
    release = _browser_request_record(
        record,
        execution_id=new_execution_id(),
        tool_id="browser.service.browser_release",
        arguments={"lease": lease, "reason": "caller_finished"},
    )
    result = _diagnose_browser_records(
        record,
        [
            acquire,
            _browser_result_record(
                record,
                request_record=acquire,
                status=ToolExecutionStatus.SUCCEEDED,
                output=_browser_gateway_result(
                    "browser.service.browser_acquire",
                    {
                        "context": _browser_context(receipt_ref=receipt_ref),
                        "lease": {
                            "lease": lease,
                            "pages": [],
                            "expires_at_unix_ms": 9_007_199_254_740_991,
                        },
                    },
                ),
            ),
            release,
            _browser_result_record(
                record,
                request_record=release,
                status=ToolExecutionStatus.SUCCEEDED,
                output=_browser_gateway_result(
                    "browser.service.browser_release",
                    {
                        "context": _browser_context(receipt_ref=receipt_ref),
                        "cleanup": {
                            "lease": lease,
                            "disposition": "already_released",
                            "closed_pages": [],
                            "completed_at_unix_ms": 9_007_199_254_740_991,
                        },
                    },
                ),
            ),
        ],
    )

    assert [item["service_disposition"] for item in result["browser_lifecycle"]] == [
        "succeeded",
        "succeeded",
    ]
    assert result["browser_lifecycle"][1]["cleanup_matches_request"] is True
    encoded = json.dumps(result)
    assert lease_ref not in encoded
    assert receipt_ref not in encoded


def test_conversation_diagnostics_preserves_invalid_browser_generation_types() -> None:
    _, record = _record("conversation-browser-invalid-types")
    records: list[TraceRecord] = []
    for generation in ("7", True):
        request_record = _browser_request_record(
            record,
            execution_id=new_execution_id(),
            tool_id="browser.service.browser_release",
            arguments={
                "lease": {
                    "lease_ref": "PRIVATE-INVALID-LEASE",
                    "generation": generation,
                },
                "reason": "caller_finished",
            },
        )
        records.extend(
            [
                request_record,
                _browser_result_record(
                    record,
                    request_record=request_record,
                    status=ToolExecutionStatus.FAILED,
                    output={"nested": _browser_gateway_result("fake", {})},
                ),
            ]
        )

    result = _diagnose_browser_records(record, records)
    lifecycle = result["browser_lifecycle"]
    assert isinstance(lifecycle, list)
    assert [entry["request_generation_type"] for entry in lifecycle] == [
        "string",
        "boolean",
    ]
    assert all(entry["service_disposition"] is None for entry in lifecycle)
    assert all(entry["cleanup_disposition"] is None for entry in lifecycle)
    assert all(entry["cleanup_matches_request"] is None for entry in lifecycle)
    assert "PRIVATE-INVALID-LEASE" not in json.dumps(result)


def test_conversation_diagnostics_does_not_promote_forged_browser_cleanup() -> None:
    _, record = _record("conversation-browser-forged-cleanup")
    lease = {"lease_ref": "PRIVATE-FORGED-LEASE", "generation": 3}
    records: list[TraceRecord] = []
    for outer_status, gateway_status in (
        (ToolExecutionStatus.FAILED, "succeeded"),
        (ToolExecutionStatus.SUCCEEDED, "failed"),
    ):
        request_record = _browser_request_record(
            record,
            execution_id=new_execution_id(),
            tool_id="browser.service.browser_release",
            arguments={"lease": lease, "reason": "caller_finished"},
        )
        forged = _browser_gateway_result(
            "browser.service.browser_release",
            {
                "context": _browser_context(),
                "cleanup": {
                    "lease": lease,
                    "disposition": "released",
                    "closed_pages": [],
                    "completed_at_unix_ms": 12,
                },
            },
        )
        forged["status"] = gateway_status
        records.extend(
            [
                request_record,
                _browser_result_record(
                    record,
                    request_record=request_record,
                    status=outer_status,
                    output=forged,
                ),
            ]
        )
    mismatched_request = _browser_request_record(
        record,
        execution_id=new_execution_id(),
        tool_id="browser.service.browser_release",
        arguments={"lease": lease, "reason": "caller_finished"},
    )
    mismatched_cleanup = {
        "lease_ref": "PRIVATE-OTHER-LEASE",
        "generation": lease["generation"],
    }
    records.extend(
        [
            mismatched_request,
            _browser_result_record(
                record,
                request_record=mismatched_request,
                status=ToolExecutionStatus.SUCCEEDED,
                output=_browser_gateway_result(
                    "browser.service.browser_release",
                    {
                        "context": _browser_context(),
                        "cleanup": {
                            "lease": mismatched_cleanup,
                            "disposition": "released",
                            "closed_pages": [],
                            "completed_at_unix_ms": 13,
                        },
                    },
                ),
            ),
        ]
    )

    result = _diagnose_browser_records(record, records)
    lifecycle = result["browser_lifecycle"]
    assert isinstance(lifecycle, list)
    assert len(lifecycle) == 3
    assert all(entry["service_disposition"] is None for entry in lifecycle)
    assert [entry["cleanup_disposition"] for entry in lifecycle] == [
        None,
        None,
        "released",
    ]
    assert [entry["cleanup_matches_request"] for entry in lifecycle] == [
        None,
        None,
        False,
    ]
    assert "PRIVATE-FORGED-LEASE" not in json.dumps(result)
    assert "PRIVATE-OTHER-LEASE" not in json.dumps(result)


def test_conversation_diagnostics_bounds_browser_lifecycle_and_keeps_missing_history_unknown() -> None:
    _, record = _record("conversation-browser-bounded")
    records = [
        _browser_request_record(
            record,
            execution_id=new_execution_id(),
            tool_id="browser.service.browser_release",
            arguments={
                "lease": {"lease_ref": f"lease-{index}", "generation": index + 1},
                "reason": "caller_finished",
            },
        )
        for index in range(33)
    ]

    result = _diagnose_browser_records(record, records)
    lifecycle = result["browser_lifecycle"]
    assert isinstance(lifecycle, list)
    assert len(lifecycle) == 32
    assert result["trace"]["tool_records_truncated"] is True
    assert [entry["attempt_ordinal"] for entry in lifecycle] == list(range(1, 33))
    assert all(entry["same_observed_acquire"] is None for entry in lifecycle)
    assert all(entry["service_disposition"] is None for entry in lifecycle)


def test_conversation_diagnostics_only_discloses_recognized_error_codes() -> None:
    assert (
        _conversation_diagnostics_error_code("hub.capability_arguments_invalid")
        == "hub.capability_arguments_invalid"
    )
    assert (
        _conversation_diagnostics_error_code("HUB-CAPABILITY-UNKNOWN")
        == "HUB-CAPABILITY-UNKNOWN"
    )
    assert _conversation_diagnostics_error_code("PRIVATE error: C:\\trace.db") is None


def test_conversation_diagnostics_projects_bounded_failure_evidence_without_messages() -> None:
    _, record = _record("conversation-failure-01")
    failed_state = record.state.transition(HubRunStatus.RUNNING).transition(
        HubRunStatus.FAILED,
        failure_code="HUB-PROCESSOR-FAILED",
        failure_message="PRIVATE terminal detail",
    )
    failed_record = replace(record, state=failed_state)
    chronological = [
        TraceRecord(
            category=TraceCategory.ERROR,
            name="run.processor_failed",
            source_component="beichen.coordinator",
            run_id=failed_state.run_id,
            payload={
                "exception_type": "RuntimeError",
                "exception_message": "PRIVATE exception detail C:\\trace.db",
                "diagnostic_code": "beichen.conversation_history_read_failed",
                "failure_component": "conversation_history",
                "failure_stage": "runtime.conversation_history.read",
                "diagnostic_stack_fingerprint": "a" * 64,
                "origin": {
                    "module_basename": "conversation_history.py",
                    "function": "messages_for_session",
                    "line": 321,
                },
                "diagnostic_evidence_incomplete": False,
            },
        ),
        TraceRecord(
            category=TraceCategory.ERROR,
            name="run.diagnostic_required",
            source_component="beichen.coordinator",
            run_id=failed_state.run_id,
            payload={
                "failure_code": "HUB-PROCESSOR-FAILED",
                "internal_message": "PRIVATE internal detail",
            },
        ),
    ]
    sidecar, _, trace_reader = _sidecar(
        failed_record,
        tuple(reversed(chronological)),
    )
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(
        _request("conversation-failure-01"), responder
    )

    assert responder.failure is None
    assert responder.result is not None
    assert trace_reader.calls == [(str(failed_state.run_id), 129)]
    assert responder.result["failure"] == {
        "failure_code": "HUB-PROCESSOR-FAILED",
        "stage": "run.processor_failed",
        "exception_type": "RuntimeError",
        "diagnostic_code": "beichen.conversation_history_read_failed",
        "component": "conversation_history",
        "structured_stage": "runtime.conversation_history.read",
        "diagnostic_stack_fingerprint": "a" * 64,
        "origin": {
            "module_basename": "conversation_history.py",
            "function": "messages_for_session",
            "line": 321,
        },
        "origin_gap": None,
        "failure_record_count": 2,
        "truncated": False,
        "incomplete": False,
        "root_cause_gap": None,
    }
    serialized = json.dumps(responder.result)
    assert "PRIVATE" not in serialized
    assert "trace.db" not in serialized


def test_conversation_diagnostics_marks_filtered_failure_evidence_incomplete() -> None:
    _, record = _record("conversation-failure-filtered")
    failed_state = record.state.transition(HubRunStatus.RUNNING).transition(
        HubRunStatus.FAILED,
        failure_code="PRIVATE failure detail",
        failure_message="PRIVATE terminal detail",
    )
    failed_record = replace(record, state=failed_state)
    unsafe = TraceRecord(
        category=TraceCategory.ERROR,
        name="run.processor_failed",
        source_component="beichen.coordinator",
        run_id=failed_state.run_id,
        payload={"exception_type": "PRIVATE.Error"},
    )
    sidecar, _, _ = _sidecar(failed_record, (unsafe,))
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(
        _request("conversation-failure-filtered"), responder
    )

    assert responder.result is not None
    assert responder.result["failure"] == {
        "failure_code": None,
        "stage": "run.processor_failed",
        "exception_type": None,
        "diagnostic_code": None,
        "component": None,
        "structured_stage": None,
        "diagnostic_stack_fingerprint": None,
        "origin": None,
        "origin_gap": "first_party_origin_unavailable",
        "failure_record_count": 1,
        "truncated": False,
        "incomplete": True,
        "root_cause_gap": "failure_code_unavailable",
    }


def test_conversation_diagnostics_bounds_failure_records_with_the_trace_page() -> None:
    _, record = _record("conversation-failure-bounded")
    failed_state = record.state.transition(HubRunStatus.RUNNING).transition(
        HubRunStatus.FAILED,
        failure_code="HUB-PROCESSOR-FAILED",
        failure_message="private",
    )
    failed_record = replace(record, state=failed_state)
    newest_stage = TraceRecord(
        category=TraceCategory.ERROR,
        name="run.processor_failed",
        source_component="beichen.coordinator",
        run_id=failed_state.run_id,
        payload={"exception_type": "RuntimeError"},
    )
    supplementary = tuple(
        TraceRecord(
            category=TraceCategory.ERROR,
            name="run.diagnostic_required",
            source_component="beichen.coordinator",
            run_id=failed_state.run_id,
            payload={"failure_code": "HUB-PROCESSOR-FAILED"},
        )
        for _ in range(128)
    )
    sidecar, _, _ = _sidecar(failed_record, (newest_stage, *supplementary))
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(
        _request("conversation-failure-bounded"), responder
    )

    assert responder.result is not None
    assert responder.result["failure"]["failure_record_count"] == 128
    assert responder.result["failure"]["truncated"] is True
    assert responder.result["failure"]["incomplete"] is True


@pytest.mark.parametrize("case", ["other_run", "old_invocation", "other_source", "legacy_result", "truncated"])
def test_conversation_diagnostics_does_not_infer_workbench_send_outcome_unknown(case) -> None:
    request_id = "conversation-workbench-send-unrelated"
    _, record = _record(request_id)
    invocation_id = new_invocation_id()
    failed = record.state.transition(HubRunStatus.RUNNING).transition(
        HubRunStatus.FAILED, current_invocation_id=invocation_id,
        failure_code="HUB-AGENT-PROTOCOL-INVALID", failure_message="private",
    )
    marker = TraceRecord(
        category=TraceCategory.TOOL_RESULT if case == "legacy_result" else TraceCategory.ERROR,
        name="tool.execution.uncertain" if case == "legacy_result" else "agent.workbench_send_outcome_unknown",
        source_component="beichen.capability_executor" if case in {"legacy_result", "other_source"} else "beichen.agent_runner",
        run_id=_record("other-run")[1].state.run_id if case == "other_run" else failed.run_id,
        invocation_id=new_invocation_id() if case == "old_invocation" else invocation_id,
        tool_call_id=new_tool_call_id(),
        payload={"execution_id": new_execution_id(), "llm_name": "workbench_send",
                 "status": "uncertain", "error_code": "HUB-CAPABILITY-EXECUTION-UNCERTAIN"},
    )
    later_rows = tuple(
        TraceRecord(category=TraceCategory.ERROR, name="run.diagnostic_required",
                    source_component="beichen.coordinator", run_id=failed.run_id, payload={})
        for _ in range(128)
    ) if case == "truncated" else ()
    sidecar, _, _ = _sidecar(replace(record, state=failed), (*later_rows, marker))
    response = _Responder()
    sidecar._handle_conversation_diagnostics(_request(request_id), response)

    assert response.failure is None
    failure = response.result["failure"]
    assert failure["stage"] is None
    assert failure["root_cause_gap"] == "failure_stage_unavailable"
    assert failure["incomplete"] is True and failure["truncated"] is (case == "truncated")


@pytest.mark.parametrize(
    ("status", "failure_code", "stage"),
    [
        (HubRunStatus.FAILED, "HUB-AGENT-PROTOCOL-INVALID", "agent.protocol_invalid"),
        (HubRunStatus.TIMED_OUT, "HUB-LLM-INVOCATION-TIMEOUT", "run.timed_out"),
    ],
)
def test_conversation_diagnostics_does_not_project_exception_class_for_non_exception_stages(
    status: HubRunStatus,
    failure_code: str,
    stage: str,
) -> None:
    _, record = _record(f"conversation-{status.value}-class")
    terminal_state = record.state.transition(HubRunStatus.RUNNING).transition(
        status,
        failure_code=failure_code,
        failure_message="private",
    )
    terminal_record = replace(record, state=terminal_state)
    misleading = TraceRecord(
        category=TraceCategory.ERROR,
        name=stage,
        source_component="beichen.coordinator",
        run_id=terminal_state.run_id,
        payload={"exception_type": "MisleadingError"},
    )
    sidecar, _, _ = _sidecar(terminal_record, (misleading,))
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(
        _request(record.root_event.source.external_event_id), responder
    )

    assert responder.result is not None
    assert responder.result["failure"]["stage"] == stage
    assert responder.result["failure"]["exception_type"] is None
    assert responder.result["failure"]["incomplete"] is True


@pytest.mark.parametrize(
    ("flow", "request_id", "expected_key"),
    [
        ("message", "conversation-01", "native.interaction.main:conversation-01"),
        (
            "interaction",
            "interaction-01",
            "native.interaction.main:interaction:interaction-01",
        ),
    ],
)
def test_conversation_diagnostics_resolves_both_canonical_flows(
    flow: str,
    request_id: str,
    expected_key: str,
) -> None:
    _, record = _record(
        "conversation-01",
        interaction_id="interaction-01" if flow == "interaction" else None,
    )
    sidecar, repository, _ = _sidecar(record)
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(
        _request(request_id, flow=flow),
        responder,
    )

    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["lookup_status"] == "found"
    assert repository.keys == [expected_key]


@pytest.mark.parametrize(
    ("owner", "workspace", "source_adapter", "source_instance"),
    [
        ("person-other", "workspace-01", None, None),
        ("person-01", "workspace-other", None, None),
        ("person-01", "workspace-01", "foreign-adapter", None),
        ("person-01", "workspace-01", None, "foreign-instance"),
    ],
)
def test_conversation_diagnostics_scope_mismatch_is_indistinguishable_from_missing(
    owner: str,
    workspace: str,
    source_adapter: str | None,
    source_instance: str | None,
) -> None:
    _, record = _record("conversation-01")
    if source_adapter is not None or source_instance is not None:
        root = record.root_event.model_copy(
            update={
                "source": record.root_event.source.model_copy(
                    update={
                        "adapter": source_adapter or record.root_event.source.adapter,
                        "instance_id": (
                            source_instance or record.root_event.source.instance_id
                        ),
                    }
                )
            }
        )
        record = RunRecord(
            state=record.state,
            root_event=root,
            trigger_event=root,
            scheduling_key=record.scheduling_key,
        )
    sidecar, _, traces = _sidecar(record)
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(
        _request("conversation-01", owner=owner, workspace=workspace),
        responder,
    )

    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["lookup_status"] == "not_found"
    assert responder.result["run_id"] is None
    assert responder.result["schema_version"] == 2
    assert responder.result["browser_lifecycle"] == []
    assert traces.calls == []


def test_conversation_diagnostics_not_found_is_explicit_and_does_not_read_trace() -> None:
    sidecar, _, traces = _sidecar(None)
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(_request("missing-01"), responder)

    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["lookup_status"] == "not_found"
    assert responder.result["schema_version"] == 2
    assert responder.result["trace"]["truncated"] is None
    assert responder.result["tools"] == []
    assert responder.result["browser_lifecycle"] == []
    assert traces.calls == []


def test_journal_mutation_diagnostics_use_real_recorder_and_current_owner_guard() -> None:
    _, record = _record('conversation-journal-empty')
    arguments = {'dataset': 'weekly_journals', 'action': 'create', 'source_refs': [],
        'reason': 'PRIVATE-REASON', 'payload': {'content': 'PRIVATE-JOURNAL'}}
    request = ToolExecutionRequest(run_id=record.state.run_id, invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(), item_index=0, capability_id='beichen.xingshi.mutate_business',
        llm_name='xingshi_mutate_business', arguments=arguments,
        arguments_hash=canonical_json_hash(arguments), catalog_generation=1, catalog_hash='0' * 64)
    result = ToolExecutionResult(execution_id=request.execution_id, run_id=request.run_id,
        invocation_id=request.invocation_id, tool_call_id=request.tool_call_id, item_index=0,
        capability_id=request.capability_id, llm_name=request.llm_name, status=ToolExecutionStatus.SUCCEEDED,
        output={'dataset': 'weekly_journals', 'action': 'create', 'disposition': 'created',
            'record_id': 'PRIVATE-ID', 'mutation_id': 'PRIVATE-MUTATION'},
        catalog_generation=1, catalog_hash='0' * 64, started_at=utc_now(), finished_at=utc_now())
    capture = _TraceCapture()
    recorder = XingshiRecorder(capture)  # type: ignore[arg-type]
    recorder.record_tool_execution_request(request, root_event=record.root_event)
    recorder.record_tool_execution_result(result, root_event=record.root_event)
    sidecar, _, _ = _sidecar(record, tuple(reversed(capture.records)))
    responder = _Responder()
    sidecar._handle_conversation_diagnostics(_request('conversation-journal-empty'), responder)
    assert responder.failure is None
    assert responder.result['journal_mutations'][0]['explicit_empty_source_refs_succeeded'] is True
    assert 'PRIVATE-' not in json.dumps(responder.result)
    wrong_owner = _Responder()
    sidecar._handle_conversation_diagnostics(_request('conversation-journal-empty', owner='other-owner'), wrong_owner)
    assert wrong_owner.result['lookup_status'] == 'not_found'
    assert wrong_owner.result['journal_mutations'] == []
