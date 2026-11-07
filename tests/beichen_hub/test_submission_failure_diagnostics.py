from __future__ import annotations

import json

import pytest

from core.beichen_hub import BeichenApplication, HubRunStatus, InMemoryRunRepository, LLMCoreMaintenanceConfig
from core.beichen_hub import coordinator as coordinator_module
from core.beichen_hub.errors import HUB_XINGSHI_TRACE_WRITE_FAILED, HubRuntimeError

from .runtime_factories import message_event
from .test_coordinator import _GateProcessor, _coordinator


class _SubmissionRecorder:
    def __init__(self, record):
        self.record_submission = record

    def __getattr__(self, _name):
        return lambda *_args, **_kwargs: None


@pytest.mark.parametrize("duplicate,stage", [
    (False, "logical_thread_bind"),
    (False, "on_accepted"),
    (False, "record_submission"),
    (False, "enqueue"),
    (True, "logical_thread_bind"),
    (True, "record_submission"),
    (True, "on_accepted"),
])
@pytest.mark.parametrize("observer_fails", [False, True])
def test_submission_failure_reports_exact_stage_without_changing_outcome(
    monkeypatch, duplicate, stage, observer_fails,
):
    repository = InMemoryRunRepository()
    processor = _GateProcessor()
    observed = []
    order = []
    armed = False
    error = RuntimeError("PRIVATE_PAYLOAD token=PRIVATE_TOKEN I:\\private\\user-data.txt")
    error.code = "test.submission_failed"

    def observe(payload):
        if payload.get("event") == "run.submission_failed":
            observed.append(payload)
            if observer_fails:
                raise OSError("PRIVATE_DIAGNOSTIC_FAILURE")

    def boundary(current):
        order.append(current)
        if armed and stage == current:
            raise error

    coordinator = _coordinator(
        repository, processor, _SubmissionRecorder(lambda *_args: boundary("record_submission")),
        observer=observe, execution_ready=lambda *_args: False,
    )
    original_bind = coordinator._bind_or_inherit_logical_work_thread

    def bind(*args, **kwargs):
        boundary("logical_thread_bind")
        return original_bind(*args, **kwargs)

    monkeypatch.setattr(coordinator, "_bind_or_inherit_logical_work_thread", bind)
    event = message_event(f"submission-diagnostic:{duplicate}:{stage}:{observer_fails}")
    coordinator.start()
    try:
        if duplicate:
            original = coordinator.submit(event)
            before = repository.get(original.run_id).state
        order.clear()
        armed = True
        if stage == "enqueue":
            original_get = repository.get
            fail_once = True

            def get(run_id):
                nonlocal fail_once
                if fail_once:
                    fail_once = False
                    boundary("enqueue")
                return original_get(run_id)

            monkeypatch.setattr(repository, "get", get)
        with pytest.raises(RuntimeError) as captured:
            coordinator.submit(event, on_accepted=lambda _result: boundary("on_accepted"))
        assert captured.value is error
        record = repository.find_by_deduplication_key(event.deduplication_key)
        assert record is not None
        assert not processor.started.is_set()
        assert len(observed) == 1
        diagnostic = observed[0]
        assert diagnostic["stage"] == f"submission.{'duplicate' if duplicate else 'new'}.{stage}"
        assert diagnostic["run_id"] == record.state.run_id
        assert diagnostic["event_id"] == event.event_id
        assert diagnostic["exception_type"] == "RuntimeError"
        assert diagnostic["error_code"] == "test.submission_failed"
        assert diagnostic["origin_module"] == "coordinator.py"
        assert "PRIVATE" not in json.dumps(diagnostic)
        expected_order = (["logical_thread_bind", "record_submission", "on_accepted"] if duplicate
                          else ["logical_thread_bind", "on_accepted", "record_submission", "enqueue"])
        assert order == expected_order[:expected_order.index(stage) + 1]
        if duplicate:
            assert record.state == before
            assert coordinator.queued_count == 1
        else:
            assert record.state.status == HubRunStatus.CANCELLED
            assert record.state.cancellation_reason == (
                f"{HUB_XINGSHI_TRACE_WRITE_FAILED}: submission was not fully scheduled"
            )
            assert coordinator.queued_count == 0
    finally:
        coordinator.stop(graceful_timeout_seconds=0)


@pytest.mark.parametrize("evidence_fails", [False, True])
def test_submission_diagnostic_rejects_private_code_and_never_replaces_original(
    monkeypatch, evidence_fails,
):
    repository = InMemoryRunRepository()
    observed = []
    error = RuntimeError("PRIVATE_PAYLOAD")
    error.code = "I:\\private\\PRIVATE_TOKEN"
    coordinator = _coordinator(repository, _GateProcessor(), observer=observed.append)

    def accepted(_result):
        raise error

    if evidence_fails:
        def broken_evidence(*_args, **_kwargs):
            raise OSError("PRIVATE_DIAGNOSTIC_FAILURE")
        monkeypatch.setattr(coordinator_module, "collect_safe_exception_evidence", broken_evidence)
    coordinator.start()
    try:
        with pytest.raises(RuntimeError) as captured:
            coordinator.submit(message_event("private-submission-diagnostic"), on_accepted=accepted)
        assert captured.value is error
        failures = [item for item in observed if item.get("event") == "run.submission_failed"]
        assert len(failures) == (0 if evidence_fails else 1)
        if failures:
            assert failures[0]["error_code"] == "beichen.submission_failed"
        assert "PRIVATE" not in json.dumps(observed)
        record = repository.find_by_deduplication_key("private-submission-diagnostic")
        assert record.state.status == HubRunStatus.CANCELLED
    finally:
        coordinator.stop(graceful_timeout_seconds=0)


def test_submission_diagnostic_keeps_only_a_registered_hub_error_code():
    observed = []
    coordinator = _coordinator(InMemoryRunRepository(), _GateProcessor(), observer=observed.append)
    event = message_event("known-hub-submission-diagnostic")
    coordinator._record_submission_failure(
        HubRuntimeError(HUB_XINGSHI_TRACE_WRITE_FAILED, "PRIVATE_PAYLOAD"),
        event=event, run_id="run_" + "3" * 32, stage="submission.new.record_submission",
    )
    coordinator._record_submission_failure(
        HubRuntimeError("HUB-PRIVATE-TOKEN", "PRIVATE_PAYLOAD"),
        event=event, run_id="run_" + "3" * 32, stage="submission.new.record_submission",
    )
    assert observed[0]["error_code"] == HUB_XINGSHI_TRACE_WRITE_FAILED
    assert observed[1]["error_code"] == "beichen.submission_failed"
    assert "PRIVATE" not in json.dumps(observed)


@pytest.mark.parametrize("journal_fails,observer_fails,has_observer", [
    (False, False, True),
    (True, False, True),
    (False, True, True),
    (False, False, False),
])
def test_application_submission_diagnostic_uses_existing_operational_journal_once(
    tmp_path, config_dir, monkeypatch, journal_fails, observer_fails, has_observer,
):
    observed = []
    writes = []

    def observer(payload):
        observed.append(payload)
        if observer_fails:
            raise OSError("PRIVATE_OBSERVER_FAILURE")

    app = BeichenApplication(
        project_root=tmp_path, core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
        process_observer=observer if has_observer else None,
    )
    evidence = app.runtime_evidence
    evidence.start()
    original_write = evidence.record_operational_event

    def record(**kwargs):
        writes.append(kwargs)
        if journal_fails:
            raise OSError("PRIVATE_JOURNAL_FAILURE")
        return original_write(**kwargs)

    monkeypatch.setattr(evidence, "record_operational_event", record)
    diagnostic = {
        "event": "run.submission_failed", "component": "beichen.coordinator",
        "run_id": "run_" + "1" * 32, "event_id": "evt_" + "2" * 32,
        "stage": "submission.new.on_accepted", "exception_type": "RuntimeError",
        "error_code": "test.submission_failed",
        "exception_message": "PRIVATE_PAYLOAD", "authority_token": "PRIVATE_TOKEN",
    }
    try:
        assert evidence.debug_enabled is False
        app.runtime._observe(diagnostic)
        assert len(writes) == 1
        assert len(observed) == (1 if has_observer else 0)
        if observed:
            assert observed[0] == diagnostic
        records = [row for row in evidence.system_event_journal.latest(limit=20)
                   if row.get("name") == "run.submission_failed"]
        assert len(records) == (0 if journal_fails else 1)
        if records:
            assert records[0]["record_kind"] == "system"
            assert records[0]["detail"]["stage"] == "submission.new.on_accepted"
            assert records[0]["detail"]["run_id"] == diagnostic["run_id"]
        assert "PRIVATE" not in json.dumps(writes)
        assert "PRIVATE" not in json.dumps(records)
        writes.clear()
        observed.clear()
        app.runtime._observe({"event": "run.activity_changed"})
        assert not writes
        assert len(observed) == (1 if has_observer else 0)
    finally:
        evidence.stop()
