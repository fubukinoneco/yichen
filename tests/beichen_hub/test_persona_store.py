import pytest

from core.beichen_hub import (
    CapabilityKind,
    JsonPersonaStateStore,
    WorkModeDefinition,
    WorkModeSelectionSource,
)
from core.beichen_hub.errors import (
    HUB_WORK_MODE_NOT_FOUND,
    HubRuntimeError,
)


def test_new_persona_uses_visible_editable_default_template_and_persists(
    tmp_path,
) -> None:
    path = tmp_path / "persona.json"
    store = JsonPersonaStateStore(path)
    state = store.snapshot()
    assert state.personality == "我的名字是{{ASSISTANT_NAME}}，我是一个AI智能助手。"
    assert [(mode.mode_id, mode.title, mode.prompt) for mode in state.work_modes] == [
        (1, "日常模式", "")
    ]
    assert path.exists()

    store.update_personality("稳定的主人格")
    reloaded = JsonPersonaStateStore(path)
    assert reloaded.snapshot().personality == "稳定的主人格"
    assert reloaded.reset_personality().personality == ""


def test_existing_empty_or_missing_personality_is_not_backfilled(tmp_path) -> None:
    explicit_empty = tmp_path / "explicit-empty.json"
    explicit_empty.write_text(
        '{"personality":"","work_modes":[{"mode_id":1,"title":"日常模式","prompt":""}],"active_work_modes":{}}',
        encoding="utf-8",
    )
    missing_field = tmp_path / "missing-personality.json"
    missing_field.write_text(
        '{"work_modes":[{"mode_id":1,"title":"日常模式","prompt":""}],"active_work_modes":{}}',
        encoding="utf-8",
    )

    assert JsonPersonaStateStore(explicit_empty).snapshot().personality == ""
    assert JsonPersonaStateStore(missing_field).snapshot().personality == ""
    assert '"personality":""' in explicit_empty.read_text(encoding="utf-8")
    assert '"personality"' not in missing_field.read_text(encoding="utf-8")


def test_work_mode_is_global_definition_with_session_local_selection(
    tmp_path,
) -> None:
    path = tmp_path / "persona.json"
    store = JsonPersonaStateStore(path)
    store.upsert_work_mode(
        WorkModeDefinition(
            mode_id=2,
            title="教学模式",
            prompt="以教学步骤组织工作。",
        )
    )

    first = store.resolve_work_mode("session-a")
    assert first.definition.mode_id == 1
    assert first.source == WorkModeSelectionSource.DEFAULT

    switched = store.switch_work_mode(
        "session-a",
        2,
        source=WorkModeSelectionSource.LLM_ACTION,
    )
    assert switched.definition.mode_id == 2
    assert store.resolve_work_mode("session-a").definition.mode_id == 2
    assert store.resolve_work_mode("session-b").definition.mode_id == 1

    reloaded = JsonPersonaStateStore(path)
    assert reloaded.resolve_work_mode("session-a").definition.mode_id == 2


def test_unknown_mode_fails_without_changing_current_mode(tmp_path) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    assert store.resolve_work_mode("session-a").definition.mode_id == 1
    with pytest.raises(HubRuntimeError) as captured:
        store.resolve_work_mode("session-a", requested_mode_id=99)
    assert captured.value.code == HUB_WORK_MODE_NOT_FOUND
    assert store.resolve_work_mode("session-a").definition.mode_id == 1


def test_work_mode_capability_switches_default_to_allow(tmp_path) -> None:
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    assert store.capability_allowed(1, CapabilityKind.TOOL, "read_file")
    store.set_capability_enabled(
        1,
        CapabilityKind.TOOL,
        "read_file",
        False,
    )
    assert not store.capability_allowed(
        1,
        CapabilityKind.TOOL,
        "read_file",
    )
    assert store.capability_allowed(1, CapabilityKind.SKILL, "teaching")
