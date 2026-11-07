from __future__ import annotations

import importlib.util
import json
from pathlib import Path

import pytest

from tools.dev.diagnostics.windows_process_observer import _project_rust_capture_event


SPEC = importlib.util.spec_from_file_location(
    "r21_evidence_summary",
    Path(__file__).resolve().parents[2] / "artifacts/test_runs/r21/summarize_evidence.py",
)
assert SPEC is not None and SPEC.loader is not None
summary = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(summary)


def event(kind, **fields):
    return {"schema_version": summary.legacy.OBSERVER_SCHEMA, "event": kind, **fields}


def test_r21_summary_preserves_legacy_v1_results():
    old = summary.legacy.EvidenceAggregator()
    new = summary.EvidenceAggregator()
    rows = [
        event("observer_started", root_pid=123, root_started_at_unix_ms=100),
        event("process_sample", pid=123, started_at_unix_ms=100, cpu={}, io={}, memory={}),
        event("wait_chain_sample", chains=[], gaps=[]),
        event("future_event"),
    ]
    for line, row in enumerate(rows, 1):
        old.consume(row, line)
        new.consume(row, line)
    old_result = old.result()
    new_result = new.result()
    for key, value in old_result.items():
        if key != "schema":
            assert new_result[key] == value
    assert new_result["coverage"]["wct"]["unreported_coverage_batches"] == 1


def test_r21_summary_preserves_deferred_partial_and_retention_gaps(tmp_path):
    rows = [
        event("observer_started", root_pid=123, root_started_at_unix_ms=100),
        event("process_sample", pid=123, started_at_unix_ms=100, cpu={}, io={}, memory={}, sample_elapsed_ms=900),
        event("sampling_deferred", deferred_processes=4, elapsed_ms=250, reasons=["tick_time_budget"]),
        event("wait_chain_sample", chains=[], gaps=[], requested_threads=16, completed_threads=3, partial=True),
        event("diagnostic_retention", removed_files=0, capacity_unmet_bytes=2048,
              failure_counts={"retention_type_skipped": 1}, secret_path="not-for-summary"),
        event("safe_receipt", receipt_schema=summary.legacy.RUST_CAPTURE_SCHEMA,
              capture_source="managed_sidecar", capture_phase="health_finished",
              request_sequence=10, caller_request_sequence=4, outcome="failed", error_kind="protocol_timed_out"),
    ]
    source = tmp_path / "fixture.jsonl"
    source.write_text("\n".join(json.dumps(row) for row in rows), encoding="utf-8")
    aggregate = summary.EvidenceAggregator()
    summary.legacy._consume_observer(source, aggregate)
    result = aggregate.result()
    assert result["observer"]["unknown_event_counts"] is None
    assert result["coverage"]["sampling_deferred"]["deferred_process_observations"] == 4
    assert result["coverage"]["wct"]["partial_batches"] == 1
    assert result["coverage"]["wct"]["completed_threads"] == 3
    assert result["processes"][0]["observed_sample_intervals"]["max_ms"] == 900
    assert result["coverage"]["retention_receipts"][0]["capacity_unmet_bytes"] == 2048
    assert result["transport_phase_tail"][0]["caller_request_sequence"] == 4
    assert "not-for-summary" not in json.dumps(result)
    assert result["coverage"]["is_functional_pass_verdict"] is False


@pytest.mark.parametrize("source,phase,operation", [
    ("desktop", "inner_lock_released", "runtime_maintenance"),
    ("managed_sidecar", "health_response_wait_started", "health"),
    ("managed_sidecar", "health_finished", "health"),
])
def test_r21_observer_projects_only_safe_lock_health_fields(source, phase, operation):
    projected = _project_rust_capture_event({
        "source": source, "phase": phase, "operation_class": operation,
        "request_sequence": 9, "caller_request_sequence": 7,
        "lock_wait_ms": 30, "hold_elapsed_ms": 45,
        "payload": {"secret": "never-copy"}, "request_id": "private-identity",
    })
    assert projected["caller_request_sequence"] == 7
    assert projected["hold_elapsed_ms"] == 45
    assert "never-copy" not in json.dumps(projected)
    assert "private-identity" not in json.dumps(projected)
