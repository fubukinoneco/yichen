from __future__ import annotations

import importlib.util
import json
from pathlib import Path

import pytest


SCRIPT = (
    Path(__file__).resolve().parents[2]
    / "artifacts"
    / "test_runs"
    / "r19"
    / "summarize_evidence.py"
)
SPEC = importlib.util.spec_from_file_location("r19_summarize_evidence", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
summary = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(summary)


def _event(kind: str, **values: object) -> dict[str, object]:
    return {
        "schema_version": summary.OBSERVER_SCHEMA,
        "observed_at": "2026-09-12T01:02:03.004Z",
        "monotonic_ms": 100,
        "event": kind,
        **values,
    }


def _sample(
    pid: int,
    started: int,
    *,
    tid: int,
    user_delta: int | None,
    system_delta: int | None,
    rss: int,
    private: int | None,
    handles: int | None,
    threads: int,
) -> dict[str, object]:
    return _event(
        "process_sample",
        pid=pid,
        started_at_unix_ms=started,
        cpu={
            "user_ms": 500,
            "system_ms": 200,
            "user_delta_ms": user_delta,
            "system_delta_ms": system_delta,
        },
        memory={"rss_bytes": rss, "private_bytes": private},
        handle_count=handles,
        thread_count=threads,
        threads=[{"tid": tid}],
        dropped_threads=1,
        io={
            "read_bytes_delta": 7 if user_delta is not None else None,
            "write_bytes_delta": None,
            "read_count_delta": 1 if user_delta is not None else None,
            "write_count_delta": None,
        },
        gaps=[],
    )


def _write_json(path: Path, value: object) -> None:
    path.write_text(json.dumps(value), encoding="utf-8")


def test_summary_streams_and_preserves_exact_process_and_failure_evidence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    observer = tmp_path / "observer.jsonl"
    frames = [
        {"function": f"worker_{index}", "file": "runtime.py", "line": index}
        for index in range(9)
    ]
    frames.append({"function": "worker_0", "file": "runtime.py", "line": 0})
    events = [
        _event(
            "observer_started",
            root_pid=10,
            root_started_at_unix_ms=1_000,
            root_executable_hash="0123456789abcdef",
            deadline_unix_ms=9_999,
            interval_ms=1_000,
            capabilities={"metrics": True, "wait_chain": True},
        ),
        _sample(
            10,
            1_000,
            tid=101,
            user_delta=None,
            system_delta=None,
            rss=100,
            private=None,
            handles=None,
            threads=2,
        ),
        _sample(
            10,
            1_000,
            tid=101,
            user_delta=3,
            system_delta=2,
            rss=150,
            private=120,
            handles=10,
            threads=3,
        ),
        _event("sampling_gap", elapsed_ms=3_500, expected_ms=1_000),
        _event(
            "process_birth",
            pid=20,
            ppid=10,
            started_at_unix_ms=2_000,
            executable_hash="1111111111111111",
        ),
        _sample(
            20,
            2_000,
            tid=201,
            user_delta=None,
            system_delta=None,
            rss=80,
            private=70,
            handles=8,
            threads=1,
        ),
        _event(
            "wait_chain_sample",
            requested_threads=2,
            gaps=["partial_chain"],
            chains=[
                {
                    "thread_id": 101,
                    "cycle": True,
                    "nodes": [
                        {
                            "object_type": 3,
                            "object_status": 3,
                            "process_id": 99_999,
                            "thread_id": 98_888,
                            "external_blocker": True,
                        }
                    ],
                }
            ],
        ),
        _event(
            "python_stack_sample",
            pid=10,
            started_at_unix_ms=1_000,
            threads=[{"tid": 101, "frames": frames}],
            dropped_threads=2,
            dropped_frames=3,
        ),
        _event("python_stack_gap", pid=10, code="profiler_timeout"),
        _event(
            "safe_receipt",
            receipt_schema=summary.PROGRESS_SCHEMA,
            writer_pid=20,
            generation=1,
            sequence=2,
            producer_dropped_event_count=4,
            producer_queue_overflow_count=1,
            producer_write_failure_count=None,
            active_state_counts={"provider_wait": 1},
            business_content="must-not-leak",
        ),
        _event(
            "safe_receipt",
            receipt_schema=summary.RUST_CAPTURE_SCHEMA,
            capture_source="managed_sidecar",
            capture_phase="process_failure",
            worker_generation=3,
            diagnostic_code="protocol_disconnect",
            cause="ExitCode",
            exit_code=1,
            process_diagnostic={
                "error_code": "bootstrap_failed",
                "stderr_kind": "structured",
                "stderr_tail": "must-not-leak",
            },
            recovery_envelope={
                "stage": "catalog-compare",
                "reason": "registry-digest-mismatch",
                "management_registry_sha256_matches": False,
                "descriptor_mismatch_count": 1,
                "failing_execution_alias": "must-not-leak",
            },
        ),
        _event(
            "safe_receipt",
            receipt_schema=summary.RUST_CAPTURE_SCHEMA,
            capture_source="managed_sidecar",
            capture_phase="process_failure",
            worker_generation=3,
            diagnostic_code="worker_lost",
            cause="Lost",
            process_diagnostic={"error_code": "worker_lost"},
        ),
        _event(
            "safe_receipt_gap",
            receipt_schema=summary.RUST_CAPTURE_SCHEMA,
            code="rust_jsonl_truncated",
        ),
        _event(
            "process_exit",
            pid=20,
            started_at_unix_ms=2_000,
            disposition="exited",
            exit_code=None,
        ),
        _event(
            "process_restart",
            pid=20,
            ppid=10,
            started_at_unix_ms=3_000,
            executable_hash="1111111111111111",
        ),
        _sample(
            20,
            3_000,
            tid=202,
            user_delta=None,
            system_delta=None,
            rss=90,
            private=75,
            handles=9,
            threads=1,
        ),
        _event(
            "observer_stopped",
            reason="stop_file",
            elapsed_ms=8_000,
            tracked_processes=3,
            active_processes=2,
            output={
                "events_before_final": 16,
                "bytes_before_final": 8_000,
                "dropped": {"event_limit": 2},
            },
        ),
    ]
    observer.write_text(
        "".join(json.dumps(event) + "\n" for event in events), encoding="utf-8"
    )

    preflight = tmp_path / "preflight.json"
    cognition = tmp_path / "cognition.json"
    exit_result = tmp_path / "exit.json"
    _write_json(
        preflight,
        {
            "schema": "r19.native.round.v1",
            "phase": "complete",
            "checks": {
                "registry": {
                    "exit_code": 1,
                    "elapsed_ms": 12,
                    "response": {"secret": "must-not-leak"},
                }
            },
            "failure": {
                "error_type": "native_bridge",
                "error_code": "llm.workbench.protocol_disconnected",
            },
        },
    )
    _write_json(
        cognition,
        {
            "schema": "r19.cognition.round.v1",
            "phase": "terminal_observed",
            "submitted": True,
            "terminal_kind": "completed",
            "acknowledged": True,
            "context_scope_passed": True,
            "diagnostic_receipts_complete": True,
            "failure": None,
        },
    )
    _write_json(
        exit_result,
        {
            "phase": "confirmed",
            "forced": False,
            "exact_process_stopped": True,
            "observer_stopped": True,
            "plan": {
                "impact": {
                    "running_jobs": None,
                    "active_transfers": 2,
                    "raw_business_item": "must-not-leak",
                }
            },
            "failure": None,
        },
    )

    def no_whole_file_helpers(*_args: object, **_kwargs: object) -> bytes:
        raise AssertionError("whole-file Path helper must not be used")

    monkeypatch.setattr(Path, "read_bytes", no_whole_file_helpers)
    monkeypatch.setattr(Path, "read_text", no_whole_file_helpers)
    result = summary.summarize(
        observer,
        preflight=preflight,
        cognition=cognition,
        exit_result=exit_result,
    )

    assert result["schema"] == summary.SUMMARY_SCHEMA
    assert [(item["pid"], item["started_at_unix_ms"]) for item in result["processes"]] == [
        (10, 1_000),
        (20, 2_000),
        (20, 3_000),
    ]
    root = result["processes"][0]
    assert root["observed_cpu_delta"] == {
        "scope": "observed-sample-deltas-only",
        "user_ms": 3,
        "system_ms": 2,
        "intervals_with_delta": 1,
    }
    assert root["peaks"] == {
        "rss_bytes": 150,
        "private_bytes": 120,
        "handle_count": 10,
        "thread_count": 3,
    }
    assert root["python_stacks"]["state"] == "partial"
    assert len(root["python_stacks"]["hotspots"]) == 8
    assert root["python_stacks"]["hotspots"][0]["function"] == "worker_0"
    assert result["wct"]["cycles_observed"] == 1
    assert result["wct"]["waiting_object_nodes_observed"] == 1
    assert result["wct"]["external_blocker_nodes_observed"] == 1
    assert result["wct"]["object_type_counts"] == {"3": 1}
    assert result["observer"]["sampling_gaps"]["count"] == 1
    assert result["observer"]["drop_counts"] == {"event_limit": 2}
    assert result["oob"]["python"]["producer_dropped_event_count_max"] == 4
    assert result["oob"]["rust"]["gap_counts"] == {"rust_jsonl_truncated": 1}
    worker = result["worker_generation_failures"]["generations"][0]
    assert worker["worker_generation"] == 3
    assert worker["failures_observed"] == 2
    assert worker["first"]["recovery_predicate"][
        "management_registry_sha256_matches"
    ] is False
    assert worker["latest"]["codes"] == ["worker_lost"]
    assert result["faults"]["first_observed"]["categories"] == [
        "protocol_disconnect",
        "bootstrap",
    ]
    assert result["faults"]["latest_observed"]["codes"] == ["worker_lost"]
    assert result["phase_results"]["exit"]["exit_impact"] == {
        "active_transfers": 2,
        "running_jobs": None,
    }
    assert result["phase_failures"]["preflight"]["categories"] == [
        "protocol_disconnect"
    ]
    rendered = json.dumps(result, sort_keys=True)
    assert "99999" not in rendered
    assert "98888" not in rendered
    assert "must-not-leak" not in rendered


def test_unknown_metrics_stay_null_and_input_gaps_are_counted(tmp_path: Path) -> None:
    observer = tmp_path / "observer.jsonl"
    valid = _event(
        "observer_started",
        root_pid=30,
        root_started_at_unix_ms=4_000,
        deadline_unix_ms=9_999,
        interval_ms=1_000,
    )
    observer.write_bytes(
        (json.dumps(valid) + "\nnot-json\n" + json.dumps(_event("process_gap", pid=31, code="access_denied")) + "\n").encode()
    )
    result = summary.summarize(observer)
    process = result["processes"][0]
    assert process["observed_cpu_delta"]["user_ms"] is None
    assert process["observed_io_delta"]["read_bytes"] is None
    assert process["peaks"]["rss_bytes"] is None
    assert result["observer"]["input_invalid_lines"] == 1
    assert result["observer"]["unassigned_process_gaps"] == {"access_denied": 1}
    assert result["oob"]["python"]["state"] == "not_observed"
    assert result["oob"]["python"]["producer_write_failure_count_max"] is None
    assert result["phase_results"] == {
        "preflight": {"state": "not_supplied"},
        "cognition": {"state": "not_supplied"},
        "exit": {"state": "not_supplied"},
    }


def test_observer_size_cap_and_write_once(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    observer = tmp_path / "observer.jsonl"
    observer.write_bytes(b"0123456789")
    monkeypatch.setattr(summary, "MAX_OBSERVER_BYTES", 9)
    with pytest.raises(ValueError, match="observer_input_size_or_type_invalid"):
        summary.summarize(observer)

    output = tmp_path / "evidence-summary.json"
    output.write_text("preserve", encoding="utf-8")
    with pytest.raises(FileExistsError, match="summary_output_exists"):
        summary._write_once_atomic(output, {"schema": summary.SUMMARY_SCHEMA})
    assert output.read_text(encoding="utf-8") == "preserve"
