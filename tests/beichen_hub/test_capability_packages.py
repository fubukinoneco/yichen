from __future__ import annotations

from typing import Any

import pytest

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityAccessProfile,
    CapabilityDefinition,
    CapabilityRegistry,
    CapabilityRegistration,
    CapabilityExposureMode,
    ControlMode,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    StaticCapabilityProvider,
)
from core.beichen_hub.capabilities.packages import (
    BEICHEN_PACKAGE_ID,
    ENGINEERING_PACKAGE_ID,
    capability_operation_guide,
    metadata_for_capability,
    package_operation_guide,
    package_id_for_capability,
)
from core.beichen_hub.capabilities.provider import ToolExecutionContext
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.errors import HubRuntimeError

from .runtime_factories import message_event


class _NullHandler:
    def execute(self, arguments: dict[str, Any], context: Any) -> Any:
        del arguments, context
        return {"ok": True}


def test_retired_memory_namespaces_do_not_derive_current_memory_package() -> None:
    assert package_id_for_capability("xsy.memory.query") == BEICHEN_PACKAGE_ID
    assert package_id_for_capability("xsy.archive.query") == BEICHEN_PACKAGE_ID
    assert (
        package_id_for_capability("beichen.agent_tasks.list_waiting")
        == "beichen.behavior.current_work.ongoing"
    )
    assert (
        package_id_for_capability("beichen.xingshi.restore_row")
        == "beichen.behavior.memory.maintenance"
    )
    assert (
        package_id_for_capability("beichen.xingshi.mutate_business")
        == "beichen.behavior.memory.maintenance"
    )
    assert (
        package_id_for_capability("beichen.xingshi.context_diagnostics")
        == "beichen.behavior.memory.maintenance"
    )
    assert (
        package_id_for_capability("beichen.xingshi.basic_store_probe")
        == "beichen.behavior.memory.maintenance"
    )
    assert (
        package_id_for_capability("beichen.xingshi.basic_store_recover")
        == "beichen.behavior.memory.maintenance"
    )


def test_governance_and_social_relationship_tools_use_explicit_branches() -> None:
    assert (
        package_id_for_capability("beichen.governance.proposal.design")
        == "beichen.behavior.governance.proposals"
    )
    assert (
        package_id_for_capability("beichen.governance.admin.register")
        == "beichen.behavior.governance.admins"
    )
    assert (
        package_id_for_capability("beichen.governance.persona.update")
        == "beichen.behavior.governance.persona"
    )
    assert (
        package_id_for_capability("beichen.governance.relationship.field_edit")
        == "beichen.behavior.memory.people"
    )
    assert (
        package_id_for_capability("beichen.xingshi.relationship.record.edit")
        == "beichen.behavior.memory.people"
    )


def test_people_guide_leads_to_the_single_generic_maintenance_write_path() -> None:
    people_guide = package_operation_guide("beichen.behavior.memory.people")
    mutation_guide = capability_operation_guide("beichen.xingshi.mutate_business")

    assert "整理、审慎修订与恢复" in people_guide
    assert "xingshi_mutate_business" in people_guide
    assert "不复制第二条写工具路径" in people_guide
    assert "唯一的通用" in mutation_guide
    assert "real_name" in mutation_guide
    for guide in (people_guide, mutation_guide):
        assert "ingress_domain=external_channel" in guide
        assert "stable_endpoint=qq" in guide
        assert "channel_account_id=人物QQ号" in guide
        assert "机器人QQ号" in guide
        assert "前导零" in guide
        assert "冲突" in guide
        assert "不要求端点在线" in guide


def test_yichen_entry_guide_allows_disclosed_shortcut_before_optional_expansion() -> None:
    guide = capability_operation_guide("beichen.yichen.current_capabilities")

    assert "shortcuts 中 status=ready" in guide
    assert "已由宿主完成正式披露" in guide
    assert "下一轮可按实际提供的参数 schema 直接用 yichen_invoke_tool 调用" in guide
    assert "无需先搜索、描述或展开整套工具" in guide
    assert "不可用项不得直接调用" in guide
    assert "说明文字本身不能替代调用授权" in guide
    assert "需要细节控制时" in guide
    assert "详情展开快捷项" in guide
    assert "只使用本次实际披露的指令" in guide
    assert "不必为已明确的快捷调派重复搜索" in guide
    assert "结果只用于选择搜索词" not in guide


def test_repair_guide_diagnoses_and_reuses_existing_maintenance_contract() -> None:
    guide = package_operation_guide("beichen.behavior.system.repair")
    maintenance = package_operation_guide("beichen.behavior.memory.maintenance")
    recover = capability_operation_guide("beichen.xingshi.basic_store_recover")

    for failure_kind in ("模型", "网络", "结果校验", "持久化存储"):
        assert failure_kind in guide
    assert "beichen.behavior.memory.maintenance" in guide
    assert "xingshi_basic_store_probe" in guide
    assert "xingshi_basic_store_recover" in guide
    assert "REPAIR_ONLY" in guide
    assert "正常维护授权" in guide
    assert "最小自修复精确例外" in guide
    assert "accepted" in guide
    assert "不表示完成" in guide
    assert "task_queue_settled" in guide
    assert "automatic_resume" in guide
    assert "model_cancellation_gap_count" in guide
    assert "不是清空已完成历史" in guide
    assert "不得假设任务会自动续跑" in guide
    assert "由北辰依据实际影响自行判断" in guide
    assert "破坏性或不能自修" in guide
    assert "核心管理员" in guide
    assert "任意模块热重载" in guide
    assert "SQL" in guide
    assert "任意文件脚本" in guide
    for contract in (maintenance, recover):
        assert "task_queue_settled" in contract
        assert "automatic_resume" in contract
        assert "model_cancellation_gap_count" in contract
        assert "已完成历史、正式数据、水位和修复证据" in contract
        assert "不强制" in contract
        assert "受限修复回合" in contract


def test_formal_organizer_is_discoverable_only_from_full_control_package() -> None:
    definition = CapabilityDefinition(
        capability_id="beichen.xingshi.run_formal",
        llm_name="xingshi_run_formal",
        description="Run or inspect one formal organizer task.",
    )

    metadata = metadata_for_capability(definition)
    assert metadata["package_id"] == "beichen.behavior.memory.maintenance"
    assert metadata["exposure_mode"] == CapabilityExposureMode.DISCOVERABLE
    assert "action=status" in package_operation_guide(
        "beichen.behavior.memory.maintenance"
    )
    assert "不得编造" in capability_operation_guide(definition.capability_id)


def test_task_local_formal_tools_are_contextual_and_not_ordinary_discoverable(
    tmp_path,
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "fixture.formal-task-contextual",
                (
                    _fixture_registration(
                        "beichen.xingshi.formal_task.source",
                        "xingshi_formal_source",
                    ),
                ),
            ),
            FoundationCapabilityProvider(persona),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        event = message_event("capability:formal-task-contextual")
        assert event.execution is not None
        mode = persona.resolve_work_mode("scope")
        catalog = registry.snapshot(mode, ControlMode.PROJECT)
        source = next(
            item
            for item in catalog.capabilities
            if item.capability_id == "beichen.xingshi.formal_task.source"
        )
        assert source.exposure_mode == CapabilityExposureMode.CONTEXTUAL
        context = ToolExecutionContext(
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=event.execution.control_mode,
            work_mode=mode,
            work_mode_scope_key="scope",
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
            root_event=event,
        )
        handlers = {
            item.definition.capability_id: item.handler
            for item in FoundationCapabilityProvider(persona).load()
        }
        formal = handlers["beichen.explore.package"].execute(
            {"package_id": "beichen.behavior.memory.formal"}, context
        )
        assert formal["tools"] == []
        cards = handlers["beichen.list_capabilities"].execute(
            {"query": "xingshi formal"}, context
        )["cards"]
        assert all(
            item.get("target_id") != "beichen.xingshi.formal_task.source"
            for item in cards
        )
        with pytest.raises(HubRuntimeError, match="not discoverable"):
            handlers["beichen.describe_capability"].execute(
                {"name": "xingshi_formal_source"}, context
            )
    finally:
        registry.stop()


def test_personality_read_guide_covers_existing_modes_and_proposal_drafting() -> None:
    guide = capability_operation_guide("beichen.personality.get")
    assert "完整人格" in guide
    assert "mode_id、title、prompt" in guide
    assert "指定工作状态" in guide
    assert "beichen_design_vote" in guide
    assert "无需切换工作状态" in guide


def test_cognition_context_diagnostics_is_a_sensitive_memory_diagnostic() -> None:
    definition = CapabilityDefinition(
        capability_id="beichen.xingshi.context_diagnostics",
        llm_name="xingshi_diagnose_context",
        description="Inspect the current cognition context.",
    )

    assert (
        package_id_for_capability(definition.capability_id)
        == "beichen.behavior.memory.maintenance"
    )
    assert (
        metadata_for_capability(definition)["access_profile"]
        == CapabilityAccessProfile.SENSITIVE_READ
    )


def _fixture_registration(capability_id: str, llm_name: str) -> CapabilityRegistration:
    return CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id=capability_id,
            llm_name=llm_name,
            description=f"Fixture {capability_id}.",
        ),
        handler=_NullHandler(),
    )


def test_registry_derives_multi_level_packages_and_keeps_direct_tools(
    tmp_path,
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "fixture.packages",
                (
                    _fixture_registration(
                        "xsy.notebook.ledger_query",
                        "xsy_ledger_query",
                    ),
                    _fixture_registration(
                        "xsy.notebook.ledger_write",
                        "xsy_ledger_write",
                    ),
                        _fixture_registration(
                            "xsy.notebook.active_note_read",
                            "xsy_notebook_active_note_read",
                    ),
                    _fixture_registration(
                        "xsy.table.query",
                        "xsy_table_query",
                    ),
                    _fixture_registration(
                        "engineering.fs.read_text",
                        "engineering_fs_read_text",
                    ),
                    _fixture_registration(
                        "beichen.health.check",
                        "beichen_health_check",
                    ),
                ),
            ),
            FoundationCapabilityProvider(persona),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        event = message_event("capability:packages")
        assert event.execution is not None
        mode = persona.resolve_work_mode("scope")
        catalog = registry.snapshot(mode, ControlMode.PROJECT)
        package_ids = {item.package_id for item in catalog.packages}
        assert "beichen.behavior.current_work" in package_ids
        assert "beichen.behavior.current_work.thread_tasks" in package_ids
        assert "beichen.behavior.current_work.active_notes" in package_ids
        assert "beichen.behavior.information" in package_ids
        assert "beichen.behavior.information.documents" in package_ids
        assert ENGINEERING_PACKAGE_ID in package_ids
        assert BEICHEN_PACKAGE_ID in package_ids
        by_id = {
            item.capability_id: item
            for item in catalog.capabilities
        }
        assert (
            by_id["xsy.notebook.ledger_query"].package_id
            == "beichen.behavior.current_work.thread_tasks"
        )
        assert (
            by_id["xsy.notebook.active_note_read"].package_id
            == "beichen.behavior.current_work.active_notes"
        )
        assert (
            by_id["engineering.fs.read_text"].package_id
            == ENGINEERING_PACKAGE_ID
        )
        assert by_id["beichen.health.check"].package_id == BEICHEN_PACKAGE_ID
        assert by_id["beichen.explore.package"].package_id is None
        thread_tasks = next(
            item
            for item in catalog.packages
            if item.package_id == "beichen.behavior.current_work.thread_tasks"
        )
        assert thread_tasks.parent_package_id == "beichen.behavior.current_work"
    finally:
        registry.stop()


def test_explore_package_returns_package_tables_as_normal_tool_result(
    tmp_path,
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "fixture.packages",
                (
                    _fixture_registration(
                        "xsy.notebook.ledger_query",
                        "xsy_ledger_query",
                    ),
                    _fixture_registration(
                        "xsy.notebook.ledger_write",
                        "xsy_ledger_write",
                    ),
                    _fixture_registration(
                        "xsy.table.query",
                        "xsy_table_query",
                    ),
                ),
            ),
            FoundationCapabilityProvider(persona),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        event = message_event("capability:explore")
        assert event.execution is not None
        mode = persona.resolve_work_mode("scope")
        catalog = registry.snapshot(mode, ControlMode.PROJECT)
        context = ToolExecutionContext(
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=event.execution.control_mode,
            work_mode=mode,
            work_mode_scope_key="scope",
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
            root_event=event,
        )
        foundation = FoundationCapabilityProvider(persona)
        explore = next(
            registration
            for registration in foundation.load()
            if registration.definition.capability_id
            == "beichen.explore.package"
        )

        root = explore.handler.execute({}, context)
        assert "packages" in root
        assert any(
            item["package_id"] == "beichen.behavior.current_work"
            and item["guide"]
            for item in root["packages"]
        )
        assert any(
            item["llm_name"] == "beichen_explore_package"
            for item in root["direct_tools"]
        )

        memory = explore.handler.execute(
            {"package_id": "beichen.behavior.current_work.thread_tasks"},
            context,
        )
        assert memory["package_id"] == "beichen.behavior.current_work.thread_tasks"
        assert memory["guide"]
        assert any(
            item["llm_name"] == "xsy_ledger_write"
            and item["guide"]
            and "parameters" not in item
            and "definition_hash" not in item
            for item in memory["tools"]
        )
        assert any(
            item["llm_name"] == "xsy_ledger_query"
            for item in memory["tools"]
        )
    finally:
        registry.stop()


def test_memory_package_progressively_reveals_quick_and_detailed_queries(
    tmp_path,
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona-memory.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "fixture.memory",
                (
                    _fixture_registration(
                        "beichen.xingshi.query_business",
                        "xingshi_query",
                    ),
                    _fixture_registration(
                        "beichen.xingshi.get_business",
                        "xingshi_get_record",
                    ),
                    _fixture_registration(
                        "beichen.xingshi.mutate_business",
                        "xingshi_mutate_business",
                    ),
                    _fixture_registration(
                        "beichen.xingshi.run_formal",
                        "xingshi_run_formal",
                    ),
                ),
            ),
            FoundationCapabilityProvider(persona),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        event = message_event("capability:memory-progressive")
        mode = persona.resolve_work_mode("scope")
        catalog = registry.snapshot(mode, ControlMode.PROJECT)
        context = ToolExecutionContext(
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=ControlMode.PROJECT,
            work_mode=mode,
            work_mode_scope_key="scope",
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
            root_event=event,
        )
        explore = next(
            item
            for item in FoundationCapabilityProvider(persona).load()
            if item.definition.capability_id == "beichen.explore.package"
        )
        root = explore.handler.execute({}, context)
        assert any(
            item["package_id"] == "beichen.behavior.memory"
            for item in root["packages"]
        )
        memory = explore.handler.execute(
            {"package_id": "beichen.behavior.memory"}, context
        )
        assert any(
            item["package_id"] == "beichen.behavior.memory.formal"
            for item in memory["packages"]
        )
        assert any(
            item["package_id"] == "beichen.behavior.memory.maintenance"
            for item in memory["packages"]
        )
        formal = explore.handler.execute(
            {"package_id": "beichen.behavior.memory.formal"}, context
        )
        assert formal["guide"]
        assert [item["llm_name"] for item in formal["tools"]] == [
            "xingshi_get_record",
            "xingshi_query",
        ]
        assert all(item["guide"] for item in formal["tools"])
        maintenance = explore.handler.execute(
            {"package_id": "beichen.behavior.memory.maintenance"}, context
        )
        assert [item["llm_name"] for item in maintenance["tools"]] == [
            "xingshi_mutate_business",
            "xingshi_run_formal",
        ]
        assert "当前调用实际看到的完整提示词" in maintenance["guide"]
    finally:
        registry.stop()
