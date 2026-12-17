from __future__ import annotations

import json
from http import HTTPStatus
from types import SimpleNamespace

import pytest

from core.beichen_hub import RuntimeStateConfig, RuntimeStateService, XingshiConfig
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionCallerBinding, ToolExecutionOriginKind
from core.beichen_hub.contracts import (
    ToolExecutionRequest, ToolExecutionResult, ToolExecutionStatus, TraceCategory, TraceRecord,
    canonical_json_hash, new_execution_id, new_invocation_id, new_run_id, new_tool_call_id, new_trace_record_id, utc_now,
)
from core.beichen_hub.native_frontend import NativePseudoFrontend
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.tool_flow_diagnostics import read_tool_flow
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder


@pytest.fixture
def stores(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "trace")))
    state.start()
    evidence.start()
    trace = evidence.trace_repository
    recorder = XingshiRecorder(trace)
    try:
        yield SimpleNamespace(state=state, trace=trace, recorder=recorder, evidence=evidence)
    finally:
        evidence.stop()
        state.stop()


def _request(tool, name, arguments, *, run=None, invocation=None):
    return ToolExecutionRequest(run_id=run or new_run_id(), invocation_id=invocation or new_invocation_id(),
        tool_call_id=new_tool_call_id(), provider_call_id="PRIVATE-PROVIDER-CALL", item_index=0,
        capability_id=tool, llm_name=name, arguments=arguments, arguments_hash=canonical_json_hash(arguments),
        catalog_generation=3, catalog_hash="a" * 64)


def _record(stores, request, *, parent=None, error_code=None):
    binding = None if parent is None else ToolExecutionCallerBinding(origin_kind=ToolExecutionOriginKind.ABILITY_PROTOCOL,
        run_id=request.run_id, invocation_id=request.invocation_id, source_adapter="synthetic",
        source_instance_id="PRIVATE-INSTANCE", parent_operation_id=parent, protocol_invocation_id="PRIVATE-PROTOCOL",
        protocol_node_id="PRIVATE-NODE")
    stores.state.tool_executions.reserve(request, binding=binding)
    stores.recorder.record_tool_execution_request(request, root_event=None)
    status = ToolExecutionStatus.FAILED if error_code else ToolExecutionStatus.SUCCEEDED
    now = utc_now()
    result = ToolExecutionResult(execution_id=request.execution_id, run_id=request.run_id,
        invocation_id=request.invocation_id, tool_call_id=request.tool_call_id,
        item_index=request.item_index, capability_id=request.capability_id, llm_name=request.llm_name,
        status=status, error_code=error_code, error_message="PRIVATE-ERROR-BODY" if error_code else None,
        output={"text": "PRIVATE-RESULT"}, catalog_generation=request.catalog_generation,
        catalog_hash=request.catalog_hash, started_at=now, finished_at=now)
    stores.state.tool_executions.complete(request, result)
    stores.recorder.record_tool_execution_result(result, root_event=None)
    done, asked = stores.trace.latest_for_run(request.run_id, limit=2)
    assert done.tool_call_id == asked.tool_call_id == request.tool_call_id
    return asked, done


def _flow(stores, trace_id):
    return read_tool_flow(trace_id, read_trace=stores.trace.get_tool_flow_trace,
                          read_request=stores.state.tool_executions.read_tool_flow_request)


def test_safe_flow_reports_actual_parent_and_actions_without_reading_or_writing_results(stores, monkeypatch):
    parent = _request("beichen.sequence.run_protocol", "beichen_sequence_run_protocol",
        {"protocol_id": "beichen.data_chart.design", "input": {"request": {"action": "submit"}}})
    parent_asked, _ = _record(stores, parent)
    child = _request("beichen.data_chart.design_stage", "data_chart_design_stage", {
        "request": {"action": "submit", "title": "PRIVATE-TEXT", "url": "https://secret.invalid/media",
                    "api_key": "PRIVATE-CREDENTIAL", "path": "C:\\Users\\private\\image.png"},
        "parent_operation_id": new_execution_id(),
    }, run=parent.run_id, invocation=parent.invocation_id)
    asked, done = _record(stores, child, parent=parent.execution_id, error_code="private.provider_secret")
    counts = lambda: (stores.state._database.read_one("SELECT total_changes()")[0],
                      len(stores.trace.latest_for_run(parent.run_id, limit=10)))
    before = counts()

    def no_result(*_args):
        pytest.fail("Safe flow must not decode the stored tool result body")

    monkeypatch.setattr(stores.state.tool_executions, "_decode_result", no_result)
    projection = _flow(stores, done.trace_record_id)
    assert projection == {
        "schema_version": 1, "lookup_status": "found", "phase": "result",
        "trace_record_id": done.trace_record_id, "run_id": child.run_id, "invocation_id": child.invocation_id,
        "tool_call_id": child.tool_call_id, "execution_id": child.execution_id,
        "tool_ref": "beichen.data_chart.design_stage", "request_evidence": "verified",
        "requested_target": "beichen.data_chart.design_stage", "requested_action": "submit",
        "parent_execution_id": parent.execution_id, "result_status": "failed", "error_code": "other",
    }
    request_flow = _flow(stores, asked.trace_record_id)
    parent_flow = _flow(stores, parent_asked.trace_record_id)
    assert request_flow["phase"] == "requested" and request_flow["result_status"] is None
    assert parent_flow["requested_target"] == "beichen.data_chart.design" and parent_flow["requested_action"] == "submit"
    assert parent_flow["parent_execution_id"] is None
    exported = json.dumps([projection, request_flow, parent_flow])
    for private in ("PRIVATE-", "secret.invalid", "provider_secret", child.arguments_hash, child.arguments["parent_operation_id"]):
        assert private not in exported
    assert counts() == before


def test_tool_flow_rejects_misbound_parent_and_request_and_does_not_guess_old_records(stores):
    parent = _request("beichen.sequence.run_protocol", "beichen_sequence_run_protocol",
        {"protocol_id": "beichen.media.reading", "input": {"purpose": "video_brief"}})
    _record(stores, parent)
    request = _request("beichen.multimedia.read_segments", "multimedia_read_segments", {"cursor": "PRIVATE-CURSOR"})
    asked, done = _record(stores, request, parent=parent.execution_id, error_code="HUB-CAPABILITY-ARGUMENTS-INVALID")
    projection = _flow(stores, done.trace_record_id)
    assert projection["requested_action"] == "read_segments_page"
    assert projection["error_code"] == "HUB-CAPABILITY-ARGUMENTS-INVALID"
    assert projection["parent_execution_id"] is None
    for change in ({"run_id": new_run_id()}, {"invocation_id": new_invocation_id()}, {"tool_call_id": new_tool_call_id()},
                   {"payload": {**asked.payload, "execution_id": new_execution_id()}}):
        detached = asked.model_copy(update={"trace_record_id": new_trace_record_id(), **change})
        stores.trace.save(detached)
        unknown = _flow(stores, detached.trace_record_id)
        assert unknown["request_evidence"] == "unknown"
        assert unknown["requested_target"] is unknown["requested_action"] is unknown["parent_execution_id"] is None
    for other in (TraceRecord(category=TraceCategory.MODEL_OUTPUT, name="private", source_component="beichen.capability_executor",
                              payload={"text": "PRIVATE-CONTENT"}),
                  asked.model_copy(update={"trace_record_id": new_trace_record_id(), "payload": {"text": "x" * 70000}})):
        stores.trace.save(other)
        assert _flow(stores, other.trace_record_id) == {"schema_version": 1, "lookup_status": "unknown"}


def test_oversized_and_unlisted_requests_never_add_argument_evidence(stores, monkeypatch):
    request = _request("beichen.describe_capability", "beichen_describe_capability",
        {"target_kind": "ability_protocol", "name": "beichen.media.reading", "private": "x" * (2 * 1024 * 1024)})
    asked, _ = _record(stores, request)
    projection = _flow(stores, asked.trace_record_id)
    assert projection["request_evidence"] == "unknown" and projection["requested_target"] is None
    private = _request("private.other", "private_other", {"name": "beichen.media.reading"})
    private_asked, _ = _record(stores, private)

    def no_lookup(**_kwargs):
        pytest.fail("unlisted tool must not inspect arguments")

    monkeypatch.setattr(stores.state.tool_executions, "read_tool_flow_request", no_lookup)
    projection = _flow(stores, private_asked.trace_record_id)
    assert projection["tool_ref"] is None and projection["request_evidence"] == "unknown"
    assert "private_other" not in json.dumps(projection)


def test_local_trace_opt_in_preserves_existing_auth_and_default_response(stores, monkeypatch):
    request = _request("beichen.describe_capability", "beichen_describe_capability",
                       {"target_kind": "ability_protocol", "name": "beichen.media.reading"})
    asked, _ = _record(stores, request)
    frontend = object.__new__(NativePseudoFrontend)
    frontend.host, frontend.access_token = "127.0.0.1", "fixture-token"
    frontend.application = SimpleNamespace(runtime_state=stores.state,
        xingshi_graph=SimpleNamespace(trace_repository=stores.trace, get_trace=stores.trace.get))
    replies = []
    monkeypatch.setattr(frontend, "_json", lambda _handler, payload, status=HTTPStatus.OK: replies.append((status, payload)))

    def get(query, *, token="fixture-token", peer="127.0.0.1", headers=None):
        frontend._dispatch(SimpleNamespace(path="/api/trace?" + query, client_address=(peer, 10),
            headers={"X-Yichen-Embed-Token": token, **(headers or {})}), "GET")
        return replies[-1]

    trace = f"trace_record_id={asked.trace_record_id}"
    status, value = get(trace + "&view=tool_flow")
    assert status == HTTPStatus.OK and value["requested_target"] == "beichen.media.reading"
    assert value["requested_action"] == "describe" and "record" not in value
    assert get(trace)[1] == {"record": asked.model_dump(mode="json")}
    assert get(trace + "&view=tool_flow", token="")[0] == HTTPStatus.UNAUTHORIZED
    assert get(trace + "&view=tool_flow", peer="192.0.2.1")[0] == HTTPStatus.FORBIDDEN
    assert get(trace + "&view=tool_flow", headers={"Forwarded": "for=127.0.0.1"})[0] == HTTPStatus.FORBIDDEN
    assert get(trace + "&view=tool_flow&view=")[0] == HTTPStatus.BAD_REQUEST
    assert get("view=tool_flow")[0] == HTTPStatus.BAD_REQUEST
