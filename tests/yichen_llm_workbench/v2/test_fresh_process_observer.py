from __future__ import annotations

import json
from pathlib import Path

import pytest

from tests.yichen_llm_workbench.v2._fresh_process_observer import (
    _FRESH_PROCESS_EVIDENCE_ENV,
    _FRESH_PROCESS_EVIDENCE_SCHEMA,
    _FreshProcessEvidenceLog,
    _FreshProcessObservation,
    _FreshProcessProtocolError,
)


def test_fresh_process_observation_counts_only_ordered_stage_transitions() -> None:
    observation = _FreshProcessObservation(
        expected_stages=("started", "complete"),
        last_progress_monotonic=10.0,
    )
    observation.accept(
        {"event": "stage", "stage": "started"},
        now_monotonic=11.0,
    )
    observation.accept(
        {
            "event": "heartbeat",
            "stage": "started",
            "worker_stack": "x" * 5_000,
        },
        now_monotonic=80.0,
    )
    observation.accept(
        {
            "event": "heartbeat",
            "stage": "started",
            "worker_stack": "replacement must be ignored",
        },
        now_monotonic=90.0,
    )

    assert observation.last_progress_monotonic == 11.0
    assert observation.ordered_stages == ["started"]
    assert observation.worker_stack_snapshot == "x" * 4_000

    observation.accept(
        {
            "event": "result",
            "stage": "complete",
            "payload": {"ok": True},
        },
        now_monotonic=100.0,
    )
    assert observation.last_progress_monotonic == 100.0
    assert observation.result == {"ok": True}


def test_fresh_process_observation_rejects_out_of_order_stages() -> None:
    observation = _FreshProcessObservation(
        expected_stages=("started", "complete"),
        last_progress_monotonic=10.0,
    )

    with pytest.raises(_FreshProcessProtocolError, match="stage order mismatch"):
        observation.accept(
            {"event": "result", "stage": "complete", "payload": {}},
            now_monotonic=11.0,
        )


def test_fresh_process_diagnostics_expose_stage_history_and_native_exit_code() -> None:
    observation = _FreshProcessObservation(
        expected_stages=("started", "complete"),
        last_progress_monotonic=10.0,
    )
    observation.accept(
        {"event": "stage", "stage": "started"},
        now_monotonic=11.0,
    )

    diagnostic = observation.diagnostics(exit_code=-1_073_741_819)

    assert "last_stage='started'" in diagnostic
    assert "ordered_stages=('started',)" in diagnostic
    assert "exit_code=-1073741819 (0xC0000005)" in diagnostic


def test_optional_fresh_process_log_is_explicit_append_only_jsonl(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    evidence_path = tmp_path / "fresh-process.jsonl"
    monkeypatch.setenv(_FRESH_PROCESS_EVIDENCE_ENV, str(evidence_path))
    evidence = _FreshProcessEvidenceLog.from_environment()
    assert evidence is not None

    evidence.write(
        {
            "event": "fresh_process_start",
            "run_id": "run-1",
            "role": "parent",
            "parent_pid": 100,
            "worker_pid": 101,
            "time_ns": 1,
        }
    )
    evidence.write(
        {
            "event": "fresh_process_end",
            "run_id": "run-1",
            "role": "parent",
            "parent_pid": 100,
            "worker_pid": 101,
            "exit_code": 0,
            "timeout": None,
            "last_stage": "complete",
            "ordered_stages": ["started", "complete"],
            "time_ns": 2,
        }
    )
    evidence.close()

    events = [
        json.loads(line)
        for line in evidence_path.read_text(encoding="utf-8").splitlines()
    ]
    assert [event["event"] for event in events] == [
        "fresh_process_start",
        "fresh_process_end",
    ]
    assert {event["schema_version"] for event in events} == {
        _FRESH_PROCESS_EVIDENCE_SCHEMA
    }
    assert events[-1]["exit_code"] == 0
    assert events[-1]["last_stage"] == "complete"


def test_fresh_process_log_is_disabled_without_explicit_environment(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(_FRESH_PROCESS_EVIDENCE_ENV, raising=False)

    assert _FreshProcessEvidenceLog.from_environment() is None
