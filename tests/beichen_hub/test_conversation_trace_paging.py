from __future__ import annotations

import json
from collections import defaultdict
from contextlib import contextmanager
from dataclasses import replace
from datetime import timedelta
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    HubRunStatus, SubmissionResult, ToolExecutionRequest, ToolExecutionResult,
    ToolExecutionStatus, TraceCategory, TraceRecord, canonical_json_hash,
    new_invocation_id, new_run_id, new_tool_call_id, utc_now,
)
from core.beichen_hub.conversation_trace_diagnostics import summarize_trace_pages
from core.beichen_hub.xingshi_graph.codec import PayloadCodec
from core.beichen_hub.xingshi_graph.prompt_snapshot_repository import SQLitePromptSnapshotRepository
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.beichen_hub.xingshi_graph.schema import TRACE_MIGRATIONS, TRACE_SCHEMA, TRACE_SCHEMA_VERSION
from core.beichen_hub.xingshi_graph.service import XingshiGraphService
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase
from core.beichen_hub.xingshi_graph.trace_repository import SQLiteTraceRepository
from tests.beichen_hub.test_conversation_diagnostics import _record, _request, _Responder, _sidecar


_DEFAULT_OUTPUT = object()


@contextmanager
def trace_harness(directory: Path, *, tracked: bool = True):
    database = SQLiteDatabase(directory / "trace.sqlite3", schema_name="full_trace",
        schema_sql=TRACE_SCHEMA, supported_schema_version=TRACE_SCHEMA_VERSION,
        migrations=TRACE_MIGRATIONS, busy_timeout_ms=200)
    database.start()
    codec = PayloadCodec()
    repository = SQLiteTraceRepository(database, codec)
    recorder = XingshiRecorder(repository)
    _, record = _record("conversation-trace-original")
    sidecar, _, _ = _sidecar(record)
    graph = object.__new__(XingshiGraphService)
    graph.trace_repository = repository
    sidecar.application.xingshi_graph = graph
    if tracked:
        recorder.record_submission(record.root_event, SubmissionResult(
            event_id=record.root_event.event_id, run_id=record.state.run_id,
            accepted=True, scheduled=True, current_status=HubRunStatus.QUEUED))
    harness = SimpleNamespace(database=database, codec=codec, repository=repository,
        recorder=recorder, record=record, sidecar=sidecar,
        snapshots=SQLitePromptSnapshotRepository(database, codec, repository))
    try:
        yield harness
    finally:
        database.stop()


def record_pair(harness, index: int = 0, *, arguments=None, output=_DEFAULT_OUTPUT,
                status=ToolExecutionStatus.SUCCEEDED, replayed=False):
    arguments = arguments if arguments is not None else {"index": index, "text": "PRIVATE-ARGUMENT"}
    output = output if output is not _DEFAULT_OUTPUT else {"index": index, "text": "PRIVATE-RESULT"}
    request = ToolExecutionRequest(run_id=harness.record.state.run_id,
        invocation_id=new_invocation_id(), tool_call_id=new_tool_call_id(),
        item_index=0, capability_id="test.safe_reader", llm_name="safe_reader",
        arguments=arguments, arguments_hash=canonical_json_hash(arguments),
        catalog_generation=1, catalog_hash="0" * 64)
    result = ToolExecutionResult(execution_id=request.execution_id, run_id=request.run_id,
        invocation_id=request.invocation_id, tool_call_id=request.tool_call_id,
        item_index=0, capability_id=request.capability_id, llm_name=request.llm_name,
        status=status, output=output, result_bytes=len(json.dumps(output).encode()),
        error_code="test.failed" if status != ToolExecutionStatus.SUCCEEDED else None,
        error_message="PRIVATE-ERROR" if status != ToolExecutionStatus.SUCCEEDED else None,
        catalog_generation=1, catalog_hash="0" * 64, started_at=utc_now(), finished_at=utc_now())
    harness.recorder.record_tool_execution_request(request, root_event=harness.record.root_event)
    if replayed:
        harness.recorder.record_tool_execution_request(request, root_event=harness.record.root_event, replayed=True)
    harness.recorder.record_tool_execution_result(result, root_event=harness.record.root_event)
    return request, result


def diagnose(harness, *, category="tools", cursor=None, owner="person-01", workspace="workspace-01", flow="message"):
    request = _request("conversation-trace-original", owner=owner, workspace=workspace, flow=flow)
    request = replace(request, operation="beichen.conversation.trace", payload={
        **request.payload, "category": category, "cursor": cursor})
    responder = _Responder()
    harness.sidecar._handle_conversation_diagnostics(request, responder, paged=True)
    return responder


def page(harness, **kwargs):
    response = diagnose(harness, **kwargs)
    assert response.failure is None, response.failure
    assert response.result is not None
    assert "PRIVATE-" not in json.dumps(response.result)
    assert len(json.dumps(response.result).encode("utf-8")) < 64_000
    return response.result


def populate_long_run(harness):
    pairs = [record_pair(harness, index, replayed=index == 0) for index in range(40)]
    for index in range(160):
        harness.repository.save(TraceRecord(category=TraceCategory.RUNTIME_EVENT,
            name="runtime.noise", source_component="test", run_id=harness.record.state.run_id,
            payload={"sequence": index, "private_text": "PRIVATE-NOISE"}))
    return pairs


def collect_pages(harness, category="tools"):
    pages, cursor = [], None
    for _ in range(100):
        value = page(harness, category=category, cursor=cursor)
        pages.append(value)
        cursor = value["page"]["next_cursor"]
        if cursor is None:
            return pages
    raise AssertionError("bounded fixture unexpectedly exceeded 100 pages")


def test_real_recorder_hashes_canonical_unicode_domains_and_no_private_expansion(tmp_path):
    with trace_harness(tmp_path) as harness:
        arguments = {"z": "\u6613\u8fb0\U0001f600", "a": [1, "PRIVATE-ARGUMENT"]}
        output = {"z": "\u7ed3\u679c", "a": {"secret": "PRIVATE-RESULT"}}
        original, returned = record_pair(harness, arguments=arguments, output=output)
        same, _ = record_pair(harness, arguments={"a": arguments["a"], "z": arguments["z"]},
            output={"a": output["a"], "z": output["z"]})
        changed, _ = record_pair(harness, arguments={**arguments, "a": [2]}, output={**output, "a": 2})
        record_pair(harness, status=ToolExecutionStatus.FAILED, output=None)
        value = page(harness)["page"]
        records = value["records"]
        assert records[0]["arguments_sha256"] == canonical_json_hash(arguments) == original.arguments_hash
        assert records[1]["result_sha256"] == canonical_json_hash(returned.output)
        assert same.arguments_hash == original.arguments_hash != changed.arguments_hash
        assert records[2]["arguments_sha256"] == records[0]["arguments_sha256"]
        assert records[3]["result_sha256"] == records[1]["result_sha256"]
        assert records[4]["arguments_sha256"] != records[0]["arguments_sha256"]
        assert records[5]["result_sha256"] != records[1]["result_sha256"]
        assert records[0]["hash_scope"] == "tool_request.arguments"
        assert records[1]["hash_scope"] == "tool_result.output"
        assert records[-1]["result_status"] == "failed"
        assert records[-1]["result_sha256"] == canonical_json_hash(None)
        assert value["coverage"]["hashes_complete"] is True
        assert all(row["hash_version"] == "canonical-json-sha256-v1" for row in records)
        # The v2 reader remains a latest-summary contract, now with original hashes.
        latest = harness.repository.latest_for_run(harness.record.state.run_id, limit=129)
        from core.beichen_hub.sidecar_application import _conversation_diagnostics_projection
        old = _conversation_diagnostics_projection(flow="message", record=harness.record,
            source_event=harness.record.root_event, current_worker_generation=9, records=latest)
        assert old["schema_version"] == 2 and old["trace"]["record_limit"] == 128
        assert old["progress"]["tools"][0]["arguments_sha256"] == original.arguments_hash


def test_keyset_reads_early_tools_replays_and_pairs_across_pages_not_ordinals(tmp_path):
    with trace_harness(tmp_path) as harness:
        populate_long_run(harness)
        values = collect_pages(harness)
        assert [len(value["page"]["records"]) for value in values] == [32, 32, 17]
        records = [record for value in values for record in value["page"]["records"]]
        assert len({record["row_number"] for record in records}) == 81
        assert [record["row_number"] for record in records] == sorted(record["row_number"] for record in records)
        assert values[0]["page"]["coverage"]["complete"] is False
        assert values[-1]["page"]["coverage"]["complete"] is True
        assert values[-1]["page"]["coverage"]["hashes_complete"] is True
        assert values[0]["page"]["records"][-1]["execution_ref_sha256"] == values[1]["page"]["records"][0]["execution_ref_sha256"]
        grouped = defaultdict(list)
        for record in records:
            assert "attempt_ordinal" not in record
            grouped[record["execution_ref_sha256"]].append(record)
        assert sorted(len(group) for group in grouped.values()) == [2] * 39 + [3]
        assert sum(record["replayed"] for record in records) == 1
        assert len({record["tool_call_ref_sha256"] for record in records}) == 40


def test_watermark_ignores_append_but_new_scan_sees_it_and_scope_is_signed(tmp_path):
    with trace_harness(tmp_path) as harness:
        populate_long_run(harness)
        first = page(harness)["page"]
        cursor = first["next_cursor"]
        record_pair(harness, 99)
        second = page(harness, cursor=cursor)["page"]
        final = page(harness, cursor=second["next_cursor"])["page"]
        assert final["watermark"] == first["watermark"]
        assert final["coverage"]["records_seen"] == 81
        assert final["coverage"]["complete"] is True
        assert collect_pages(harness)[-1]["page"]["coverage"]["records_seen"] == 83
        for scope in (["other-owner", "workspace-01", "conversation-trace-original", "message"],
                      ["person-01", "other-workspace", "conversation-trace-original", "message"],
                      ["person-01", "workspace-01", "another-request", "message"]):
            with pytest.raises(ValueError, match="cursor_invalid"):
                harness.repository.diagnostic_page_for_run(harness.record.state.run_id,
                    scope=scope, category="tools", cursor=cursor)
        assert diagnose(harness, cursor=cursor, category="model").failure == ("beichen.conversation_trace_cursor_invalid", False)
        assert diagnose(harness, cursor=cursor[:-1] + ("0" if cursor[-1] != "0" else "1")).failure == ("beichen.conversation_trace_cursor_invalid", False)
        assert page(harness, owner="foreign-owner", cursor=cursor)["lookup_status"] == "not_found"


def test_consumer_missing_duplicate_reordered_or_cross_snapshot_pages_never_complete(tmp_path):
    with trace_harness(tmp_path) as harness:
        populate_long_run(harness)
        values = collect_pages(harness)
        summary = summarize_trace_pages(values)
        assert summary["complete_metadata"] is True
        assert summary["complete_tool_hashes"] is True
        assert len(summary["records"]) == 81
        assert summarize_trace_pages(values[:1])["complete_metadata"] is False
        for incomplete in (values[1:], [values[0], values[2]], [values[0], values[0], values[1]],
                           [values[1], values[0], values[2]]):
            with pytest.raises(ValueError, match="page_chain_incomplete"):
                summarize_trace_pages(incomplete)
        record_pair(harness, 99)
        new_values = collect_pages(harness)
        with pytest.raises(ValueError, match="page_chain_incomplete"):
            summarize_trace_pages([values[0], *new_values[1:]])


def test_cursor_expiry_and_run_binding(tmp_path, monkeypatch):
    with trace_harness(tmp_path) as harness:
        populate_long_run(harness)
        cursor = page(harness)["page"]["next_cursor"]
        with pytest.raises(ValueError, match="cursor_invalid"):
            harness.repository.diagnostic_page_for_run("run-another", scope=["person-01", "workspace-01",
                "conversation-trace-original", "message"], category="tools", cursor=cursor)
        import core.beichen_hub.xingshi_graph.trace_paging as paging
        now = paging.time.time()
        monkeypatch.setattr(paging.time, "time", lambda: now + 3601)
        assert diagnose(harness, cursor=cursor).failure == ("beichen.conversation_trace_cursor_invalid", False)


def test_cursor_survives_owned_database_reopen_and_global_row_gaps_are_not_loss(tmp_path):
    with trace_harness(tmp_path) as harness:
        other_run = new_run_id()
        for index in range(20):
            record_pair(harness, index)
            harness.repository.save(TraceRecord(category=TraceCategory.TOOL_CALL,
                name="tool.execution.requested", source_component="test", run_id=other_run,
                payload={"private": "PRIVATE-OTHER"}))
        first = page(harness)["page"]
        harness.database.stop()
        harness.database.start()
        last = page(harness, cursor=first["next_cursor"])["page"]
        assert last["coverage"]["complete"] is True
        assert last["coverage"]["records_seen"] == 40
        assert last["coverage"]["gap_reasons"] == []
        assert any(b["row_number"] - a["row_number"] > 1
            for a, b in zip(first["records"], first["records"][1:]))


def test_deletion_gaps_do_not_confuse_other_run_row_numbers_or_claim_complete(tmp_path):
    with trace_harness(tmp_path) as harness:
        populate_long_run(harness)
        first = page(harness)["page"]
        with harness.database.transaction() as connection:
            connection.execute("DELETE FROM trace_records WHERE row_number=?", (first["records"][0]["row_number"],))
        middle = page(harness, cursor=first["next_cursor"])["page"]
        final = page(harness, cursor=middle["next_cursor"])["page"]
        assert final["coverage"]["complete"] is False
        assert set(final["coverage"]["gap_reasons"]) == {"retained_records_removed", "count_changed"}
        assert final["coverage"]["hashes_complete"] is False
        assert final["coverage"]["removed_records"] == 1


def test_real_prompt_cleanup_keeps_category_gap_and_not_fake_empty_history(tmp_path):
    with trace_harness(tmp_path) as harness:
        from tests.beichen_hub.test_prompt_snapshot_retention import SnapshotFactory
        evidence = SimpleNamespace(prompt_snapshots=harness.snapshots)
        factory = SnapshotFactory(evidence, tmp_path)
        snapshot = factory.make(run_id=harness.record.state.run_id, created_at=utc_now() - timedelta(days=10))
        harness.snapshots.save(snapshot)
        assert page(harness, category="prompts")["page"]["coverage"]["complete"] is True
        harness.snapshots.cleanup(retention_days=1)
        prompt = page(harness, category="prompts")["page"]
        assert prompt["records"] == [] and prompt["coverage"]["complete"] is False
        assert prompt["coverage"]["gap_reasons"] == ["retained_records_removed"]
        assert page(harness, category="tools")["page"]["coverage"]["complete"] is True
        assert page(harness, category="model")["page"]["coverage"]["complete"] is True


def test_old_hash_nulls_and_untracked_history_stay_unknown(tmp_path):
    with trace_harness(tmp_path, tracked=False) as harness:
        harness.repository.save(TraceRecord(category=TraceCategory.TOOL_CALL,
            name="tool.execution.requested", source_component="test", run_id=harness.record.state.run_id,
            tool_call_id=new_tool_call_id(), payload={"execution_id": "execution-old", "llm_name": "safe_reader"}))
        harness.recorder.record_submission(harness.record.root_event, SubmissionResult(
            event_id=harness.record.root_event.event_id, run_id=harness.record.state.run_id,
            accepted=True, duplicate=True, current_status=HubRunStatus.QUEUED))
        value = page(harness)["page"]
        assert value["records"][0]["arguments_sha256"] is None
        assert value["records"][0]["hash_version"] is None
        assert value["coverage"]["gap_reasons"] == ["untracked_history"]
        assert value["coverage"]["hashes_complete"] is False


def test_large_model_payload_is_metadata_only_and_budget_is_bounded(tmp_path):
    with trace_harness(tmp_path) as harness:
        harness.repository.save(TraceRecord(category=TraceCategory.MODEL_OUTPUT,
            name="model.output.adapted", source_component="test", run_id=harness.record.state.run_id,
            payload={"private": "PRIVATE-MODEL" * 10000}))
        value = page(harness, category="model")["page"]
        assert value["records"][0]["payload_status"] == "omitted_size"
        assert value["records"][0]["record_payload_sha256"] is not None
        assert value["decoded_bytes"] == 0
        assert value["coverage"]["omitted_payload_records"] == 1
        assert value["coverage"]["hashes_complete"] is None


def test_v2_schema_upgrade_does_not_backfill_hashes_or_run_origins(tmp_path):
    path = tmp_path / "trace.sqlite3"
    # Freeze the actual v2 prefix, including its durable terminal-result table.
    from core.beichen_hub.xingshi_graph.schema import TRACE_DIAGNOSTICS_SCHEMA
    old_database = SQLiteDatabase(path, schema_name="full_trace",
        schema_sql=TRACE_SCHEMA.split(TRACE_DIAGNOSTICS_SCHEMA, 1)[0],
        supported_schema_version=2, busy_timeout_ms=200)
    old_database.start()
    _, old_run = _record("conversation-pre-diagnostics")
    old = TraceRecord(category=TraceCategory.TOOL_CALL, name="tool.execution.requested",
        source_component="test", run_id=old_run.state.run_id, tool_call_id=new_tool_call_id(),
        payload={"execution_id": "execution-old", "llm_name": "safe_reader"})
    try:
        SQLiteTraceRepository(old_database, PayloadCodec()).save(old)
    finally:
        old_database.stop()
    with trace_harness(tmp_path, tracked=False) as harness:
        assert harness.database.read_one("SELECT value FROM schema_meta WHERE key='schema_version'")[0] == str(TRACE_SCHEMA_VERSION)
        assert harness.database.read_one("SELECT count(*) FROM trace_diagnostic_runs")[0] == 0
        assert harness.repository.get(old.trace_record_id).payload == old.payload
        old_page = harness.repository.diagnostic_page_for_run(old.run_id, scope=[], category="tools", cursor=None)
        assert old_page["records"][0]["arguments_sha256"] is None
        assert old_page["coverage"]["gap_reasons"] == ["untracked_history"]
