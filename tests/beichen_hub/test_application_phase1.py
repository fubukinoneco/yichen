from __future__ import annotations

import json
import threading
import time
from pathlib import Path

import pytest
from pydantic import ValidationError

from core.beichen_hub import (
    AbilityProtocol,
    AgentConfig,
    BeichenApplication,
    ControlMode,
    HubRunStatus,
    LLMCoreMaintenanceConfig,
    NativeFrontendAdapter,
    ProtocolNode,
    ProtocolNodeType,
    ToolCallItem,
    ToolExecutionContext,
    TraceCategory,
    TraceRecord,
    work_mode_scope_key,
)
from core.beichen_hub.application import (
    RuntimeHubSettingsStore,
    _normalize_xingshi_automation_tasks,
)
from core.beichen_hub.capabilities import GovernanceCallerBinding
from core.beichen_hub.errors import HUB_SEQUENCE_PROTOCOL_UNKNOWN
from core.beichen_hub.sequence_protocol.guidance import BEICHEN_OPERATING_GUIDE_ID
from core.beichen_hub.responsibility import ResponsibilityConfig
from core.beichen_hub.contracts import WorkModeDefinition, new_invocation_id, new_run_id
from core.shared.sequence_external_contract import CHART_DESIGN_ID, MEDIA_PLAN_ID

from .runtime_factories import message_event


def wait_until(predicate, timeout: float = 10) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.02)
    raise AssertionError("condition was not reached")


def test_generic_module_health_sweep_does_not_own_llm_repair(
    tmp_path: Path,
    config_dir: Path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )

    llm_target = next(
        target
        for target in app._module_health_targets()
        if target.module_id == "llm_gateway"
    )

    assert llm_target.repair is None


def test_approval_review_and_directory_scope_are_registered_in_the_application(tmp_path):
    app = BeichenApplication(project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    app.start()
    try:
        catalog = app.capability_registry.snapshot(app.persona_store.resolve_work_mode("approval-fixture"), ControlMode.PROJECT)
        assert {"engineering_request_root_access", "review_tool_approval"} <= {item.llm_name for item in catalog.capabilities}
        assert app.capability_executor._approval_reviews is app.tool_approval_reviews
        assert app.capability_executor._execution_outcome_observer.__self__ is app.engineering_directory_access
    finally:
        app.stop()


def test_runtime_hub_settings_serializes_timezone_update_and_history_lock(
    tmp_path: Path,
) -> None:
    for index in range(24):
        path = tmp_path / f"hub-settings-{index}.json"
        update_store = RuntimeHubSettingsStore(path)
        lock_store = RuntimeHubSettingsStore(path)
        update_store.write_time_settings("Asia/Shanghai")
        barrier = threading.Barrier(3)
        outcomes: dict[str, str] = {}

        def update_timezone() -> None:
            barrier.wait()
            try:
                update_store.write_time_settings("Asia/Hong_Kong")
            except ValueError as exc:
                outcomes["update"] = str(exc)
            else:
                outcomes["update"] = "completed"

        def lock_timezone() -> None:
            barrier.wait()
            try:
                lock_store.lock_time_settings("Asia/Shanghai")
            except ValueError as exc:
                outcomes["lock"] = str(exc)
            else:
                outcomes["lock"] = "completed"

        update_thread = threading.Thread(target=update_timezone)
        lock_thread = threading.Thread(target=lock_timezone)
        update_thread.start()
        lock_thread.start()
        barrier.wait()
        update_thread.join(timeout=5)
        lock_thread.join(timeout=5)
        assert not update_thread.is_alive()
        assert not lock_thread.is_alive()

        settings = RuntimeHubSettingsStore(path).load_time_settings()
        final_state = (
            settings["timezone"],
            settings["locked_timezone"],
            outcomes["update"],
            outcomes["lock"],
        )
        assert final_state in {
            (
                "Asia/Hong_Kong",
                None,
                "completed",
                "xingshi.formal.timezone_lock_mismatch",
            ),
            (
                "Asia/Shanghai",
                "Asia/Shanghai",
                "xingshi.formal.timezone_history_locked",
                "completed",
            ),
        }


@pytest.mark.parametrize(
    "initial_state",
    ("missing", "invalid_json", "invalid_lock"),
)
def test_runtime_hub_settings_recovers_proven_history_and_persists_lock(
    tmp_path: Path,
    initial_state: str,
) -> None:
    for index in range(8):
        path = tmp_path / f"hub-history-recovery-{initial_state}-{index}.json"
        if initial_state == "invalid_json":
            path.write_text('{"time":', encoding="utf-8")
        elif initial_state == "invalid_lock":
            path.write_text(
                json.dumps(
                    {
                        "agent": {"max_model_invocations": 4},
                        "time": {
                            "timezone": "Not/A_Real_Zone",
                            "locked_timezone": "Not/A_Real_Zone",
                        },
                    }
                ),
                encoding="utf-8",
            )
        recovery_store = RuntimeHubSettingsStore(path)
        update_store = RuntimeHubSettingsStore(path)
        barrier = threading.Barrier(3)
        outcomes: dict[str, str] = {}

        def recover_from_history() -> None:
            barrier.wait()
            try:
                recovery_store.recover_time_settings_from_history("Asia/Hong_Kong")
            except ValueError as exc:
                outcomes["recovery"] = str(exc)
            else:
                outcomes["recovery"] = "completed"

        def update_timezone() -> None:
            barrier.wait()
            try:
                update_store.write_time_settings("UTC")
            except ValueError as exc:
                outcomes["update"] = str(exc)
            else:
                outcomes["update"] = "completed"

        recovery_thread = threading.Thread(target=recover_from_history)
        update_thread = threading.Thread(target=update_timezone)
        recovery_thread.start()
        update_thread.start()
        barrier.wait()
        recovery_thread.join(timeout=5)
        update_thread.join(timeout=5)

        assert not recovery_thread.is_alive()
        assert not update_thread.is_alive()
        assert outcomes["recovery"] == "completed"
        assert outcomes["update"] in {
            "completed",
            "xingshi.formal.timezone_history_locked",
            "Unknown timezone: Not/A_Real_Zone",
        }
        restarted = RuntimeHubSettingsStore(path)
        settings = restarted.load_time_settings()
        assert settings["timezone"] == "Asia/Hong_Kong"
        assert settings["locked_timezone"] == "Asia/Hong_Kong"
        with pytest.raises(
            ValueError,
            match="xingshi.formal.timezone_history_locked",
        ):
            restarted.write_time_settings("UTC")


def test_runtime_hub_settings_rejects_conflicting_history_without_mutation(
    tmp_path: Path,
) -> None:
    path = tmp_path / "hub-history-conflict.json"
    payload = {
        "agent": {"max_model_invocations": 4},
        "time": {
            "timezone": "Asia/Shanghai",
            "locked_timezone": "Asia/Shanghai",
        },
    }
    path.write_text(
        json.dumps(payload, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    before = path.read_bytes()
    stores = [RuntimeHubSettingsStore(path) for _ in range(8)]
    barrier = threading.Barrier(len(stores) + 1)
    errors: list[str] = []

    def attempt_conflicting_recovery(
        store: RuntimeHubSettingsStore,
    ) -> None:
        barrier.wait()
        try:
            store.recover_time_settings_from_history("Asia/Hong_Kong")
        except ValueError as exc:
            errors.append(str(exc))

    threads = [
        threading.Thread(target=attempt_conflicting_recovery, args=(store,))
        for store in stores
    ]
    for thread in threads:
        thread.start()
    barrier.wait()
    for thread in threads:
        thread.join(timeout=5)

    assert all(not thread.is_alive() for thread in threads)
    assert errors == ["xingshi.formal.timezone_history_locked"] * len(stores)
    assert path.read_bytes() == before
    settings = RuntimeHubSettingsStore(path).load_time_settings()
    assert settings["timezone"] == "Asia/Shanghai"
    assert settings["locked_timezone"] == "Asia/Shanghai"


def test_runtime_hub_settings_module01_write_cannot_erase_time_lock(
    tmp_path: Path,
) -> None:
    for index in range(12):
        path = tmp_path / f"hub-agent-settings-{index}.json"
        agent_store = RuntimeHubSettingsStore(path)
        lock_store = RuntimeHubSettingsStore(path)
        agent_store.write_time_settings("Asia/Shanghai")
        barrier = threading.Barrier(3)

        lock_thread = threading.Thread(
            target=lambda: (
                barrier.wait(),
                lock_store.lock_time_settings("Asia/Shanghai"),
            )
        )
        agent_thread = threading.Thread(
            target=lambda: (
                barrier.wait(),
                agent_store.update_module01_runtime(
                    expected_revision=0,
                    agent_updates={"max_active_seconds": 45},
                    responsibility_updates={"crash_loop_fuse_count": 5},
                ),
            )
        )
        lock_thread.start()
        agent_thread.start()
        barrier.wait()
        lock_thread.join(timeout=5)
        agent_thread.join(timeout=5)
        assert not lock_thread.is_alive()
        assert not agent_thread.is_alive()

        final_store = RuntimeHubSettingsStore(path)
        settings = final_store.load_time_settings()
        assert settings["timezone"] == "Asia/Shanghai"
        assert settings["locked_timezone"] == "Asia/Shanghai"
        module01 = final_store.load_module01_runtime()
        assert module01.revision == 1
        assert module01.agent.max_active_seconds == 45
        assert module01.agent.max_model_invocations == -1
        assert module01.agent.max_tool_calls == -1
        assert module01.responsibility.crash_loop_fuse_count == 5


def test_module01_runtime_revision_conflict_does_not_write_and_restart_recovers(
    tmp_path: Path,
) -> None:
    path = tmp_path / "hub-settings.json"
    path.write_text(
        json.dumps(
            {
                "agent": {
                    "max_transcript_bytes": 2_000_000,
                    "max_model_invocations": 4,
                }
            }
        ),
        encoding="utf-8",
    )
    store = RuntimeHubSettingsStore(path)
    initial = store.load_module01_runtime(
        agent_base=AgentConfig(),
        responsibility_base=ResponsibilityConfig(),
    )
    assert initial.revision == 0
    assert initial.agent.max_transcript_bytes == 2_000_000
    assert initial.agent.max_model_invocations == -1

    updated = store.update_module01_runtime(
        expected_revision=0,
        agent_updates={
            "max_context_tokens": 32_000,
            "reserved_output_tokens": 2_000,
        },
        responsibility_updates={
            "initial_tool_calls": 40,
            "renewal_tool_calls": 12,
        },
    )
    assert updated.revision == 1
    before_conflict = path.read_bytes()
    with pytest.raises(ValueError, match="revision conflict"):
        store.update_module01_runtime(
            expected_revision=0,
            agent_updates={"max_context_tokens": 48_000},
            responsibility_updates={},
        )
    assert path.read_bytes() == before_conflict

    restarted = RuntimeHubSettingsStore(path).load_module01_runtime()
    assert restarted.revision == 1
    assert restarted.agent.max_context_tokens == 32_000
    assert restarted.agent.reserved_output_tokens == 2_000
    assert restarted.responsibility.initial_tool_calls == 40
    persisted = json.loads(path.read_text(encoding="utf-8"))["module01_runtime"]
    assert persisted["schema_version"] == "1.0"
    assert persisted["revision"] == 1
    assert persisted["agent"] == restarted.agent.model_dump(mode="json")
    assert persisted["responsibility"] == restarted.responsibility.model_dump(
        mode="json"
    )


def test_module01_runtime_rejects_invalid_cross_field_values_without_write(
    tmp_path: Path,
) -> None:
    path = tmp_path / "hub-settings.json"
    store = RuntimeHubSettingsStore(path)
    valid = store.update_module01_runtime(
        expected_revision=0,
        agent_updates={},
        responsibility_updates={},
    )
    before = path.read_bytes()
    with pytest.raises(
        ValidationError,
        match="context boundary slack must fit inside the context window",
    ):
        store.update_module01_runtime(
            expected_revision=valid.revision,
            agent_updates={
                "max_context_tokens": 2_048,
                "reserved_output_tokens": 4_096,
            },
            responsibility_updates={},
        )
    assert path.read_bytes() == before


def test_application_does_not_expose_retired_daily_archive(
    tmp_path: Path,
    config_dir: Path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    app.start()
    try:
        assert not hasattr(app, "xingshi_daily_archive")
        assert app.health()["status"] in {"healthy", "degraded"}
    finally:
        app.stop()


def test_formal_automation_health_is_projected_per_task_kind() -> None:
    formal_health = {
        "status": "degraded",
        "runtime_ready": True,
        "worker_alive": True,
        "scheduler_alive": True,
        "postgres_ready": True,
        "analysis_ready": False,
        "backup_ready": True,
        "analysis_tasks_ready": False,
        "binding_status": "desktop_reported_unready",
        "completion_semantics": "formal_business_receipt",
        "message": "analysis route unavailable",
        "stale": False,
        "component_status": {
            "runtime": "healthy",
            "worker": "healthy",
            "scheduler": "healthy",
            "postgres": "healthy",
            "analysis": "degraded",
        },
    }
    tasks = _normalize_xingshi_automation_tasks(
        [],
        formal_health=formal_health,
    )
    projected = {
        item["formal_task_kind"]: item["health"]
        for item in tasks
        if item.get("task_type") == "xingshi_formal_task"
    }

    backup = projected["monthly_backup"]
    assert backup["status"] == "healthy"
    assert backup["task_ready"] is True
    assert backup["task_state"] == "ready"
    assert backup["binding_status"] == "ready"
    for task_kind in ("weekly_journal", "monthly_journal", "yearly_journal"):
        analysis = projected[task_kind]
        assert analysis["status"] == "degraded"
        assert analysis["task_ready"] is False
        assert analysis["task_state"] == "waiting_for_analysis"
        assert analysis["binding_status"] == "waiting_for_analysis"


def test_application_runs_unified_input_llm_outbox_path(
    tmp_path,
    config_dir,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    app.start()
    try:
        adapter = NativeFrontendAdapter(app)
        submitted = adapter.submit_message(
            text="hello",
            channel_id="local_a",
            model_id="local_all",
            session_id="application-e2e",
        )
        deliveries = []

        def received() -> bool:
            deliveries.extend(
                app.runtime.claim_responses(
                    adapter="native_frontend",
                    instance_id="native-default",
                    consumer_id="application-test",
                    limit=10,
                    lease_seconds=5,
                )
            )
            return bool(deliveries)

        wait_until(received)
        response = deliveries[0].response
        assert response.items[0].text == "local placeholder response"
        app.runtime.ack_response(
            response.response_id,
            consumer_id=deliveries[0].consumer_id,
            lease_id=deliveries[0].lease_id,
        )
        wait_until(
            lambda: app.runtime.get_run(submitted["run_id"]).status
            == HubRunStatus.COMPLETED
        )
        assert not hasattr(app, "xingshi_daily_archive")
        health = app.health()
        assert health["status"] in {"healthy", "degraded"}
        assert health["component_health"][
            "logical_work_thread_runtime_binding"
        ] == {
            "status": "healthy",
            "active": True,
            "resume_existing_runs": True,
            "ingress_profile": "normal",
        }
    finally:
        app.stop()


def test_application_keeps_trusted_native_chat_when_xingshi_cognition_fails(
    tmp_path,
    config_dir,
    monkeypatch,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )

    def fail_xingshi_start() -> None:
        raise RuntimeError("notebook unavailable")

    monkeypatch.setattr(app.xingshi_graph, "start", fail_xingshi_start)
    app.start()
    try:
        adapter = NativeFrontendAdapter(app)
        submitted = adapter.submit_message(
            text="hello",
            channel_id="local_a",
            model_id="local_all",
            session_id="cognition-degraded-native",
        )
        deliveries = []

        def received() -> bool:
            deliveries.extend(
                app.runtime.claim_responses(
                    adapter="native_frontend",
                    instance_id="native-default",
                    consumer_id="cognition-degraded-test",
                    limit=10,
                    lease_seconds=5,
                )
            )
            return bool(deliveries)

        wait_until(received)
        assert deliveries[0].response.items[0].text == "local placeholder response"
        app.runtime.ack_response(
            deliveries[0].response.response_id,
            consumer_id=deliveries[0].consumer_id,
            lease_id=deliveries[0].lease_id,
        )
        wait_until(
            lambda: app.runtime.get_run(submitted["run_id"]).status
            == HubRunStatus.COMPLETED
        )

        health = app.health()
        assert health["status"] == "degraded"
        components = health["component_health"]
        assert components["xingshi_graph"]["diagnostic_code"] == (
            "beichen.optional_owner_start_failed"
        )
        assert components["logical_work_thread_runtime_binding"] == {
            "status": "degraded",
            "active": False,
            "resume_existing_runs": False,
            "ingress_profile": "minimal_trusted",
        }
        for source in (
            app.agent_task_maintenance,
            app.outbound_recovery_events,
            app.onebot_server,
            app.scheduler,
        ):
            assert components[source.component_name]["status"] == "disabled"
            assert components[source.component_name]["reason"] == (
                "logical_work_threads_unavailable"
            )
        module_check = app.module_health_maintenance.run_once()
        xingshi_check = next(
            item
            for item in module_check["modules"]
            if item["module_id"] == "xingshi_graph"
        )
        assert xingshi_check["optional"] is True
        assert xingshi_check["healthy"] is True
        assert app.xingshi_module2_read_view("notebook")["state"] == (
            "unavailable"
        )
    finally:
        app.stop()


def test_native_frontend_external_event_id_is_a_stable_deduplication_key(
    tmp_path,
    config_dir,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    app.start()
    try:
        adapter = NativeFrontendAdapter(app)
        first = adapter.submit_message(
            text="hello",
            channel_id="local_a",
            model_id="local_all",
            session_id="durable-replay",
            external_event_id="conversation-durable-replay",
        )
        replay = adapter.submit_message(
            text="hello",
            channel_id="local_a",
            model_id="local_all",
            session_id="durable-replay",
            external_event_id="conversation-durable-replay",
        )

        assert first["accepted"] is True
        assert replay["duplicate"] is True
        assert replay["run_id"] == first["run_id"]
    finally:
        app.stop()


def test_prompt_command_is_direct_and_workspace_is_limited(
    tmp_path,
    config_dir,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    app.start()
    try:
        adapter = NativeFrontendAdapter(app)
        submitted = adapter.submit_message(
            text="/prompt",
            channel_id="local_a",
            model_id="local_all",
            session_id="prompt-command",
            control_mode=ControlMode.WORKSPACE,
        )
        deliveries = []

        def received() -> bool:
            deliveries.extend(
                app.runtime.claim_responses(
                    adapter="native_frontend",
                    instance_id="native-default",
                    consumer_id="prompt-test",
                    limit=10,
                    lease_seconds=5,
                )
            )
            return bool(deliveries)

        wait_until(received)
        text = deliveries[0].response.items[0].text
        assert "workspace_limited=true" in text
        assert "BEGIN BEICHEN MODULE" not in text
        wait_until(
            lambda: app.runtime.get_run(submitted["run_id"]).status
            == HubRunStatus.COMPLETED
        )
        traces = app.xingshi_graph.trace_for_run(
            submitted["run_id"],
            limit=100,
        )
        assert TraceCategory.PROMPT_SNAPSHOT in {item.category for item in traces}
        assert TraceCategory.LLM_REQUEST not in {item.category for item in traces}
    finally:
        app.stop()


def test_diagnostics_personality_is_read_only_and_reload_is_registered(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
        capability_effect_authorizer=lambda _binding, _permission: True,
    )
    app.start()
    try:
        app.persona_store.update_personality("Existing primary personality.")
        app.persona_store.upsert_work_mode(
            WorkModeDefinition(mode_id=3, title="Review", prompt="Review with evidence.")
        )
        app.persona_store.upsert_work_mode(
            WorkModeDefinition(mode_id=2, title="Planning", prompt="State assumptions.")
        )
        event = message_event("application:diagnostics")
        event = event.model_copy(
            update={
                "source": event.source.model_copy(
                    update={
                        "metadata": {
                            # Legacy speaker metadata is retained only as an
                            # ignored compatibility input in this test.
                            "authorization": {"role": "core_admin"},
                        }
                    }
                )
            }
        )
        mode = app.persona_store.resolve_work_mode(work_mode_scope_key(event))
        before = app.persona_store.snapshot()
        catalog = app.capability_registry.snapshot(
            mode,
            ControlMode.PROJECT,
        )
        names = {item.llm_name for item in catalog.capabilities}
        assert {
            "beichen_prompt_inspect",
            "beichen_trace_inspect",
            "xingshi_diagnose_context",
            "beichen_health_check",
            "beichen_personality_get",
            "beichen_reload_module",
            "beichen_sequence_run_protocol",
        } <= names
        assert "beichen_memory_query" not in names
        assert "beichen_personality_update" not in names
        assert event.execution is not None
        run_id = new_run_id()
        context = ToolExecutionContext(
            run_id=run_id,
            invocation_id=new_invocation_id(),
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=ControlMode.PROJECT,
            work_mode=mode,
            work_mode_scope_key=work_mode_scope_key(event),
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
            execution_context=event.execution,
            governance_caller_binding=GovernanceCallerBinding(
                run_id=run_id,
                principal_id="native-backend",
                permission_group_id="PGR_TEST_CORE_ADMIN",
                governance_revision=1,
            ),
        )
        get_result = app.capability_executor.execute_ordered(
            [ToolCallItem(tool_name="beichen_personality_get")],
            catalog=catalog,
            context=context,
        ).results[0]
        assert get_result.output["content"] == before.personality
        assert "sha256" not in get_result.output
        assert get_result.output["work_modes"] == [
            {"mode_id": 1, "title": "日常模式", "prompt": ""},
            {"mode_id": 2, "title": "Planning", "prompt": "State assumptions."},
            {"mode_id": 3, "title": "Review", "prompt": "Review with evidence."},
        ]
        assert app.persona_store.snapshot() == before
        definition = next(
            item for item in catalog.capabilities if item.llm_name == "beichen_personality_get"
        )
        assert "工作状态的 mode_id、title、prompt" in definition.description
        assert "起草人格或指定工作状态提案" in definition.description

        app.runtime_evidence.trace_repository.save(
            TraceRecord(
                category=TraceCategory.RUNTIME_EVENT,
                name="diagnostic.projection.probe",
                source_component="test.component",
                run_id=run_id,
                invocation_id=new_invocation_id(),
                generation=42,
                payload={
                    "public_message": "A concise business diagnostic.",
                    "sha256": "a" * 64,
                    "receipt_id": "internal-receipt",
                },
            )
        )
        trace_result = app.capability_executor.execute_ordered(
            [ToolCallItem(tool_name="beichen_trace_inspect")],
            catalog=catalog,
            context=context,
        ).results[0]
        trace_probe = next(
            item
            for item in trace_result.output["records"]
            if item["name"] == "diagnostic.projection.probe"
        )
        assert trace_probe == {
            "category": "runtime_event",
            "name": "diagnostic.projection.probe",
            "component": "test.component",
            "severity": "info",
            "occurred_at": trace_probe["occurred_at"],
            "summary": "A concise business diagnostic.",
        }
        assert set(trace_result.output) == {"scope", "records", "truncated"}
        trace_definition = next(
            item for item in catalog.capabilities if item.llm_name == "beichen_trace_inspect"
        )
        assert set(trace_definition.input_schema["properties"]) == {"limit"}

        health_result = app.capability_executor.execute_ordered(
            [ToolCallItem(tool_name="beichen_health_check")],
            catalog=catalog,
            context=context,
        ).results[0]
        assert set(health_result.output) == {
            "status",
            "accepting_events",
            "counts",
            "components",
        }
        assert set(health_result.output["counts"]) == {
            "queued",
            "active",
            "waiting",
            "responses_pending",
            "components",
        }
        assert all(
            set(item) == {"component", "status"}
            for item in health_result.output["components"]
        )

        guidance = app.capability_executor.execute_ordered(
            [ToolCallItem(tool_name="beichen_sequence_read_guide", arguments={
                "guide_id": BEICHEN_OPERATING_GUIDE_ID, "purpose": "diagnostics",
            })],
            catalog=catalog,
            context=context,
        ).results[0]
        assert guidance.error_code is None
        assert guidance.output["guide_id"] == BEICHEN_OPERATING_GUIDE_ID
        assert guidance.output["complete"] and guidance.output["read_only"]
        assert "definition_receipt" not in guidance.output

        for protocol_id in (CHART_DESIGN_ID, MEDIA_PLAN_ID):
            builtin_protocol_description = app.capability_executor.execute_ordered(
                [
                    ToolCallItem(
                        tool_name="beichen_describe_capability",
                        arguments={
                            "name": protocol_id,
                            "target_kind": "ability_protocol",
                        },
                    )
                ],
                catalog=catalog,
                context=context,
            ).results[0]
            assert builtin_protocol_description.error_code is None
            assert builtin_protocol_description.output["target_id"] == protocol_id
            assert "definition_hash" not in builtin_protocol_description.output
            assert "definition_receipt" not in builtin_protocol_description.output

        legacy_search = app.capability_executor.execute_ordered(
            [ToolCallItem(tool_name="beichen_describe_capability", arguments={
                "name": "general_search.search", "target_kind": "ability_protocol",
            })],
            catalog=catalog,
            context=context,
        ).results[0]
        assert legacy_search.error_code == HUB_SEQUENCE_PROTOCOL_UNKNOWN

        protocol = AbilityProtocol(
            protocol_id="example.application_sequence_run",
            protocol_name="Application sequence run",
            description="A structural protocol callable through LLM tools.",
            entry_node="finish",
            nodes=[
                ProtocolNode(
                    node_id="finish",
                    node_type=ProtocolNodeType.OUTPUT,
                    title="Finish",
                ),
            ],
            bindings=[],
        )
        app.sequence_runtime_protocols.register(protocol)
        app.sequence_protocols.reload()
        protocol_description = app.capability_executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_describe_capability",
                    arguments={
                        "name": "example.application_sequence_run",
                        "target_kind": "ability_protocol",
                    },
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert protocol_description.error_code is None
        assert protocol_description.output["target_id"] == protocol.protocol_id
        assert "definition_hash" not in protocol_description.output
        assert "definition_receipt" not in protocol_description.output
        sequence_result = app.capability_executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_sequence_run_protocol",
                    arguments={
                        "protocol_id": "example.application_sequence_run",
                    },
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert sequence_result.output["status"] == "completed"
        assert set(sequence_result.output) == {
            "protocol_id",
            "protocol_name",
            "protocol_invocation_id",
            "protocol_version",
            "reason_code",
            "status",
            "message",
            "steps",
            "output",
        }
        assert sequence_result.output["protocol_version"] == protocol.version
        assert sequence_result.output["protocol_invocation_id"]
        assert sequence_result.output["steps"][-1] == {
            "title": "Finish",
            "status": "completed",
            "message": "The protocol runtime reached a terminal node.",
        }

        reload_result = app.capability_executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_reload_module",
                    arguments={"module_name": "capabilities"},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert reload_result.output == {
            "modules": {"capabilities": {"status": "reloaded"}}
        }
    finally:
        app.stop()
