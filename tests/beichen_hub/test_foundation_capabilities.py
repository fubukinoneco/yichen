from __future__ import annotations

from datetime import datetime, timezone
from types import SimpleNamespace
from typing import Any

import pytest

from core.beichen_hub import (
    AbilityGroup,
    AbilityProtocolRegistry,
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    CapabilityRegistration,
    CapabilityRegistry,
    DiagnosticsCapabilityProvider,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    ProtocolDisclosure,
    StaticCapabilityProvider,
    StaticAbilityProtocolProvider,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    WorkModeDefinition,
    work_mode_scope_key,
)
from core.beichen_hub.contracts import (
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.errors import HubRuntimeError

from .runtime_factories import dictionary_protocol, message_event
from .test_capability_executor import RecordingRecorder


class HiddenHandler:
    def execute(self, arguments, context) -> Any:
        del arguments, context
        return {"hidden": True}


class DenyModeTwoPolicy:
    def evaluate(self, request, definition, context):
        del context
        if (
            definition.capability_id == "beichen.switch_work_mode"
            and request.arguments.get("mode_id") == 2
        ):
            return CapabilityPolicyDecision(
                outcome=CapabilityPolicyOutcome.DENY,
                code="TEST-MODE-DENIED",
                message="Mode 2 is not allowed.",
            )
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.ALLOW
        )


def test_local_agent_task_controls_are_low_frequency_domain_owned_tools(tmp_path) -> None:
    now = datetime(2026, 8, 29, tzinfo=timezone.utc)
    waiting = SimpleNamespace(
        task_id="batk_local_only",
        task_name="核对记忆",
        status="waiting",
        created_at=now,
        deadline_at=now,
        deadline_updated_at=now,
        finished_at=None,
        task_kind="local_wait",
    )

    class LocalTaskService:
        def list_waiting_tasks(self, *, limit):
            assert limit == 5
            return (waiting,)

        def set_wait(self, task_id, *, seconds):
            assert (task_id, seconds) == ("batk_local_only", 60)
            return SimpleNamespace(
                task=waiting,
                previous_deadline_at=now,
                deadline_at=now,
            )

        def extend_wait(self, task_id, *, seconds):
            raise AssertionError("set path expected")

        def cancel_task(self, task_id):
            assert task_id == "batk_local_only"
            return waiting

        def get_task(self, task_id):
            assert task_id == "batk_local_only"
            return waiting

    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registrations = {
        item.definition.capability_id: item
        for item in FoundationCapabilityProvider(
            persona,
            agent_task_service=LocalTaskService(),
        ).load()
    }
    capability_ids = {
        "beichen.agent_tasks.list_waiting",
        "beichen.agent_tasks.adjust_wait",
        "beichen.agent_tasks.cancel_wait",
    }

    assert capability_ids <= registrations.keys()
    assert all(
        registrations[capability_id].definition.canonical_action_ref is None
        and registrations[capability_id].definition.foundational is False
        for capability_id in capability_ids
    )
    assert registrations["beichen.agent_tasks.list_waiting"].handler.execute(
        {"limit": 5}, None
    )["tasks"][0]["task_name"] == "核对记忆"
    changed = registrations["beichen.agent_tasks.adjust_wait"].handler.execute(
        {"task_id": "batk_local_only", "mode": "set", "seconds": 60},
        None,
    )
    assert changed["deadline_at"] == now.isoformat()
    cancelled = registrations["beichen.agent_tasks.cancel_wait"].handler.execute(
        {"task_id": "batk_local_only"}, None
    )
    assert cancelled["task_id"] == "batk_local_only"


def test_workbench_agent_task_cancel_wait_cannot_invent_a_terminal_state(tmp_path) -> None:
    class WorkbenchTaskService:
        def get_task(self, task_id):
            assert task_id == "batk_workbench"
            return SimpleNamespace(task_kind="workbench_task")

        def cancel_task(self, task_id):
            raise AssertionError("local cancellation must wait for the Workbench terminal report")

    registration = next(
        item
        for item in FoundationCapabilityProvider(
            JsonPersonaStateStore(tmp_path / "persona.json"),
            agent_task_service=WorkbenchTaskService(),
        ).load()
        if item.definition.capability_id == "beichen.agent_tasks.cancel_wait"
    )
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute({"task_id": "batk_workbench"}, None)
    assert captured.value.code == "beichen.workbench_task_cancel_requires_gateway"


def test_schedule_tools_keep_storage_revision_and_script_hash_inside_host(tmp_path) -> None:
    now = datetime(2026, 9, 3, tzinfo=timezone.utc)
    task = SimpleNamespace(
        schedule_id="sched_" + "1" * 32,
        title="整理认知",
        name_zh="整理认知",
        name_en="Organize cognition",
        kind=SimpleNamespace(value="once"),
        status=SimpleNamespace(value="active"),
        next_fire_at=now,
        run_at=now,
        interval_seconds=None,
        calendar_rule=None,
        execution_mode=SimpleNamespace(value="automation_script"),
        make_up=False,
        make_up_instructions=None,
        planner="beichen",
        planner_display_name="北辰",
        goal="整理认知",
        notify_beichen=False,
        notification_prompt=None,
        script_sha256="a" * 64,
        registered_authority=None,
        last_run_id=None,
        pending_coalesced=False,
        revision=7,
    )

    class ScheduleService:
        def creation_policy_prompt(self):
            return "允许测试。"

        def create(self, arguments, context):
            del context
            assert "script_sha256" not in arguments
            return task

        def list(self, *, limit):
            assert limit == 100
            return [task]

        def latest_occurrences(self, schedule_ids):
            assert schedule_ids == [task.schedule_id]
            return {
                task.schedule_id: SimpleNamespace(
                    scheduled_for=now, status=SimpleNamespace(value="failed"),
                    run_id=None, run_status=None, result_summary="private summary",
                    receipt={"status": "effect_unknown", "arguments": {"text": "private"}},
                ),
            }

        def update(self, schedule_id, arguments):
            del schedule_id, arguments
            return task

        def cancel(self, schedule_id):
            del schedule_id
            return task

        def delete(self, schedule_id):
            del schedule_id
            return task

    registrations = {
        item.definition.llm_name: item
        for item in FoundationCapabilityProvider(
            JsonPersonaStateStore(tmp_path / "persona-schedule.json"),
            schedule_service=ScheduleService(),
        ).load()
    }
    for name in (
        "beichen_schedule_create",
        "beichen_schedule_update",
        "beichen_schedule_list",
        "beichen_schedule_cancel",
        "beichen_schedule_delete",
    ):
        definition = registrations[name].definition
        assert "script_sha256" not in str(definition.input_schema)
        assert "script_sha256" not in str(definition.output_schema)
        assert "revision" not in str(definition.output_schema)

    created = registrations["beichen_schedule_create"].handler.execute(
        {
            "name_zh": "整理认知",
            "name_en": "Organize cognition",
            "content": "执行整理",
            "goal": "整理认知",
            "kind": "once",
            "execution_mode": "automation_script",
            "make_up": False,
            "planner": "beichen",
            "notify_beichen": False,
            "script": {"capability_id": "test.run", "arguments": {}},
        },
        None,
    )
    assert "script_sha256" not in created
    assert "revision" not in created
    assert "last_result" not in created
    listed = registrations["beichen_schedule_list"].handler.execute({}, None)
    assert listed["schedules"][0]["last_result"] == {
        "scheduled_for": now.isoformat(), "status": "failed", "run_id": None,
        "run_status": None, "receipt_status": "effect_unknown",
    }


def test_foundation_tools_only_expose_current_catalog(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    persona.upsert_work_mode(
        WorkModeDefinition(mode_id=2, title="教学模式")
    )
    persona.set_capability_enabled(
        1,
        "tool",
        "project.hidden",
        False,
    )
    hidden = CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id="project.hidden",
            llm_name="project_hidden",
            description="Hidden capability",
        ),
        handler=HiddenHandler(),
    )
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(persona),
            StaticCapabilityProvider("test", (hidden,)),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    recorder = RecordingRecorder()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=recorder,
    )
    executor.start()
    event = message_event("foundation:tools")
    assert event.execution is not None
    scope_key = work_mode_scope_key(event)
    mode = persona.resolve_work_mode(scope_key)
    catalog = registry.snapshot(mode, event.execution.control_mode)
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=scope_key,
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
    )
    try:
        listed = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_list_capabilities",
                    arguments={},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert listed.status == ToolExecutionStatus.SUCCEEDED
        assert "project.hidden" not in str(listed.output)

        described = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_describe_capability",
                    arguments={"name": "project.hidden"},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert described.status == ToolExecutionStatus.FAILED

        switched = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_switch_work_mode",
                    arguments={"mode_id": 2},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert switched.status == ToolExecutionStatus.SUCCEEDED
        assert persona.resolve_work_mode(scope_key).definition.mode_id == 2
    finally:
        executor.stop()
        registry.stop()


def test_chinese_diagnostic_search_finds_current_prompt_tool(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(persona),
            DiagnosticsCapabilityProvider(
                prompt_inspection=SimpleNamespace(),
                trace_repository=SimpleNamespace(),
                system_event_access=SimpleNamespace(),
                health_provider=lambda: {},
                persona_store=persona,
                capability_reload=lambda: 1,
                prompt_reload=lambda: None,
            ),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    executor = CapabilityExecutor(registry=registry, recorder=RecordingRecorder())
    executor.start()
    event = message_event("foundation:chinese-diagnostic-search")
    assert event.execution is not None
    scope_key = work_mode_scope_key(event)
    mode = persona.resolve_work_mode(scope_key)
    catalog = registry.snapshot(mode, event.execution.control_mode)
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=scope_key,
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
    )
    try:
        listed = executor.execute_ordered(
            [ToolCallItem(
                tool_name="beichen_list_capabilities",
                arguments={"query": "系统日志 提示词 诊断 运行时 调试"},
            )],
            catalog=catalog,
            context=context,
        ).results[0]
        assert listed.status == ToolExecutionStatus.SUCCEEDED
        assert set(listed.output) == {"cards", "truncated"}
        card = next(
            card for card in listed.output["cards"]
            if card["target_id"] == "beichen.xingshi.context_diagnostics"
        )
        assert card["display_name"] == "诊断当前认知上下文"
        assert "definition_hash" not in card
    finally:
        executor.stop()
        registry.stop()


def test_switch_work_mode_obeys_capability_policy(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    persona.upsert_work_mode(
        WorkModeDefinition(mode_id=2, title="受限模式")
    )
    registry = CapabilityRegistry(
        providers=(FoundationCapabilityProvider(persona),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=RecordingRecorder(),
        policy=DenyModeTwoPolicy(),
    )
    executor.start()
    event = message_event("foundation:policy")
    assert event.execution is not None
    scope_key = work_mode_scope_key(event)
    mode = persona.resolve_work_mode(scope_key)
    catalog = registry.snapshot(mode, event.execution.control_mode)
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=scope_key,
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
    )
    try:
        result = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_switch_work_mode",
                    arguments={"mode_id": 2},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert result.status == ToolExecutionStatus.DENIED
        assert persona.resolve_work_mode(scope_key).definition.mode_id == 1
    finally:
        executor.stop()
        registry.stop()


def test_foundation_sequence_protocol_tools_query_registry(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    protocols = (
        dictionary_protocol(disclosure=ProtocolDisclosure.CORE).model_copy(
            update={
                "protocol_id": "example.browser",
                "protocol_name": "Browser automation",
                "description": "Navigate and read a web page.",
            }
        ),
        dictionary_protocol(disclosure=ProtocolDisclosure.CORE).model_copy(
            update={
                "protocol_id": "example.search",
                "protocol_name": "General search",
                "description": "Find current public information.",
            }
        ),
        dictionary_protocol(disclosure=ProtocolDisclosure.CORE).model_copy(
            update={
                "protocol_id": "example.image",
                "protocol_name": "Image generation",
                "description": "Generate an image from a prompt.",
            }
        ),
    )
    sequence_registry = AbilityProtocolRegistry(
        providers=(StaticAbilityProtocolProvider("test", protocols),),
        groups=(
            AbilityGroup(
                group_id="language",
                group_name="Language",
                protocol_ids=[item.protocol_id for item in protocols],
                disclosure=ProtocolDisclosure.CORE,
            ),
        ),
    )
    sequence_registry.start()
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(
                persona,
                ability_protocol_service=sequence_registry,
            ),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=RecordingRecorder(),
    )
    executor.start()
    event = message_event("foundation:sequence")
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        "authorization": {"role": "core_admin"},
                    }
                }
            )
        }
    )
    assert event.execution is not None
    scope_key = work_mode_scope_key(event)
    mode = persona.resolve_work_mode(scope_key)
    catalog = registry.snapshot(mode, event.execution.control_mode)
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=scope_key,
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
    )
    try:
        names = {item.llm_name for item in catalog.capabilities}
        assert {
            "beichen_sequence_list_protocols",
            "beichen_sequence_describe_protocol",
        } <= names

        for query in ("ability protocol", "序轨 protocol"):
            searched = executor.execute_ordered(
                [
                    ToolCallItem(
                        tool_name="beichen_list_capabilities",
                        arguments={"query": query},
                    )
                ],
                catalog=catalog,
                context=context,
            ).results[0]
            assert searched.status == ToolExecutionStatus.SUCCEEDED
            assert len(searched.output["cards"]) == 3
            assert {
                item["target_id"] for item in searched.output["cards"]
            } == {item.protocol_id for item in protocols}
            assert {
                item["target_kind"] for item in searched.output["cards"]
            } == {"ability_protocol"}

        listed = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_sequence_list_protocols",
                    arguments={"include_on_request": True},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert listed.status == ToolExecutionStatus.SUCCEEDED
        assert set(listed.output) == {"protocols", "groups"}
        assert {
            item["protocol_id"] for item in listed.output["protocols"]
        } == {item.protocol_id for item in protocols}
        assert all(
            set(item)
            == {
                "protocol_id",
                "protocol_name",
                "description",
                "group_id",
                "tags",
            }
            for item in listed.output["protocols"]
        )

        described = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_sequence_describe_protocol",
                    arguments={
                        "protocol_id": "example.browser"
                    },
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert described.status == ToolExecutionStatus.SUCCEEDED
        assert described.output["nodes"][0]["node_id"] == "parse_query"
        assert set(described.output) == {
            "protocol_id",
            "protocol_name",
            "version",
            "description",
            "when_to_use",
            "when_not_to_use",
            "output_contract",
            "repair_notes",
            "tags",
            "entry_node",
            "nodes",
            "flow",
            "metadata",
        }
        assert described.output["nodes"][0]["metadata"] == {}
        assert "frontend_fields" not in described.output["nodes"][0]

        progressively_described = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="beichen_describe_capability",
                    arguments={
                        "name": "example.browser",
                        "target_kind": "ability_protocol",
                    },
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert progressively_described.status == ToolExecutionStatus.SUCCEEDED
        assert progressively_described.output["target_kind"] == "ability_protocol"
        assert progressively_described.output["target_id"] == "example.browser"
        assert "allow_normal_users" not in progressively_described.output["definition"]
        assert "definition_hash" not in progressively_described.output
        assert "definition_receipt" not in progressively_described.output

        # The protocol catalog and its read/describe paths are owned by
        # Beichen, so the legacy speaker labels must not change their result.
        reference_list = listed.output
        reference_description = described.output
        for role in (
            "core_admin",
            "secondary_admin",
            "user",
            "restricted_user",
            "denied",
        ):
            role_event = event.model_copy(
                update={
                    "source": event.source.model_copy(
                        update={
                            "metadata": {
                                "authorization": {"role": role},
                            }
                        }
                    )
                }
            )
            role_context = context.__class__(
                run_id=new_run_id(),
                invocation_id=new_invocation_id(),
                event_id=role_event.event_id,
                source=role_event.source,
                actor=role_event.actor,
                session=role_event.session,
                control_mode=role_event.execution.control_mode,
                work_mode=mode,
                work_mode_scope_key=scope_key,
                catalog_snapshot=catalog,
                reply_target=role_event.reply_target,
                cancellation_check=lambda: False,
            )
            role_listed = executor.execute_ordered(
                [
                    ToolCallItem(
                        tool_name="beichen_sequence_list_protocols",
                        arguments={"include_on_request": True},
                    )
                ],
                catalog=catalog,
                context=role_context,
            ).results[0]
            role_described = executor.execute_ordered(
                [
                    ToolCallItem(
                        tool_name="beichen_sequence_describe_protocol",
                        arguments={"protocol_id": "example.browser"},
                    )
                ],
                catalog=catalog,
                context=role_context,
            ).results[0]
            assert role_listed.status == ToolExecutionStatus.SUCCEEDED
            assert role_described.status == ToolExecutionStatus.SUCCEEDED
            assert {
                key: value
                for key, value in role_listed.output.items()
                if key != "created_at"
            } == {
                key: value
                for key, value in reference_list.items()
                if key != "created_at"
            }
            assert role_described.output == reference_description
    finally:
        executor.stop()
        registry.stop()
        sequence_registry.stop()
