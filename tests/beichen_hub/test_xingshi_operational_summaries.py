import json
import threading

import pytest

from core.beichen_hub.contracts import (
    HubRunState,
    HubRunStatus,
    TraceCategory,
    TraceRecord,
    TraceSeverity,
    new_event_id,
    new_run_id,
)
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder


@pytest.mark.parametrize("entrypoint", ["process", "trace"])
def test_formal_crash_recovery_keeps_only_safe_observed_metadata(tmp_path, entrypoint):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        trace = evidence.trace_repository
        recorder = XingshiRecorder(trace)
        run_id = new_run_id()
        trace.bind_xingshi_run(run_id)
        payload = {
            "run_id": run_id,
            "revision": 9,
            "generation": 3,
            "count": 999,
            "body": "private memory",
            "parameters": {"value": "private parameters"},
            "exception_message": "private raw exception",
            "api_key": "private credential",
        }
        if entrypoint == "process":
            recorder.record_process_event({
                "event": "run.crash_recovered",
                "component": "beichen.coordinator",
                **payload,
            })
        else:
            trace.save(TraceRecord(
                category=TraceCategory.RUNTIME_EVENT,
                name="run.crash_recovered",
                source_component="beichen.coordinator",
                run_id=run_id,
                generation=3,
                payload=payload,
            ))
        for name in (
            "agent.transcript_compacted",
            "agent.history_compacted",
            "agent.formal_task_dependency_checkpoint",
            "event.routed",
            "xingshi.formal.source.page",
        ):
            recorder.record_process_event({"event": name, **payload})

        rows = [row for row in evidence.system_event_journal.latest() if row["name"] != "runtime_evidence.started"]
        assert evidence.debug_enabled is False
        assert len(rows) == 1
        assert rows[0]["record_kind"] == "system"
        assert rows[0]["name"] == "run.crash_recovered"
        assert rows[0]["detail"] == {
            "run_id": run_id, "revision": 9, "generation": 3,
        }
        assert "private" not in json.dumps(rows)
        assert trace.latest() == ()
    finally:
        evidence.stop()


def test_formal_recovery_error_is_not_also_written_as_an_info_summary(tmp_path):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        run_id = new_run_id()
        trace = evidence.trace_repository
        trace.bind_xingshi_run(run_id)
        trace.save(TraceRecord(
            category=TraceCategory.RUNTIME_EVENT,
            name="run.crash_recovered",
            source_component="beichen.coordinator",
            severity=TraceSeverity.ERROR,
            run_id=run_id,
            payload={"error_code": "HUB-PROCESSOR-FAILED", "body": "private memory"},
        ))
        rows = [row for row in evidence.system_event_journal.latest() if row["name"] != "runtime_evidence.started"]
        assert len(rows) == 1
        assert rows[0]["severity"] == "error"
        assert rows[0]["detail"]["error_code"] == "HUB-PROCESSOR-FAILED"
        assert "private" not in json.dumps(rows)
    finally:
        evidence.stop()


@pytest.mark.parametrize("pressure", ["details_off", "daily_capacity", "queue_full"])
def test_formal_run_boundaries_recovery_and_errors_survive_debug_limits(
    tmp_path, monkeypatch, pressure,
):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    journal = evidence.system_event_journal
    journal._daily_max_bytes = 4096
    writer_release = threading.Event()
    if pressure == "queue_full":
        original_loop = journal._debug_loop

        def blocked_writer():
            writer_release.wait()
            original_loop()

        journal._debug_queue.maxsize = 1
        monkeypatch.setattr(journal, "_debug_loop", blocked_writer)
    evidence.start()
    try:
        recorder = XingshiRecorder(evidence.trace_repository)
        if pressure != "details_off":
            evidence.set_debug_enabled(True)
        if pressure == "daily_capacity":
            for index in range(40):
                recorder.record_process_event({
                    "event": f"xingshi.test_capacity_{index}",
                    "stage": "x" * 512,
                    "count": index,
                    "body": "private memory",
                })
            journal._debug_queue.join()
            dropped = journal.health()["pending_drop_counts"].get("daily_capacity", 0)
            dropped += sum(row["detail"]["counts"].get("daily_capacity", 0)
                for row in journal.latest() if row["name"] == "system_events.dropped")
            assert dropped > 0
        elif pressure == "queue_full":
            for index in range(2):
                recorder.record_process_event({"event": "xingshi.test_capacity", "count": index})
            assert journal.health()["pending_drop_counts"]["queue_full"] == 1

        expected_states = {}
        for terminal_status in (
            HubRunStatus.COMPLETED,
            HubRunStatus.FAILED,
            HubRunStatus.CANCELLED,
            HubRunStatus.TIMED_OUT,
        ):
            initial = HubRunState.create(new_event_id())
            evidence.trace_repository.bind_xingshi_run(initial.run_id)
            running = initial.transition(HubRunStatus.RUNNING)
            recorder.record_run_state(running, generation=3)
            if terminal_status == HubRunStatus.FAILED:
                terminal = running.transition(terminal_status,
                    failure_code="HUB-PROCESSOR-FAILED", failure_message="private raw exception")
            elif terminal_status == HubRunStatus.CANCELLED:
                terminal = running.transition(terminal_status, cancellation_reason="private cancel reason")
            else:
                terminal = running.transition(terminal_status)
            recorder.record_run_state(terminal, generation=3)
            expected_states[terminal.run_id] = terminal_status.value

        recorder.record_process_event({
            "event": "run.crash_recovered", "run_id": running.run_id,
            "generation": 3, "revision": 7, "parameters": "private parameters",
        })
        recorder.record_process_event({
            "event": "xingshi.formal.artifact_maintenance.failed", "run_id": running.run_id,
            "error_code": "HUB-PROCESSOR-FAILED", "exception_message": "private raw exception",
        })

        persisted = evidence.trace_repository.latest(limit=100)
        assert len(persisted) == 8
        assert {record.payload["status"] for record in persisted} == {
            "running", *expected_states.values(),
        }
        for run_id, terminal_status in expected_states.items():
            records = evidence.trace_repository.latest_for_run(run_id)
            assert [record.payload["status"] for record in records] == [terminal_status, "running"]
            assert all(set(record.payload) == {
                "status", "phase", "revision", "failure_code", "has_pending_interaction",
            } for record in records)

        rows = journal.latest(limit=100)
        assert sum(row["record_kind"] == "trace" for row in rows) == 8
        summaries = [row for row in rows if row["record_kind"] == "system"
            and row["name"] not in {"system_events.dropped", "runtime_evidence.started"}]
        assert sorted(row["name"] for row in summaries) == [
            "run.crash_recovered", "xingshi.formal.artifact_maintenance.failed",
        ]
        assert "private" not in json.dumps(rows)
        if pressure == "daily_capacity":
            assert sum(path.stat().st_size for path in journal.directory.glob("*.jsonl")) > 4096
    finally:
        writer_release.set()
        evidence.stop()
