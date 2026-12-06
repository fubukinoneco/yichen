import json
from types import SimpleNamespace

import pytest

from core.beichen_hub.application import BeichenApplication
from core.beichen_hub.contracts import (
    ToolExecutionResult, ToolExecutionStatus, TraceCategory, TraceRecord, TraceSeverity,
    new_execution_id, new_invocation_id, new_run_id, new_tool_call_id, utc_now,
)
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.system_event_journal import SystemEventJournal
from core.beichen_hub.system_event_projection import DiagnosticProjection
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.llm_core.contracts import LLMEvent, LLMRequest


def test_budget_guard_projection_keeps_fixed_decisions_not_private_evidence():
    projection = DiagnosticProjection()
    for name in ("agent.loop_guard", "agent.lifecycle_budget_renewal"):
        assert projection.event_identity(name, "beichen.agent_runner")["name"] == name
    detail = projection.metadata({
        "operation": "tool_batch", "outcome": "fused", "reservation_outcome": "fused",
        "reason": "repeated_blocker", "repeated_windows": 3, "window_limit": 3,
        "account_revision": 4,
        "reason_codes": ["unchanged_usage_review_limit", "PRIVATE-REASON", {},
                         "unchanged_usage_review_limit"],
        "arguments": "PRIVATE-ARGS", "fingerprint": "PRIVATE-FINGERPRINT",
    })
    assert detail["outcome"] == detail["reservation_outcome"] == "fused"
    assert detail["reason"] == "repeated_blocker"
    assert detail["reason_codes"] == ["unchanged_usage_review_limit"]
    assert detail["repeated_windows"] == detail["window_limit"] == 3
    assert detail["account_revision"] == 4
    assert "PRIVATE" not in json.dumps(detail)


def test_context_budget_projection_keeps_estimates_without_private_content():
    projection = DiagnosticProjection()
    detail = projection.trace_detail("agent.context_budget", {
        "run_id": new_run_id(), "estimated_request_tokens": 1234,
        "input_budget_tokens": 1000, "input_limit_tokens": 2048,
        "remaining_input_tokens": 0, "reserved_output_tokens": 512,
        "tool_schema_tokens": 42, "tool_call_count": 37,
        "tool_call_limit": None, "remaining_tool_calls": None,
        "prompt": "PRIVATE-PROMPT", "remaining_money": "PRIVATE-MONEY",
    })
    assert detail["estimated_request_tokens"] == 1234
    assert detail["remaining_input_tokens"] == 0
    assert detail["tool_call_count"] == 37
    assert "tool_call_limit" not in detail
    assert "remaining_money" not in detail
    assert "PRIVATE" not in json.dumps(detail)


def test_handoff_projection_keeps_typed_run_links_not_private_thread_identity():
    projection = DiagnosticProjection()
    source, target, invocation = new_run_id(), new_run_id(), new_invocation_id()
    detail = projection.trace_detail("agent.same_path_safe_boundary_handoff", {
        "source_run_id": source, "target_run_id": target,
        "source_invocation_id": invocation, "target_event_id": "evt_" + "a" * 32,
        "logical_work_thread_id": "PRIVATE-THREAD", "logical_work_thread_generation": 2,
        "goal": "PRIVATE-GOAL",
    })
    assert (detail["source_run_id"], detail["target_run_id"]) == (source, target)
    assert detail["source_invocation_id"] == invocation
    assert detail["logical_work_thread_generation"] == 2
    assert detail["logical_work_thread_id_ref"].startswith("logical_work_thread_id:")
    assert "PRIVATE" not in json.dumps(detail)
    invalid = projection.metadata({"source_run_id": "PRIVATE-RUN", "tool_call_count": True})
    assert "source_run_id" not in invalid and "tool_call_count" not in invalid


@pytest.mark.parametrize("formal", [False, True])
def test_tool_failure_reason_reaches_existing_support_log_without_private_details(tmp_path, formal):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        run_id = new_run_id()
        if formal:
            evidence.trace_repository.bind_xingshi_run(run_id)
        result = ToolExecutionResult(
            execution_id=new_execution_id(), run_id=run_id, invocation_id=new_invocation_id(),
            tool_call_id=new_tool_call_id(), item_index=0, llm_name="engineering_fs_read_zip_text",
            status=ToolExecutionStatus.FAILED, error_code="HUB-ENGINEERING-PATH-INVALID",
            error_message="PRIVATE-ERROR", catalog_generation=1, catalog_hash="0" * 64,
            started_at=utc_now(), finished_at=utc_now(), output={
                "failure": {"stage": "disclosure", "reason": "same_invocation",
                            "recovery_hint": "PRIVATE-HINT"},
                "archive_stage": "member", "archive_reason": "crc_mismatch", "member_index": 2,
                "member_name": "PRIVATE-MEMBER", "source_path": "PRIVATE-PATH",
            },
        )
        XingshiRecorder(evidence.trace_repository).record_tool_execution_result(result, root_event=None)
        rows = [row for row in evidence.system_event_journal.latest()
                if row["name"].endswith("tool.execution.failed")]
        assert len(rows) == 1
        detail = rows[0]["detail"]
        assert (detail["failure_stage"], detail["failure_reason"]) == ("disclosure", "same_invocation")
        assert (detail["archive_reason"], detail["member_index"]) == ("crc_mismatch", 2)
        assert "PRIVATE" not in json.dumps(rows)
        invalid = DiagnosticProjection().metadata({
            "failure_stage": "disclosure", "failure_reason": "PRIVATE-REASON",
            "archive_stage": "member", "archive_reason": "PRIVATE-REASON", "member_index": 9,
        })
        assert not {"failure_stage", "failure_reason", "archive_stage", "archive_reason", "member_index"} & invalid.keys()
    finally:
        evidence.stop()


@pytest.mark.parametrize("formal", [False, True])
def test_shareable_call_summary_is_independent_of_private_trace_and_debug(tmp_path, formal):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        assert evidence.system_event_journal.directory == tmp_path / "system_events" / "support"
        assert evidence.trace_database.path == tmp_path / "full_trace.sqlite3"
        assert not evidence.debug_enabled
        recorder = XingshiRecorder(evidence.trace_repository)
        run_id, invocation_id = new_run_id(), new_invocation_id()
        if formal:
            evidence.trace_repository.bind_xingshi_run(run_id)
        route = {"channel_id": "PRIVATE-CHANNEL", "model_id": "PRIVATE-MODEL"}
        request = LLMRequest(route=route, operation="chat", trace_id=run_id, stream=True,
            input={"messages": [{"role": "user", "content": [{"type": "text", "text": "PRIVATE-PROMPT"}]}]},
            tools=[{"name": "xingshi_get_record", "description": "PRIVATE-DEFINITION"},
                   {"name": "PRIVATE_CUSTOM_TOOL"}])
        recorder.record_llm_request(request, run_id=run_id, invocation_id=invocation_id)
        common = {"task_id": "a" * 32, "request_id": request.request_id, "trace_id": run_id,
                  "route": route, "operation": "chat", "attempt": 1,
                  "timing": {"submitted_at": utc_now(), "queue_seconds": 0.4, "total_seconds": 1.9}}
        recorder.record_llm_event(LLMEvent(**common, event_type="stream.delta", sequence=1,
            data={"text": "PRIVATE-RESPONSE-FRAGMENT"}), run_id=run_id, invocation_id=invocation_id)
        recorder.record_llm_event(LLMEvent(**common, event_type="task.completed", sequence=2,
            data={"text": "PRIVATE-RESPONSE"}, usage={"input_tokens": 123, "output_tokens": 67,
                "total_tokens": 190, "provider_usage": {"input_tokens_details": {"cached_tokens": 12},
                "output_tokens_details": {"reasoning_tokens": 42}, "unknown": "PRIVATE-USAGE"}}),
            run_id=run_id, invocation_id=invocation_id)
        recorder.record_llm_event(LLMEvent(**common, event_type="task.failed", sequence=3,
            error={"code": "REMOTE-005", "module": "REMOTE", "message": "PRIVATE-EXCEPTION", "retryable": True}),
            run_id=run_id, invocation_id=invocation_id)

        rows = evidence.system_event_journal.query(filters={"run_id": run_id})["records"]
        by_name = {row["name"]: row["detail"] for row in rows}
        assert set(by_name) == {"llm.request.submitting", "llm.task.completed", "llm.task.failed"}
        submitted, completed, failed = (by_name[name] for name in (
            "llm.request.submitting", "llm.task.completed", "llm.task.failed"))
        assert submitted["tool_count"] == 2
        assert submitted["tool_names"][0] == "xingshi_get_record"
        assert submitted["tool_names"][1].startswith("tool:")
        assert not submitted["tool_names_truncated"]
        assert submitted["request_id"] == completed["request_id"] == request.request_id
        assert submitted["model_ref"] == completed["model_ref"]
        assert completed["task_id"] == common["task_id"]
        assert completed["usage"] == {"input_tokens": 123, "output_tokens": 67, "total_tokens": 190,
                                      "cached_input_tokens": 12, "reasoning_output_tokens": 42}
        assert (completed["queue_ms"], completed["total_ms"]) == (400, 1900)
        assert failed["usage"] is None
        assert failed["error_code"] == "REMOTE-005"
        assert failed["retryable"] is True
        assert "PRIVATE" not in "".join(path.read_text(encoding="utf-8")
            for path in evidence.system_event_journal.directory.glob("*.jsonl"))
        private_records = evidence.trace_repository.latest_for_run(run_id)
        assert bool(private_records) is not formal
        if not formal:
            assert "llm.stream.delta" in {record.name for record in private_records}
    finally:
        evidence.stop()


def test_only_known_attempt_stages_and_valid_host_link_ids_enter_support(tmp_path):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        run_id = new_run_id()
        detail = {"attempt": 2, "retry": True, "retry_delay_seconds": 1.5,
                  "error": {"code": "REMOTE-005", "message": "PRIVATE-BODY"},
                  "debug": "PRIVATE-DETAIL"}
        common = {"task_id": "b" * 32, "request_id": "c" * 32, "trace_id": run_id,
                  "generation": 1, "channel_id": "PRIVATE-CHANNEL", "model_id": "PRIVATE-MODEL"}
        evidence.record_core_observation({**common, "stage": "provider.call_started", "details": detail})
        evidence.record_core_observation({**common, "stage": "provider.call_failed", "details": detail})
        evidence.record_core_observation({**common, "stage": "event.created", "details": detail})
        evidence.record_operational_event(name="sidecar.host_gateway.failed", severity="error",
            source_component="beichen_hub.sidecar.host_gateway", payload={
                "gateway_request_id": "gateway-" + "d" * 32, "parent_request_id": "PRIVATE-PARENT",
                "operation": "yichen.tool.invoke", "error_code": "sidecar.host_request_timed_out",
            })
        rows = evidence.system_event_journal.latest()
        assert [row["name"] for row in rows] == ["sidecar.host_gateway.failed",
            "llm.core.provider_attempt_failed", "llm.core.provider_attempt_started", "runtime_evidence.started"]
        assert rows[0]["detail"]["gateway_request_id"] == "gateway-" + "d" * 32
        assert rows[1]["detail"]["request_id"] == common["request_id"]
        assert rows[1]["detail"]["run_id"] == run_id
        assert rows[1]["detail"]["attempt"] == 2
        assert rows[1]["detail"]["retry_delay_ms"] == 1500
        assert rows[1]["detail"]["error_code"] == "REMOTE-005"
        assert "PRIVATE" not in json.dumps(rows)
    finally:
        evidence.stop()


def test_diagnostic_storage_failure_does_not_disable_durable_evidence(tmp_path):
    root = tmp_path / "system_events"
    root.write_text("leave this unknown owner file alone", encoding="utf-8")
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        assert evidence.started and evidence.trace_database.started
        health = evidence.health()
        assert health["status"] == "degraded"
        assert health["system_event_journal"]["write_failures"] > 0
        assert health["system_event_journal"]["last_written_at"] is None
        assert root.read_text(encoding="utf-8") == "leave this unknown owner file alone"
    finally:
        evidence.stop()


def test_healthy_scheduler_ticks_do_not_write_support_logs(tmp_path):
    app = BeichenApplication(project_root=tmp_path)
    evidence = app.runtime_evidence
    evidence.start()
    try:
        tick = {"event": "schedule.tick", "status": "succeeded"}
        for _ in range(24):
            app.scheduler._notify_result(True, tick)
        assert [row["name"] for row in evidence.system_event_journal.latest()] == ["runtime_evidence.started"]

        app.scheduler._notify_result(False, {**tick, "status": "failed", "exception_type": "RuntimeError"})
        assert app.automation_registry.failures.snapshot("schedule_event_source")["consecutive_failures"] == 1
        app.scheduler._notify_result(True, tick)
        for _ in range(24):
            app.scheduler._notify_result(True, tick)
        assert app.automation_registry.failures.snapshot("schedule_event_source")["consecutive_failures"] == 0

        app.xingshi_graph.recorder.record_process_event({"event": "schedule.submitted",
            "component": "beichen.scheduler", "schedule_id": "sched_" + "a" * 32, "run_id": new_run_id()})
        app.observe_automation_result("system_event_journal_maintenance", success=True, summary={"deleted_files": []})
        rows = evidence.system_event_journal.latest()
        assert [row["name"] for row in rows] == ["automation.owner_result", "schedule.submitted",
            "automation.owner_result", "automation.owner_result", "runtime_evidence.started"]
        assert [(row["detail"]["task_name"], row["detail"]["status"]) for row in rows
                if row["name"] == "automation.owner_result"] == [
            ("system_event_journal_maintenance", "succeeded"),
            ("schedule_event_source", "succeeded"), ("schedule_event_source", "failed"),
        ]
    finally:
        evidence.stop()


def test_healthy_heartbeats_are_quiet_but_real_repairs_keep_evidence(tmp_path):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    try:
        trace = evidence.trace_repository
        recorder = XingshiRecorder(trace)
        for _ in range(8):
            recorder.record_process_event({"event": "llm_core.heartbeat.healthy",
                "component": "llm_core_health_maintenance", "status": "healthy", "action": "none"})
            recorder.record_process_event({"event": "module_health.heartbeat",
                "component": "module_health_maintenance", "status": "healthy", "modules": [
                    {"module_id": "capability_registry", "healthy": True, "repair_result": None}]})
        assert [row["name"] for row in evidence.system_event_journal.latest()] == ["runtime_evidence.started"]
        assert len(trace.latest()) == 16  # The shareable projection cannot rewrite private evidence.
        for _ in range(2):
            recorder.record_process_event({"event": "module_health.heartbeat",
                "component": "module_health_maintenance", "status": "healthy", "modules": [
                    {"module_id": "capability_registry", "healthy": True, "repair_result": {"generation": 42}}]})
        rows = evidence.system_event_journal.latest()
        assert [row["name"] for row in rows] == ["module_health.heartbeat", "module_health.heartbeat",
            "runtime_evidence.started"]
        assert [row["detail"]["repair_count"] for row in rows[:2]] == [1, 1]

        for module_id in ("runtime_state", "runtime_state", "llm_gateway"):
            recorder.record_process_event({"event": "module_health.heartbeat",
                "component": "module_health_maintenance", "status": "degraded", "modules": [
                    {"module_id": module_id, "healthy": False, "status": "degraded", "repair_result": None}]})
        changed, summary, initial = evidence.system_event_journal.latest(limit=3)
        assert changed["severity"] == initial["severity"] == "warning"
        assert changed["detail"]["unhealthy_modules"][0]["module"] == "llm_gateway"
        assert summary["name"] == "system_events.monitoring_repeated"
        assert summary["detail"]["repeat_count"] == 1
        assert summary["detail"]["latest"]["unhealthy_modules"][0]["module"] == "runtime_state"
    finally:
        evidence.stop()


def test_monitoring_repeat_counts_survive_new_error_recovery_and_stop(tmp_path, monkeypatch):
    from core.beichen_hub import system_event_journal as module

    clock = [100.0]
    monkeypatch.setattr(module, "time", SimpleNamespace(monotonic=lambda: clock[0]))
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    journal = evidence.system_event_journal

    def owner_error(error_type, count):
        evidence.record_operational_event(name="automation.owner_result", severity="error",
            source_component="beichen.automation", payload={"task_name": "schedule_event_source",
                "status": "failed", "exception_type": error_type, "consecutive_failures": count})

    def scheduler_error(**metadata):
        evidence.trace_repository.save(TraceRecord(category=TraceCategory.ERROR, name="scheduler.tick_failed",
            severity=TraceSeverity.ERROR, source_component="beichen.scheduler",
            payload={"exception_type": "RuntimeError", **metadata}))

    def summaries():
        return [row["detail"] for row in journal.latest() if row["name"] == "system_events.monitoring_repeated"]

    try:
        for count in range(1, 6):
            owner_error("RuntimeError", count)
            scheduler_error()
        assert [row["name"] for row in journal.latest()] == ["scheduler.tick_failed", "automation.owner_result",
            "runtime_evidence.started"]
        assert journal.health()["pending_monitor_repeats"] == 8

        clock[0] += 60.0
        with journal._lock:
            journal._flush_monitor_episodes(clock[0])
        assert sorted((row["observation"], row["repeat_count"]) for row in summaries()) == [
            ("automation.owner_result", 4), ("scheduler.tick_failed", 4)]
        owner_summary = next(row for row in summaries() if row["observation"] == "automation.owner_result")
        assert owner_summary["latest"]["consecutive_failures"] == 5

        # Real requests are not merged, even when the private task ID is not printable.
        scheduler_error(task_id="PRIVATE_TASK_A")
        scheduler_error(task_id="PRIVATE_TASK_B")
        assert sum(row["name"] == "scheduler.tick_failed" for row in journal.latest()) == 3
        assert "PRIVATE_TASK" not in json.dumps(journal.latest())
        assert len(evidence.trace_repository.latest()) == 7

        owner_error("RuntimeError", 6)
        owner_error("ValueError", 7)
        assert journal.latest(limit=1)[0]["detail"]["exception_type"] == "ValueError"
        assert summaries()[0]["repeat_count"] == 1 and summaries()[0]["latest"]["exception_type"] == "RuntimeError"
        owner_error("ValueError", 8)
        evidence.record_operational_event(name="automation.owner_result", severity="info",
            source_component="beichen.automation", payload={"task_name": "schedule_event_source", "status": "succeeded"})
        assert journal.latest(limit=1)[0]["detail"]["status"] == "succeeded"
        assert summaries()[0]["latest"]["exception_type"] == "ValueError"
        assert journal.health()["pending_monitor_repeats"] == 0

        owner_error("ValueError", 1)
        owner_error("ValueError", 2)
        assert journal.latest(limit=1)[0]["detail"]["consecutive_failures"] == 1
    finally:
        evidence.stop()
    assert summaries()[0]["repeat_count"] == 1 and summaries()[0]["latest"]["consecutive_failures"] == 2


@pytest.mark.parametrize("capability, alias", [
    ("beichen.xingshi.query_business", "xingshi_query"),
    ("beichen.xingshi.get_business", "xingshi_get_record"),
    ("beichen.xingshi.mutate_business", "xingshi_mutate_business"),
    ("xsy.notebook.ledger_query", "xsy_ledger_query"),
    ("xsy.notebook.ledger_write", "xsy_ledger_write"),
    ("xsy.notebook.ledger_clear", "xsy_ledger_clear"),
])
def test_official_diagnostic_tool_names_remain_usable(capability, alias):
    detail = DiagnosticProjection().metadata({"llm_name": alias, "capability_id": capability})
    assert detail == {"llm_name": alias, "capability_id": capability}


def test_ascii_user_labels_codes_and_token_like_fields_are_not_written_verbatim(tmp_path):
    journal = SystemEventJournal(tmp_path / "support")
    journal.start()
    try:
        secret_fields = {
            "stage": "source.user_acquisition", "operation": "yichen.tool.merger_private",
            "status": "ClientPrivateStatus", "task_name": "PlansToAcquireStartup",
            "job_id": "job.secret_roadmap", "step_id": "step.secret_roadmap",
            "node_id": "node.private_20261109", "period_key": "private_period_20261109",
            "scope": "secret-account", "diagnostic_code": "HUB-NOT-A-REGISTERED-CODE",
            "error_code": "PRIVATE_ASCII_TOKEN_0137824198", "exception_type": "PrivateClassName",
            "reason_code": "CONFIDENTIAL_REASON", "origin_module": "CustomerInternalModule.py",
            "origin_function": "hiddenFunction", "diagnostic_stack_fingerprint": "d2" * 32,
            "capability_id": "beichen.xingshi.private_custom_action", "llm_name": "xsy_private_custom_action",
            "parent_request_id": "privateParentRequest1",
            # Valid identifier syntax for different fields is still not a match.
            "gateway_request_id": "inv_" + "b" * 32, "run_id": "c" * 32,
        }
        name = "xingshi.formal.private_event_name"
        component = "beichen.custom_private_component"
        for _ in range(2):
            journal.record_operational_event(name=name, severity="error", source_component=component,
                payload=secret_fields)
        journal.record_operational_event(name="sidecar.host_gateway.failed", severity="error",
            source_component="beichen_hub.sidecar.host_gateway", payload={
                "operation": "yichen.tool.invoke", "stage": "host.response_timeout",
                "error_code": "sidecar.host_request_timed_out", "failure_code": "xingshi.business.invalid_payload",
            })
        rows = journal.latest()
        assert rows[0]["detail"] == {"operation": "yichen.tool.invoke", "stage": "host.response_timeout",
            "error_code": "sidecar.host_request_timed_out", "failure_code": "xingshi.business.invalid_payload"}
        first, second = rows[1:]
        assert first["name"] == second["name"] == "system_events.unclassified"
        assert first["source_component"] == "beichen.unknown_component"
        assert first["event_name_ref"] == second["event_name_ref"]
        assert first["source_component_ref"] == second["source_component_ref"]
        assert first["detail"]["error_code_ref"] == second["detail"]["error_code_ref"]
        assert first["detail"]["task_name_ref"].startswith("task_name:")
        assert "gateway_request_id" not in first["detail"] and "run_id" not in first["detail"]
        body = next(journal.directory.glob("*.jsonl")).read_text(encoding="utf-8")
        for private_value in (*secret_fields.values(), name, component):
            assert private_value not in body

        projection = DiagnosticProjection()
        terminal = projection.trace_detail("llm.task.failed", {"error": {"code": secret_fields["error_code"]}})
        assert "error_code" not in terminal
        assert terminal["error_code_ref"].startswith("error_code:")
        assert terminal["usage"] is None
    finally:
        journal.stop()
