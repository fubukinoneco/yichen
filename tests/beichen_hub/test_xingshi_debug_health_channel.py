import threading
import time
import json
from types import SimpleNamespace

import pytest

from core.beichen_hub.application import BeichenApplication, RuntimeHubSettingsStore
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.system_event_journal import SystemEventJournal


def _health_payload():
    return {"schema_version": 1, "reporter_id": "formal-worker",
        "observed_at_unix_ms": int(time.time() * 1000), "ttl_seconds": 60,
        "runtime_ready": False, "worker_alive": True, "scheduler_alive": True,
        "postgres_ready": False, "analysis_ready": False, "backup_ready": False,
        "analysis_tasks_ready": False, "runtime_status": "starting", "worker_status": "healthy",
        "scheduler_status": "healthy", "postgres_status": "starting", "analysis_status": "starting"}


def _application(tmp_path, *, enabled=True):
    application = object.__new__(BeichenApplication)
    store = RuntimeHubSettingsStore(tmp_path / "hub_settings.json")
    settings = store.load_module01_runtime()
    settings = store.update_module01_runtime(expected_revision=settings.revision, agent_updates={},
        responsibility_updates={}, xingshi_debug_updates={"details_enabled": enabled})
    application._module01_runtime = settings
    application._module01_runtime_lock = threading.RLock()
    application._xingshi_formal_health_lock = threading.RLock()
    application._xingshi_formal_health_report = None
    application._xingshi_formal_health_received_at_unix_ms = None
    application._xingshi_debug_host_seen = False
    application._xingshi_debug_host_applied_revision = None
    application._xingshi_debug_host_ack_observed_at_unix_ms = None
    application._xingshi_debug_drop_counts = {}
    journal = SystemEventJournal(tmp_path / "events")
    journal._started = True
    journal.set_debug_enabled(enabled)
    application.runtime_evidence = SimpleNamespace(debug_enabled=enabled,
        record_debug_event=journal.record_debug_event)
    accepted = []
    def update(report):
        accepted.append(report)
        application._xingshi_formal_health_report = report
        application._xingshi_formal_health_received_at_unix_ms = int(time.time() * 1000)
        return {"schema_version": 1, "accepted": True, "unchanged_health": "test-projection"}
    application.update_xingshi_formal_health = update
    return application, journal, accepted


class _Responder:
    result = None
    failure = None
    def complete(self, result):
        self.result = result
    def fail(self, code, **kwargs):
        self.failure = code


def _report(application, payload):
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.application = application
    responder = _Responder()
    runtime._handle_xingshi_formal_health_update(SimpleNamespace(payload=payload), responder)
    return responder


def test_legacy_health_wire_is_unchanged(tmp_path):
    application, journal, accepted = _application(tmp_path)
    responder = _report(application, _health_payload())
    assert responder.failure is None and len(accepted) == 1
    assert responder.result == {"schema_version": 1, "accepted": True, "unchanged_health": "test-projection"}
    assert journal._debug_queue.empty()
    assert application.xingshi_debug_sync_state()["host_sync"] == "not_connected"


@pytest.mark.parametrize("channel", [None, {}, {"schema_version": True, "applied_revision": 1, "events": []},
    {"schema_version": 1, "applied_revision": True, "events": []},
    {"schema_version": 1, "applied_revision": 1, "events": [{"stage": "submit"}] * 33},
    {"schema_version": 1, "applied_revision": 1, "events": [{"stage": "submit", "detail": "private body text"}]},
    {"schema_version": 1, "applied_revision": 1, "events": [{"stage": "submit", "prompt": "secret"}]},
    {"schema_version": 1, "applied_revision": 1, "events": [{"stage": "submit", "step_id": "x" * 65537}]},
])
def test_malformed_or_large_debug_does_not_reject_health(tmp_path, channel):
    application, journal, accepted = _application(tmp_path)
    responder = _report(application, {**_health_payload(), "debug_channel": channel})
    assert responder.failure is None and len(accepted) == 1
    assert responder.result["accepted"] is True
    assert responder.result["debug_channel"] == {"schema_version": 1, "settings_revision": 1, "details_enabled": True}
    assert application.xingshi_debug_sync_state()["host_sync"] == "not_connected"
    assert journal._debug_queue.empty()
    assert application._xingshi_debug_drop_counts["malformed_batch"] == 1


def test_empty_batch_confirms_revision_and_event_metadata_only_queues_without_io(tmp_path, monkeypatch):
    application, journal, accepted = _application(tmp_path)
    monkeypatch.setattr(journal, "_append", lambda *args, **kwargs: pytest.fail("health cannot do diagnostic disk I/O"))
    responder = _report(application, {**_health_payload(), "debug_channel": {
        "schema_version": 1, "applied_revision": 1, "events": []}})
    assert responder.failure is None
    assert application.xingshi_debug_sync_state()["host_sync"] == "synced"
    event = {"stage": "sources_exhausted", "step_id": "step-7", "detail": "source_end",
        "sources_exhausted": True, "finish_sealed": False, "business_committed": False,
        "ledger_cleanup": False, "elapsed_ms": 10}
    responder = _report(application, {**_health_payload(), "debug_channel": {
        "schema_version": 1, "applied_revision": 1, "events": [event]}})
    assert responder.failure is None and len(accepted) == 2
    queued = journal._debug_queue.get_nowait()
    assert queued["name"] == "xingshi.host.stage"
    assert queued["source_component"] == "xingshi_formal_host"
    assert queued["detail"]["reason_code"] == "source_end"
    assert "step_id" not in queued["detail"]
    assert queued["detail"]["step_id_ref"].startswith("step_id:")
    assert queued["detail"]["sources_exhausted"] is True
    assert queued["detail"]["business_committed"] is False


@pytest.mark.parametrize("enabled, applied, reason", [(False, 1, "disabled_batch"), (True, 0, "stale_batch")])
def test_disabled_and_old_revision_bodies_are_not_evaluated_or_written(tmp_path, enabled, applied, reason):
    application, journal, accepted = _application(tmp_path, enabled=enabled)
    class Poison:
        def __str__(self):
            pytest.fail("discarded event body must not be evaluated")
        def __repr__(self):
            pytest.fail("discarded event body must not be evaluated")
    responder = _report(application, {**_health_payload(), "debug_channel": {
        "schema_version": 1, "applied_revision": applied, "events": [Poison()]}})
    assert responder.failure is None and len(accepted) == 1
    assert journal._debug_queue.empty()
    assert application._xingshi_debug_drop_counts[reason] == 1
    assert application.xingshi_debug_sync_state()["host_sync"] == "not_connected"


def test_invalid_debug_cannot_change_prior_ack_and_expiry_disconnects_host(tmp_path, monkeypatch):
    application, journal, _ = _application(tmp_path)
    payload = _health_payload()
    _report(application, {**payload, "debug_channel": {"schema_version": 1, "applied_revision": 1, "events": []}})
    assert application.xingshi_debug_sync_state()["host_sync"] == "synced"
    _report(application, {**payload, "debug_channel": {"schema_version": 1, "applied_revision": 0, "events": [{}]}})
    assert application._xingshi_debug_host_applied_revision == 1
    monkeypatch.setattr("core.beichen_hub.application.time.time", lambda: payload["observed_at_unix_ms"] / 1000 + 61)
    assert application.xingshi_debug_sync_state()["host_sync"] == "not_connected"
    assert journal._debug_queue.empty()


def test_new_ack_waits_for_new_revision_and_health_still_uses_strict_original_dto(tmp_path):
    application, journal, accepted = _application(tmp_path)
    response = _report(application, {**_health_payload(), "debug_channel": {
        "schema_version": 1, "applied_revision": 0, "events": []}})
    assert response.failure is None and len(accepted) == 1
    state = application.xingshi_debug_sync_state()
    assert state["host_applied_revision"] == 0 and state["host_sync"] == "waiting"
    rejected = _report(application, {**_health_payload(), "unknown_business_field": True,
        "debug_channel": {"schema_version": 1, "applied_revision": 1, "events": []}})
    assert rejected.failure == "xingshi.formal.health_request_invalid"
    assert len(accepted) == 1 and journal._debug_queue.empty()


def test_total_batch_budget_and_stopped_worker_do_not_claim_sync(tmp_path):
    application, journal, accepted = _application(tmp_path)
    event = {key: "x" * 128 for key in (
        "stage", "run_id", "event_id", "invocation_id", "tool_call_id", "task_id", "trace_id",
        "request_id", "job_id", "operation", "status", "exception_type", "reason_code",
        "scope", "node_id", "period_key", "step_id")}
    for key in reversed(event):
        excess = len(json.dumps(event, separators=(",", ":")).encode()) - 2048
        if excess <= 0:
            break
        event[key] = event[key][:max(1, len(event[key]) - excess)]
    assert len(json.dumps(event, separators=(",", ":")).encode()) == 2048
    payload = _health_payload()
    response = _report(application, {**payload, "debug_channel": {
        "schema_version": 1, "applied_revision": 1, "events": [event] * 32}})
    assert response.failure is None and len(accepted) == 1
    assert journal._debug_queue.empty()
    assert application._xingshi_debug_drop_counts["malformed_batch"] == 1
    response = _report(application, {**payload, "worker_alive": False, "worker_status": "stopped",
        "debug_channel": {"schema_version": 1, "applied_revision": 1, "events": []}})
    assert response.failure is None and len(accepted) == 2
    assert application.xingshi_debug_sync_state()["host_sync"] == "not_connected"
