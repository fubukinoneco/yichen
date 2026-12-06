from __future__ import annotations

import pytest

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityRegistry,
    ControlMode,
    EngineeringCapabilityProvider,
    EngineeringConfig,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    PromptManager,
    ToolExecutionContext,
    work_mode_scope_key,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.prompting.modules.tool_navigation import render_tool_navigation
from core.beichen_hub.errors import (
    HUB_CAPABILITY_CATALOG_MISMATCH,
    HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
    HubRuntimeError,
)

from .runtime_factories import message_event
from .test_capability_executor import RecordingRecorder


def _registry(tmp_path, *, has_presenter=False):
    project = tmp_path / "project"
    project.mkdir()
    workspace = project / "runtime_state" / "beichen_hub" / "workspace"
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    engineering = EngineeringCapabilityProvider(
        config=EngineeringConfig(),
        project_root=str(project),
        workspace_root=str(workspace),
    )
    if has_presenter:
        engineering.resolver.directory_access.bind_native_document_presenter(lambda *_: {"status": "unavailable"})
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(persona),
            engineering,
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    return persona, registry


@pytest.mark.parametrize("has_presenter", [False, True])
def test_generated_html_navigation_follows_disclosed_engineering_directory(tmp_path, has_presenter):
    persona, registry = _registry(tmp_path, has_presenter=has_presenter)
    try:
        mode = persona.resolve_work_mode("scope")
        catalog = registry.snapshot(mode, ControlMode.WORKSPACE)
        text = render_tool_navigation(catalog=catalog, modes=(), current=mode)
        assert ("engineering.fs.present_html" in {item.capability_id for item in catalog.disclosure_capabilities}) == has_presenter
        assert ("engineering_present_html" in text) == has_presenter
        assert ("pending 不是已打开" in text) == has_presenter
        assert ("按写入回执交付文件并说明无法预览" in text) == (not has_presenter)
    finally:
        registry.stop()


def test_control_mode_filters_catalog_and_snapshot(tmp_path) -> None:
    persona, registry = _registry(tmp_path)
    mode = persona.resolve_work_mode("scope")
    try:
        workspace = registry.snapshot(mode, ControlMode.WORKSPACE)
        project = registry.snapshot(mode, ControlMode.PROJECT)
        workspace_ids = {
            item.capability_id for item in workspace.capabilities
        }
        project_ids = {
            item.capability_id for item in project.capabilities
        }
        assert workspace.control_mode == ControlMode.WORKSPACE
        assert project.control_mode == ControlMode.PROJECT
        assert "engineering.fs.read_text" in workspace_ids
        assert "engineering.fs.request_root_access" in workspace_ids
        assert "engineering.fs.request_root_access" in project_ids
        assert "engineering.command.run" not in workspace_ids
        assert "engineering.test.run" not in workspace_ids
        assert "engineering.command.run" in project_ids
        assert "engineering.test.run" in project_ids
        assert workspace.catalog_hash != project.catalog_hash
    finally:
        registry.stop()


def test_full_system_catalog_is_rejected(tmp_path) -> None:
    persona, registry = _registry(tmp_path)
    try:
        with pytest.raises(HubRuntimeError) as captured:
            registry.snapshot(
                persona.resolve_work_mode("scope"),
                ControlMode.FULL_SYSTEM,
            )
        assert captured.value.code == (
            HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED
        )
    finally:
        registry.stop()


def test_executor_rejects_control_mode_mismatch(tmp_path) -> None:
    persona, registry = _registry(tmp_path)
    event = message_event(
        "engineering:catalog-mismatch",
        control_mode=ControlMode.PROJECT,
    )
    assert event.execution is not None
    mode = persona.resolve_work_mode(work_mode_scope_key(event))
    catalog = registry.snapshot(mode, ControlMode.WORKSPACE)
    context = ToolExecutionContext(
        run_id=new_run_id(),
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
    )
    executor = CapabilityExecutor(
        registry=registry,
        recorder=RecordingRecorder(),
    )
    executor.start()
    try:
        with pytest.raises(HubRuntimeError) as captured:
            executor.execute_ordered(
                [],
                catalog=catalog,
                context=context,
            )
        assert captured.value.code == HUB_CAPABILITY_CATALOG_MISMATCH
    finally:
        executor.stop()
        registry.stop()


def test_prompt_manager_saves_workspace_filtered_tools(tmp_path) -> None:
    persona, registry = _registry(tmp_path)
    event = message_event(
        "engineering:workspace-prompt",
        control_mode=ControlMode.WORKSPACE,
    )
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        # Legacy speaker metadata is deliberately ignored.
                        "authorization": {"role": "core_admin"},
                    }
                }
            )
        }
    )
    manager = PromptManager(
        persona_store=persona,
        tool_navigation_provider=registry,
    )
    try:
        assembly = manager.assemble(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
        )
        names = {
            tool.name for tool in assembly.snapshot.capability_catalog.tools
        }
        assert assembly.snapshot.control_mode == ControlMode.WORKSPACE
        assert "engineering_fs_read_text" in names
        assert "engineering_command_run" not in names
        assert "engineering_test_run" not in names
    finally:
        registry.stop()
