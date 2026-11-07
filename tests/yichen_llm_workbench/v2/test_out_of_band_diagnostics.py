from __future__ import annotations

import json
import threading
import time
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2 import out_of_band_diagnostics as diagnostics
from core.yichen_llm_workbench.v2 import task_driver
from core.yichen_llm_workbench.v2.consultation import ConsultationDraft
from core.yichen_llm_workbench.v2.contracts import (
    BudgetVector,
    TerminalDisposition,
)
from core.yichen_llm_workbench.v2.main_agent import (
    ProviderProposalDecodedEventData,
    TerminalProposal,
    proposal_application_request,
)
from core.yichen_llm_workbench.v2.out_of_band_diagnostics import _bounded_progress
from core.yichen_llm_workbench.v2.planning import (
    ProposalAppliedEventData,
    ProgressProposal,
)


def _env(*, deadline: int) -> dict[str, str]:
    return {
        "YICHEN_TEST_CAPTURE_SESSION": "0123456789abcdef",
        "YICHEN_TEST_CAPTURE_DEADLINE_UNIX_MS": str(deadline),
    }


def _append_env(*, deadline: int) -> dict[str, str]:
    environ = _env(deadline=deadline)
    environ[diagnostics.CAPTURE_TRANSPORT_ENV] = diagnostics.APPEND_CAPTURE_TRANSPORT
    return environ


def test_journal_is_absent_without_explicit_bounded_capture(tmp_path) -> None:
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ={},
        wall_clock_ms=lambda: 100_000,
        pid=41,
    )
    assert journal.enabled is False
    assert journal.path is None
    journal.record("private-task", "driver.worker-start", outcome="started")
    assert not (tmp_path / "logs").exists()


def test_disabled_journal_skips_driver_progress_projection(tmp_path, monkeypatch) -> None:
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ={},
        wall_clock_ms=lambda: 100_000,
        pid=44,
    )
    driver = object.__new__(task_driver._TaskRuntimeDriver)
    driver._out_of_band_diagnostics = journal

    def fail_if_projected(*_args, **_kwargs):
        raise AssertionError("disabled diagnostics must not inspect task state")

    monkeypatch.setattr(task_driver, "_progress_snapshot", fail_if_projected)
    driver._publish_progress(
        "private-task",
        object(),
        object(),
        stage="driver.controller-cycle-begin",
        outcome="started",
        cycle_phase="controller-running",
    )


def test_expired_capture_skips_projection_and_idle_writer_exits(tmp_path, monkeypatch) -> None:
    started_at = diagnostics._unix_ms()
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_env(deadline=started_at + 200),
    )
    assert journal.enabled is True
    driver = object.__new__(task_driver._TaskRuntimeDriver)
    driver._out_of_band_diagnostics = journal

    def fail_if_projected(*_args, **_kwargs):
        raise AssertionError("expired diagnostics must not inspect task state")

    monkeypatch.setattr(task_driver, "_progress_snapshot", fail_if_projected)
    thread = journal._thread
    assert thread is not None
    thread.join(timeout=1.0)
    assert thread.is_alive() is False
    assert journal.enabled is False
    driver._publish_progress(
        "private-task",
        object(),
        object(),
        stage="driver.controller-cycle-begin",
        outcome="started",
        cycle_phase="controller-running",
    )


def test_progress_reader_never_waits_for_diagnostic_lock() -> None:
    driver = object.__new__(task_driver._TaskRuntimeDriver)
    driver._progress_lock = threading.Lock()
    driver._progress_snapshots = {"private-task": {"cycle_phase": "running"}}
    assert driver._progress_lock.acquire(blocking=False)
    try:
        assert driver.read_progress("private-task") is None
    finally:
        driver._progress_lock.release()


def test_journal_persists_only_bounded_safe_progress(tmp_path) -> None:
    clock = [100_000]
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_env(deadline=200_000),
        wall_clock_ms=lambda: clock[0],
        pid=42,
    )
    assert journal.enabled is True
    journal.record(
        "private-task-must-not-escape",
        "driver.controller-cycle-begin",
        outcome="started",
        cycle_ordinal=3,
        progress={
            "cycle_phase": "controller-running",
            "open_prepared_step_count": 1,
            "child_review_pending_count": 1,
            "secret": "must-not-escape",
        },
    )
    clock[0] += 10
    journal.record(
        "private-task-must-not-escape",
        "driver.controller-cycle-end",
        outcome="provider-result-durable",
        cycle_ordinal=3,
        controller_yield="provider-result-durable",
        progress={
            "cycle_phase": "controller-yielded",
            "open_prepared_step_count": 1,
            "child_review_pending_count": 1,
        },
    )
    journal.record(
        "private-task-must-not-escape",
        "driver.worker-yield",
        outcome="yielded",
    )
    journal.close()

    assert journal.path is not None
    assert journal.path.parent == tmp_path / "logs" / "llm-workbench-diagnostics"
    encoded = journal.path.read_bytes()
    assert len(encoded) < 64 * 1024
    assert b"private-task" not in encoded
    assert b"must-not-escape" not in encoded
    value = json.loads(encoded)
    assert value["schema"] == "workbench.out-of-band-progress.v1"
    assert value["writer_pid"] == 42
    assert value["writer_started_at_unix_ms"] == 100_000
    assert value["sequence"] == 3
    assert len(value["transitions"]) == 3
    assert value["active_state_counts"] == {}
    assert value["active"] == []
    assert value["transitions"][-2]["progress"] == {
        "child_review_pending_count": 1,
        "cycle_phase": "controller-yielded",
        "open_prepared_step_count": 1,
    }


def test_scheduler_closing_causal_fact_is_safe_and_emitted_only_on_change(
    tmp_path,
) -> None:
    clock = [100_000]
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_env(deadline=200_000),
        wall_clock_ms=lambda: clock[0],
        pid=45,
    )
    driver = object.__new__(task_driver._TaskRuntimeDriver)
    driver._out_of_band_diagnostics = journal
    driver._lock = threading.RLock()
    driver._workers = {}
    driver._coordinator = None
    driver._scheduler_closing_diagnostic_states = {}
    view = SimpleNamespace(
        head_sequence=7,
        head_transaction_sha256="a" * 64,
    )

    driver._record_scheduler_closing_state(
        "private-task-must-not-escape",
        reason_code="blocked-head",
        view=view,
    )
    driver._record_scheduler_closing_state(
        "private-task-must-not-escape",
        reason_code="blocked-head",
        view=view,
    )
    clock[0] += 1
    driver._record_scheduler_closing_state(
        "private-task-must-not-escape",
        reason_code="worker-started",
        view=view,
    )
    journal.close()

    assert journal.path is not None
    encoded = journal.path.read_bytes()
    assert b"private-task" not in encoded
    value = json.loads(encoded)
    assert value["causal_event_count"] == 2
    events = value["causal_events"]
    assert [item["reason_code"] for item in events] == [
        "blocked-head",
        "worker-started",
    ]
    assert all(item["stage"] == "scheduler.closing" for item in events)
    assert all(item["head_sequence"] == 7 for item in events)
    assert all(item["head_sha256_prefix"] == "a" * 16 for item in events)
    assert all(item["coordinator_alive"] is False for item in events)
    assert all(item["live_worker_count"] == 0 for item in events)


def test_bounded_progress_keeps_only_proposal_enums() -> None:
    assert _bounded_progress(
        {
            "latest_decoded_proposal_kind": "consultation",
            "latest_decoded_proposal_state": "applied",
            "proposal_body": "must-not-escape",
        }
    ) == {
        "latest_decoded_proposal_kind": "consultation",
        "latest_decoded_proposal_state": "applied",
    }
    assert _bounded_progress(
        {
            "latest_decoded_proposal_kind": "arbitrary",
            "latest_decoded_proposal_state": "arbitrary",
        }
    ) == {}


def _proposal(kind: str):
    if kind == "progress":
        return ProgressProposal(
            summary="A bounded progress update.",
            requested_tranche=BudgetVector(),
        )
    if kind == "consultation":
        return ConsultationDraft(
            question="Need one decision.",
            blocking_reason="The next action is ambiguous.",
            requested_answer_schema={},
        )
    return TerminalProposal(
        disposition=TerminalDisposition.COMPLETED,
        summary="All acceptance conditions are complete.",
        acceptance_review=(
            # The projection only needs the typed proposal kind; this is a
            # minimal valid terminal proposal for that boundary test.
            {
                "acceptance_criterion_sha256": "b" * 64,
                "review_note": "The frozen criterion was checked.",
            },
        ),
        self_review="The result was checked against the frozen contract.",
    )


def _decoded(kind: str, suffix: str) -> ProviderProposalDecodedEventData:
    return ProviderProposalDecodedEventData.model_construct(
        proposal_id=f"proposal-{suffix}",
        proposal_sha256="a" * 64,
        source_step_id=f"step-{suffix}",
        source_attempt_id=f"attempt-{suffix}",
        decoded=SimpleNamespace(proposal=_proposal(kind)),
    )


def _state(*bodies):
    return SimpleNamespace(
        decoded_events=tuple(SimpleNamespace(body=body) for body in bodies)
    )


def _view():
    return SimpleNamespace(child_assignments=(), child_results=())


@pytest.mark.parametrize("kind", ("progress", "consultation", "terminal"))
@pytest.mark.parametrize("applied", (False, True))
def test_progress_snapshot_reports_latest_typed_proposal_state(kind, applied) -> None:
    decoded = _decoded(kind, kind)
    bodies = [decoded]
    if applied:
        bodies.append(
            ProposalAppliedEventData.model_construct(
                application=proposal_application_request(decoded),
                result_sha256="c" * 64,
                application_sha256="d" * 64,
            )
        )

    snapshot = task_driver._progress_snapshot(
        _state(*bodies),
        _view(),
        cycle_phase="controller-running",
    )

    assert snapshot["latest_decoded_proposal_kind"] == kind
    assert snapshot["latest_decoded_proposal_state"] == (
        "applied" if applied else "pending"
    )


def test_progress_snapshot_defaults_to_no_proposal() -> None:
    snapshot = task_driver._progress_snapshot(
        _state(),
        _view(),
        cycle_phase="controller-running",
    )

    assert snapshot["latest_decoded_proposal_kind"] is None
    assert snapshot["latest_decoded_proposal_state"] == "none"


def test_progress_snapshot_does_not_match_an_unrelated_application() -> None:
    earlier = _decoded("progress", "earlier")
    latest = _decoded("consultation", "latest")
    earlier_application = ProposalAppliedEventData.model_construct(
        application=proposal_application_request(earlier),
        result_sha256="c" * 64,
        application_sha256="d" * 64,
    )

    snapshot = task_driver._progress_snapshot(
        _state(earlier, earlier_application, latest),
        _view(),
        cycle_phase="controller-running",
    )

    assert snapshot["latest_decoded_proposal_kind"] == "consultation"
    assert snapshot["latest_decoded_proposal_state"] == "pending"


def test_execution_hook_never_waits_for_a_stalled_writer(tmp_path, monkeypatch) -> None:
    writer_entered = threading.Event()
    release_writer = threading.Event()

    def stalled_write(_path, _payload) -> None:
        writer_entered.set()
        release_writer.wait(2)

    monkeypatch.setattr(diagnostics, "_atomic_write_json", stalled_write)
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_env(deadline=200_000),
        wall_clock_ms=lambda: 100_000,
        pid=43,
    )
    journal.record("stalled-worker", "driver.worker-start", outcome="started")
    assert writer_entered.wait(1)
    started = time.monotonic()
    for index in range(32):
        journal.record(
            "stalled-worker",
            "driver.controller-cycle-begin",
            outcome="started",
            cycle_ordinal=index + 1,
        )
    assert time.monotonic() - started < 0.2
    release_writer.set()
    journal.close()


def test_recovery_projection_is_predicate_only() -> None:
    error = RuntimeError("raw error must remain private")
    diagnostics.attach_recovery_envelope_diagnostic(
        error,
        {
            "stage": "catalog-compare",
            "reason": "registry-digest-mismatch",
            "failing_execution_alias": "a" * 16,
            "live_execution_count": 2,
            "management_registry_sha256_matches": False,
            "raw_envelope": "must-not-escape",
        },
    )
    assert diagnostics.recovery_envelope_diagnostic(error) == {
        "schema": "workbench.recovery-envelope-check.v1",
        "live_execution_count": 2,
        "management_registry_sha256_matches": False,
        "failing_execution_alias": "a" * 16,
        "reason": "registry-digest-mismatch",
        "stage": "catalog-compare",
    }


def test_append_capture_writes_ordered_bounded_event_deltas(tmp_path) -> None:
    clock = [100_000]
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_append_env(deadline=200_000),
        wall_clock_ms=lambda: clock[0],
        pid=46,
    )
    for stage, outcome in (
        ("driver.worker-start", "started"),
        ("driver.controller-cycle-begin", "started"),
        ("driver.worker-yield", "yielded"),
    ):
        journal.record("private-task", stage, outcome=outcome)
        clock[0] += 1
    journal.close()

    assert journal.path is not None
    lines = journal.path.read_bytes().splitlines(keepends=True)
    assert all(len(line) <= diagnostics.MAX_PROGRESS_RECEIPT_BYTES for line in lines)
    assert sum(map(len, lines)) <= diagnostics.MAX_APPEND_CAPTURE_BYTES
    records = [json.loads(line) for line in lines]
    deltas = records[:-1]
    assert [record["schema"] for record in deltas] == [
        "workbench.out-of-band-progress-delta.v1"
    ] * 3
    assert [record["event"]["stage"] for record in deltas] == [
        "driver.worker-start",
        "driver.controller-cycle-begin",
        "driver.worker-yield",
    ]
    assert [record["sequence"] for record in deltas] == [1, 2, 3]
    for delta in deltas:
        assert "sequence" not in delta["event"]
        assert not {
            "active",
            "active_state_counts",
            "causal_events",
            "causal_latest",
            "dropped_event_count",
            "stop_timing_snapshots",
            "transitions",
            "write_failure_count",
        }.intersection(delta)
    summary = records[-1]
    assert summary["schema"] == "workbench.out-of-band-progress.v1"
    assert summary["sequence"] == 4
    assert len(summary["transitions"]) == 3
    assert summary["active"] == []
    assert summary["append_stream_state"] == "closed"
    assert summary["append_stream_bytes_written"] == sum(map(len, lines[:-1]))


def test_append_terminal_summary_preserves_causal_drop_active_and_timing_evidence(
    tmp_path,
) -> None:
    clock = [100_000]
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_append_env(deadline=200_000),
        wall_clock_ms=lambda: clock[0],
        pid=47,
    )
    journal.record("active-task", "driver.worker-start", outcome="started")
    journal.record_causal(
        "shutdown",
        "shutdown.request",
        outcome="stopping",
        execution_id="causal-task",
        reason_code="requested",
        head_sequence=5,
    )
    journal.record_stop_timing_snapshot(
        "stop-task",
        {"worker_thread_cpu_ms": 17},
    )
    journal._note_drop()
    journal.close()

    assert journal.path is not None
    records = [json.loads(line) for line in journal.path.read_bytes().splitlines()]
    assert [record["event_kind"] for record in records[:-1]] == [
        "progress",
        "causal",
        "stop-timing",
    ]
    summary = records[-1]
    assert summary["schema"] == "workbench.out-of-band-progress.v1"
    assert summary["dropped_event_count"] == 1
    assert summary["write_failure_count"] == 0
    assert summary["last_write_failure"] is None
    assert summary["active_state_counts"] == {"driver.worker-start": 1}
    assert summary["active"][0]["execution_alias"] == diagnostics._safe_alias(
        "active-task"
    )
    assert summary["causal_event_count"] == 1
    assert summary["causal_events"][0]["reason_code"] == "requested"
    assert summary["causal_latest"][0]["head_sequence"] == 5
    timing = summary["stop_timing_snapshots"][0]
    assert timing["outcome"] == "completed"
    timing_path = journal.path.with_name(timing["file_name"])
    timing_record = json.loads(timing_path.read_bytes())
    assert timing_record["schema"] == "workbench.stop-timing.v1"
    assert timing_record["timing_capture"] == {"worker_thread_cpu_ms": 17}


@pytest.mark.parametrize(
    ("expiry_ms", "expected_state"),
    ((10_000, "closed"), (1, "expired")),
)
def test_append_capture_writes_idle_terminal_summary_on_close_or_expiry(
    tmp_path,
    expiry_ms: int,
    expected_state: str,
) -> None:
    clock = [100_000]
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_append_env(deadline=100_000 + expiry_ms),
        wall_clock_ms=lambda: clock[0],
        pid=48,
    )
    if expected_state == "closed":
        journal.close()
    thread = journal._thread
    assert thread is not None
    thread.join(timeout=1)
    assert thread.is_alive() is False

    assert journal.path is not None
    records = [json.loads(line) for line in journal.path.read_bytes().splitlines()]
    assert len(records) == 1
    assert records[0]["schema"] == "workbench.out-of-band-progress.v1"
    assert records[0]["sequence"] == 1
    assert records[0]["transitions"] == []
    assert records[0]["append_stream_state"] == expected_state


def test_append_capture_write_failure_keeps_bounded_failure_sidecar(
    tmp_path,
    monkeypatch,
) -> None:
    def fail_append(_path, _encoded) -> None:
        error = PermissionError("private filesystem detail")
        diagnostics._mark_write_operation(error, "append-write")
        raise error

    monkeypatch.setattr(diagnostics, "_append_json_line", fail_append)
    journal = diagnostics.OutOfBandProgressJournal(
        tmp_path,
        environ=_append_env(deadline=200_000),
        wall_clock_ms=lambda: 100_000,
        pid=49,
    )
    journal.record("private-task", "driver.worker-start", outcome="started")
    journal.close()

    assert journal.failure_path is not None
    encoded = journal.failure_path.read_bytes()
    assert len(encoded) <= 4 * 1024
    assert b"private filesystem detail" not in encoded
    failure = json.loads(encoded)
    assert failure["schema"] == "workbench.out-of-band-progress-failure.v1"
    assert failure["write_failure_count"] == 1
    assert failure["failure"]["category"] == "permission_denied"
    assert failure["failure"]["operation"] == "append-write"
