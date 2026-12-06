import json
from datetime import datetime, timedelta, timezone
from types import SimpleNamespace

import pytest

from core.beichen_hub.application import BeichenApplication, RuntimeHubSettingsStore, Module01RuntimeRevisionConflict
from core.beichen_hub.contracts import TraceCategory, TraceRecord
from core.beichen_hub.native_frontend import NativePseudoFrontend, _load_page_template
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.system_event_journal import SystemEventJournal
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder


def test_debug_settings_strict_cas_and_reload_preserve_other_policy(tmp_path):
    path = tmp_path / "hub_settings.json"
    store = RuntimeHubSettingsStore(path)
    original = store.load_module01_runtime()
    assert original.xingshi_debug.details_enabled is False
    updated = store.update_module01_runtime(expected_revision=original.revision,
        agent_updates={}, responsibility_updates={}, xingshi_debug_updates={"details_enabled": True})
    assert updated.agent == original.agent
    assert updated.responsibility == original.responsibility
    assert updated.conversation_debug == original.conversation_debug
    assert json.loads(path.read_text())["module01_runtime"]["xingshi_debug"] == {"details_enabled": True}
    with pytest.raises(Module01RuntimeRevisionConflict):
        store.update_module01_runtime(expected_revision=original.revision,
            agent_updates={}, responsibility_updates={}, xingshi_debug_updates={"details_enabled": False})
    with pytest.raises(ValueError):
        store.update_module01_runtime(expected_revision=updated.revision,
            agent_updates={}, responsibility_updates={}, xingshi_debug_updates={"details_enabled": "yes"})
    assert RuntimeHubSettingsStore(path).load_module01_runtime().xingshi_debug.details_enabled


def test_debug_page_and_update_use_backend_revision(tmp_path):
    store = RuntimeHubSettingsStore(tmp_path / "hub_settings.json")
    journal = SystemEventJournal(tmp_path / "events")
    def update(**values):
        value = store.update_module01_runtime(**values)
        journal.set_debug_enabled(value.xingshi_debug.details_enabled)
        return value
    frontend = object.__new__(NativePseudoFrontend)
    frontend.application = SimpleNamespace(module01_runtime_settings=store.load_module01_runtime,
        update_module01_runtime_policy=update, runtime_evidence=journal,
        xingshi_debug_sync_state=lambda: {"host_applied_revision": None, "host_sync": "not_connected"})
    before = frontend._debug_settings_payload()
    result = frontend._update_debug_settings({"expected_revision": before["revision"],
        "xingshi_debug": {"details_enabled": True}})
    assert result["settings"]["effective"]["python"] is True
    with pytest.raises(ValueError):
        frontend._update_debug_settings({"expected_revision": 1,
            "xingshi_debug": {"details_enabled": True, "cot_enabled": True}})
    page = _load_page_template()
    assert page.index('["basic-status", "状态概览"') < page.index('["basic-debug", "debug控制"')
    assert 'await loadDebugControls()' in page


def test_debug_disabled_does_not_evaluate_payload_and_enabled_is_private_bounded(tmp_path):
    journal = SystemEventJournal(tmp_path)
    journal.start()
    try:
        assert journal.record_debug_event(name="xingshi.context", source_component="xingshi",
            payload=lambda: pytest.fail("disabled payload must be lazy")) is False
        journal.set_debug_enabled(True)
        assert journal.record_debug_event(name="xingshi.context", source_component="xingshi", payload={
            "stage": "sources_exhausted", "sources_exhausted": True, "finish_sealed": False,
            "business_committed": False, "ledger_cleanup": False,
            "prompt": "private prompt", "api_key": "private key", "elapsed_ms": 42})
        journal._debug_queue.join()
        text = next(tmp_path.glob("system_events_*.jsonl")).read_text(encoding="utf-8")
        assert "private" not in text
        detail = json.loads(text.splitlines()[0])["detail"]
        assert detail["sources_exhausted"] is True
        assert detail["business_committed"] is False
        assert detail["elapsed_ms"] == 42
    finally:
        journal.stop()


def test_debug_capacity_and_repeat_limiter_leave_drop_summary(tmp_path):
    journal = SystemEventJournal(tmp_path, daily_max_bytes=4096)
    journal.start()
    journal.set_debug_enabled(True)
    try:
        for _ in range(3):
            journal.record_debug_event(name="xingshi.host.stage", source_component="xingshi_formal_host",
                payload={"count": 1})
        for index in range(40):
            journal.record_debug_event(name=f"xingshi.stage_{index}", source_component="xingshi", payload={"count": index})
        journal._debug_queue.join()
    finally:
        journal.stop()
    path = next(tmp_path.glob("system_events_*.jsonl"))
    rows = [json.loads(row) for row in path.read_text().splitlines()]
    assert path.stat().st_size <= 4096
    assert sum(row["name"] == "xingshi.host.stage" for row in rows) == 1
    assert any(row["name"] == "system_events.dropped" for row in rows)


@pytest.mark.parametrize("field", [
    "stage", "job_id", "step_id", "run_id", "invocation_id", "tool_call_id",
    "reason_code", "error_code", "status", "operation", "attempt", "revision",
])
def test_debug_repeat_limiter_preserves_distinct_host_metadata(tmp_path, monkeypatch, field):
    import core.beichen_hub.system_event_journal as module

    monkeypatch.setattr(module, "time", SimpleNamespace(monotonic=lambda: 100.0))
    journal = SystemEventJournal(tmp_path)
    journal.start()
    journal.set_debug_enabled(True)
    try:
        original = {"stage": "step_started", "job_id": "job-1", "step_id": "step-1",
            "reason_code": "accepted", "attempt": 1, "revision": 1}
        alternate = {"run_id": "run_" + "a" * 32, "invocation_id": "inv_" + "a" * 32,
                     "tool_call_id": "call_" + "a" * 32, "attempt": 2, "revision": 2}
        changed = {**original, field: alternate.get(field, "other")}
        for detail in (original, changed, dict(original)):
            assert journal.record_debug_event(name="xingshi.host.stage",
                source_component="xingshi_formal_host", payload=detail)
        journal._debug_queue.join()
    finally:
        journal.stop()
    rows = journal.latest()
    debug_rows = [row for row in rows if row["record_kind"] == "debug"]
    assert len(debug_rows) == 2
    assert {json.dumps(row["detail"], sort_keys=True) for row in debug_rows} == {
        json.dumps(journal._projection.metadata(value), sort_keys=True) for value in (original, changed)}
    assert sum(row["detail"]["counts"].get("repeat_limited", 0)
        for row in rows if row["name"] == "system_events.dropped") == 1


def test_debug_repeat_limiter_preserves_severity_changes(tmp_path, monkeypatch):
    import core.beichen_hub.system_event_journal as module

    monkeypatch.setattr(module, "time", SimpleNamespace(monotonic=lambda: 100.0))
    journal = SystemEventJournal(tmp_path)
    journal.start()
    journal.set_debug_enabled(True)
    try:
        for severity in ("info", "error", "error"):
            assert journal.record_debug_event(name="xingshi.host.stage",
                source_component="xingshi_formal_host", payload={"stage": "step_failed"},
                severity=severity)
        journal._debug_queue.join()
    finally:
        journal.stop()
    rows = journal.latest()
    assert sorted(row["severity"] for row in rows if row["record_kind"] == "debug") == ["error", "info"]
    assert sum(row["detail"]["counts"].get("repeat_limited", 0)
        for row in rows if row["name"] == "system_events.dropped") == 1


def test_debug_capacity_never_discards_normal_system_records(tmp_path):
    journal = SystemEventJournal(tmp_path, daily_max_bytes=4096)
    journal.start()
    try:
        for index in range(20):
            journal.record_operational_event(name=f"ordinary.{index}", severity="error",
                source_component="normal", payload={"status": "failed", "run_id": "run_" + "a" * 32,
                    "event_id": "evt_" + "b" * 32, "task_id": "c" * 32})
        rows = journal.latest(limit=100)
        assert len(rows) == 20
        assert sum(path.stat().st_size for path in tmp_path.glob("*.jsonl")) > 4096
    finally:
        journal.stop()


def test_retention_is_read_only_and_legacy_config_is_normalized():
    config = XingshiConfig(system_event_retention_hours=36, system_event_cleanup_hour=12)
    assert config.system_event_retention_hours == 168
    assert config.system_event_cleanup_hour == 0
    assert BeichenApplication._validated_automation_settings("system_event_journal_maintenance",
        {"check_interval_seconds": 60}) == {"check_interval_seconds": 60}
    with pytest.raises(ValueError):
        BeichenApplication._validated_automation_settings("system_event_journal_maintenance",
            {"check_interval_seconds": 60, "retention_hours": 36, "cleanup_hour": 12})


def test_retention_catches_up_with_debug_off_and_keeps_seven_utc_dates(tmp_path, monkeypatch):
    import core.beichen_hub.system_event_journal as module
    now = datetime(2026, 10, 14, 0, 1, tzinfo=timezone.utc)
    monkeypatch.setattr(module, "utc_now", lambda: now)
    for offset in range(10):
        (tmp_path / f"system_events_{(now.date()-timedelta(days=offset)).isoformat()}.jsonl").touch()
    journal = SystemEventJournal(tmp_path)
    journal.start()
    try:
        assert journal.debug_enabled is False
        assert len(list(tmp_path.glob("*.jsonl"))) == 7
        future = now + timedelta(days=1)
        monkeypatch.setattr(module, "utc_now", lambda: future)
        journal.record_operational_event(name="test", source_component="test", severity="info", payload={})
        assert len(list(tmp_path.glob("*.jsonl"))) == 7
    finally:
        journal.stop()


def test_xingshi_diagnostic_never_gets_sqlite_copy_but_business_records_do(tmp_path):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        diagnostic = TraceRecord(category=TraceCategory.RUNTIME_EVENT, name="xingshi.sources.synced",
            source_component="xingshi", payload={"prompt": "never store this", "count": 4})
        evidence.trace_repository.save(diagnostic)
        assert evidence.trace_repository.latest() == ()
        evidence.set_debug_enabled(True)
        evidence.trace_repository.save(diagnostic)
        evidence.system_event_journal._debug_queue.join()
        assert evidence.trace_repository.latest() == ()
        business = TraceRecord(category=TraceCategory.RUNTIME_EVENT, name="information.finalized",
            source_component="xingshi", payload={"receipt_id": "business-receipt"})
        evidence.trace_repository.save(business)
        assert evidence.trace_repository.get(business.trace_record_id) == business
    finally:
        evidence.stop()


@pytest.mark.parametrize("enabled", [False, True])
def test_formal_tool_failure_keeps_identity_and_gates_safe_exception_detail(tmp_path, enabled):
    from core.beichen_hub.contracts import ToolExecutionStatus

    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        evidence.set_debug_enabled(enabled)
        trace = evidence.trace_repository
        trace.bind_xingshi_run("run_" + "1" * 32)
        result = SimpleNamespace(run_id="run_" + "1" * 32, invocation_id="inv_" + "2" * 32,
            tool_call_id="call_" + "3" * 32, llm_name="xingshi_formal_source",
            status=ToolExecutionStatus.FAILED, error_code="HUB-CAPABILITY-HANDLER-FAILED",
            result_bytes=0)
        XingshiRecorder(trace).record_tool_execution_result(result, root_event=None,
            internal_error={"exception_message": "private memory and credentials",
                "safe_evidence": {"exception_type": "ValueError",
                    "diagnostic_code": "xingshi.formal.reading_index_invalid",
                    "origin_module": "formal_material_index.py", "origin_function": "validate",
                    "origin_line": 123, "diagnostic_stack_fingerprint": "a" * 64}})
        evidence.system_event_journal._debug_queue.join()
        records = evidence.system_event_journal.latest(limit=20)
        ordinary = [row for row in records if row["name"] == "xingshi.tool.execution.failed" and row["record_kind"] == "system"]
        assert len(ordinary) == 1
        detail = ordinary[0]["detail"]
        assert detail["tool_call_id"] == result.tool_call_id
        assert detail["llm_name"] == result.llm_name
        assert detail["exception_type"] == "ValueError"
        assert detail["diagnostic_code"] == "xingshi.formal.reading_index_invalid"
        assert "origin_module" not in detail
        debug = [row for row in records if row["record_kind"] == "debug"
            and row["name"] == "tool.execution.failed"]
        assert bool(debug) is enabled
        if enabled:
            assert "origin_module" not in debug[0]["detail"]
            assert debug[0]["detail"]["origin_module_ref"].startswith("origin_module:")
            assert debug[0]["detail"]["origin_line"] == 123
        assert "private" not in json.dumps(records)
        assert trace.latest() == ()
    finally:
        evidence.stop()
