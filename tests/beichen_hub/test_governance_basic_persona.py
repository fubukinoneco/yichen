from __future__ import annotations

import base64
import json
from types import SimpleNamespace

import pytest

from core.beichen_hub.application import RuntimeHubSettingsStore
from core.beichen_hub.contracts import WorkModeSelectionSource
from core.beichen_hub.governance.content_apply import (
    ContentApplyOwner, ContentApplyTransportError, GovernanceApplyCommand, safe_candidate_error,
)
from core.beichen_hub.native_frontend import NativePseudoFrontend
from core.beichen_hub.prompting.persona_store import JsonPersonaStateStore
from core.beichen_hub.settings_projection import desktop_work_mode_scope


def setup_owner(tmp_path):
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    barrier = SimpleNamespace(begin_personality_model_switch=lambda: None,
                              finish_personality_model_switch=lambda: None)
    owner = ContentApplyOwner(candidate_root=tmp_path, persona_store=store, switch_barrier=barrier)
    candidate = {
        "appearance": {"ai_name": "Unified name", "avatar_data_url": "data:image/png;base64,YQ=="},
        "personality": "Unified personality",
        "work_modes": [{"mode_id": 1, "title": "Daily", "prompt": "New daily"},
                       {"mode_id": 2, "title": "Focus", "prompt": "New focus"}],
        "work_mode_selection": {"scope_key": desktop_work_mode_scope(), "mode_id": 2},
        "expected_base_revision": store.static_revision(),
    }
    return store, owner, candidate


def command(frozen):
    return GovernanceApplyCommand(proposal_id="proposal-unified", kind="persona_update",
                                  governance_revision=1, **frozen)


def test_basic_persona_commits_all_fields_and_selection_in_one_atomic_file(tmp_path):
    store, owner, candidate = setup_owner(tmp_path)
    hub_path = tmp_path / "hub.json"
    hub_path.write_text(json.dumps({"appearance": {"ai_name": "Legacy", "avatar_data_url": None},
                                    "time": {"timezone": "UTC"}}), encoding="utf-8")
    hub = RuntimeHubSettingsStore(hub_path)
    hub.bind_appearance_persona_store(store)
    assert hub.load_appearance()["ai_name"] == "Legacy"
    before = store.snapshot()
    frozen = owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    assert store.snapshot() == before
    result = owner.execute(command(frozen))
    assert result.applied
    saved = store.snapshot()
    assert saved.personality == candidate["personality"]
    assert saved.appearance.model_dump() == candidate["appearance"]
    assert saved.active_work_modes[desktop_work_mode_scope()] == 2
    assert [(mode.title, mode.prompt) for mode in saved.work_modes] == [("Daily", "New daily"), ("Focus", "New focus")]
    assert JsonPersonaStateStore(store.path).snapshot() == saved
    assert hub.load_appearance() == candidate["appearance"]
    assert hub.load_legacy_appearance()["ai_name"] == "Legacy"
    assert hub.load_time_settings()["timezone"] == "UTC"
    assert owner.execute(command(frozen)).applied


def test_basic_persona_stale_page_and_stale_approval_never_partially_apply(tmp_path):
    store, owner, candidate = setup_owner(tmp_path)
    frozen = owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    store.update_personality("Concurrent edit")
    before = store.path.read_bytes()
    with pytest.raises(ValueError, match="base_revision_mismatch"):
        owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    receipt = owner.execute(command(frozen))
    assert not receipt.applied
    assert receipt.failure_code == "beichen.governance.persona.base_revision_mismatch"
    assert store.path.read_bytes() == before
    assert store.snapshot().appearance is None


def test_basic_persona_disk_failure_preserves_live_and_durable_state(tmp_path, monkeypatch):
    store, owner, candidate = setup_owner(tmp_path)
    frozen = owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    before = store.snapshot()
    durable = store.path.read_bytes()
    original = store._atomic_write_bytes
    def fail_final(path, content):
        if path == store.path:
            raise OSError("private filesystem location")
        original(path, content)
    monkeypatch.setattr(store, "_atomic_write_bytes", fail_final)
    with pytest.raises(ContentApplyTransportError, match="content_apply_unavailable"):
        owner.execute(command(frozen))
    assert store.snapshot() == before
    assert store.path.read_bytes() == durable


@pytest.mark.parametrize("field,value,path", [
    ("appearance", {"ai_name": "", "avatar_data_url": None}, "appearance.ai_name"),
    ("work_modes", [{"mode_id": 1, "title": "Daily", "prompt": "x" * 32769}], "work_modes.0.prompt"),
    ("work_modes", [{"mode_id": 2, "title": "Focus", "prompt": ""}], "work_modes"),
    ("work_mode_selection", {"scope_key": desktop_work_mode_scope(), "mode_id": 3}, "work_mode_selection"),
    ("work_mode_selection", {"scope_key": "forged-other-session", "mode_id": 1}, "work_mode_selection.scope_key"),
    ("expected_base_revision", "not-a-revision", "expected_base_revision"),
])
def test_basic_persona_validation_is_field_specific_and_has_no_write(tmp_path, field, value, path):
    store, owner, candidate = setup_owner(tmp_path)
    before = store.path.read_bytes()
    candidate[field] = value
    with pytest.raises(ValueError) as captured:
        owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    assert f"candidate_input_invalid.{path}." in safe_candidate_error(captured.value)
    assert store.path.read_bytes() == before
    assert not (tmp_path / "governance").exists()


def test_basic_persona_accepts_one_megabyte_avatar_within_transport_budget(tmp_path):
    _, owner, candidate = setup_owner(tmp_path)
    candidate["appearance"]["avatar_data_url"] = "data:image/png;base64," + base64.b64encode(b"x" * 1024 * 1024).decode()
    frozen = owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    assert frozen["candidate_byte_length"] < 3 * 1024 * 1024
    assert owner.execute(command(frozen)).applied


def test_basic_persona_rejects_over_three_mib_before_candidate_publication(tmp_path):
    store, owner, candidate = setup_owner(tmp_path)
    candidate["work_modes"] = [
        {"mode_id": index, "title": "Mode", "prompt": "x" * 32768}
        for index in range(1, 100)
    ]
    before = store.path.read_bytes()
    with pytest.raises(ValueError, match="candidate_too_large"):
        owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    assert store.path.read_bytes() == before
    assert not (tmp_path / "governance").exists()


def test_basic_persona_preserves_other_scope_and_independent_llm_switch(tmp_path):
    store, owner, candidate = setup_owner(tmp_path)
    store.switch_work_mode("other-conversation", 1, source=WorkModeSelectionSource.LLM_ACTION)
    frozen = owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    apply = command(frozen)
    receipt = owner.execute(apply)
    assert receipt.applied
    assert store.snapshot().active_work_modes["other-conversation"] == 1
    store.switch_work_mode(desktop_work_mode_scope(), 1, source=WorkModeSelectionSource.LLM_ACTION)
    assert owner.execute(apply) == receipt
    assert store.snapshot().active_work_modes[desktop_work_mode_scope()] == 1


@pytest.mark.parametrize("avatar,code", [
    ("https://example.com/avatar.png", "avatar_data_url_invalid"),
    ("data:text/html;base64,YQ==", "avatar_data_url_invalid"),
    ("data:image/png;base64,!!", "avatar_base64_invalid"),
    ("data:image/png;base64," + base64.b64encode(b"x" * (1024 * 1024 + 1)).decode(), "avatar_too_large"),
], ids=["remote-url", "non-image", "invalid-base64", "over-one-mib"])
def test_basic_persona_avatar_validation_is_authoritative(tmp_path, avatar, code):
    store, owner, candidate = setup_owner(tmp_path)
    candidate["appearance"]["avatar_data_url"] = avatar
    before = store.path.read_bytes()
    with pytest.raises(ValueError) as captured:
        owner.freeze_candidate(kind="persona_update", basic_persona=candidate)
    assert safe_candidate_error(captured.value) == (
        "beichen.governance.candidate_input_invalid.appearance.avatar_data_url." + code
    )
    assert store.path.read_bytes() == before


@pytest.mark.parametrize("appearance", [None, {}, {"ai_name": "Bypass"}, "invalid"])
def test_direct_hub_appearance_write_is_rejected_before_other_settings(appearance):
    frontend = object.__new__(NativePseudoFrontend)
    with pytest.raises(ValueError, match="requires_governance"):
        frontend._update_hub_settings({"appearance": appearance, "time": {"timezone": "UTC"}})
