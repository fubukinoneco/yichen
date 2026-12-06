from __future__ import annotations

from types import SimpleNamespace
from datetime import timedelta

import pytest

from core.beichen_hub import (
    BeichenApplication,
    JsonPersonaStateStore,
    LLMCoreMaintenanceConfig,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id, utc_now
from core.beichen_hub.contracts.work_mode import PersonaAppearance
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.settings_projection import (
    read_prompt_projection,
    read_desktop_work_mode,
)
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.model_roles import ModelRoleSettings
from core.beichen_hub.personality_model import PersonalityModelControlService
from core.beichen_hub.system_event_journal import SystemEventJournal
from core.beichen_hub.contracts import ScheduleKind
from .test_scheduling import task
from .runtime_factories import message_event


@pytest.fixture
def application(tmp_path):
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    app.start()
    yield app
    app.stop()


def test_configuration_prompt_read_has_no_persona_mutation(application, monkeypatch):
    before = application.persona_store.snapshot()
    monkeypatch.setattr(
        application.persona_store,
        "resolve_work_mode",
        lambda *args, **kwargs: pytest.fail(
            "settings read must not resolve a run mode"
        ),
    )
    personality = read_prompt_projection(application, section="personality")
    tools = read_prompt_projection(application, section="tool_navigation")
    assert personality["source"] == "configuration"
    assert "{{ASSISTANT_NAME}}" not in personality["content"]
    assert personality["token_estimate"] > 0
    assert tools["content"]
    assert application.persona_store.snapshot() == before


@pytest.mark.parametrize("has_appearance", [False, True])
def test_configuration_persona_name_uses_one_snapshot(
    tmp_path, monkeypatch, has_appearance
):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    state = persona.snapshot().model_copy(
        update={
            "personality": "captured-body {{ASSISTANT_NAME}}",
            "appearance": (
                PersonaAppearance(ai_name="captured-name") if has_appearance else None
            ),
        }
    )
    persona.replace_governed_static_state(
        state, expected_base_revision=persona.static_revision()
    )
    snapshot = persona.snapshot
    snapshot_calls = 0
    fallback_calls = 0

    def capture_then_publish():
        nonlocal snapshot_calls
        snapshot_calls += 1
        captured = snapshot()
        persona.replace_governed_static_state(
            captured.model_copy(
                update={
                    "personality": "new-body {{ASSISTANT_NAME}}",
                    "appearance": PersonaAppearance(ai_name="new-name"),
                }
            ),
            expected_base_revision=persona.static_revision(),
        )
        return captured

    def legacy_appearance():
        nonlocal fallback_calls
        fallback_calls += 1
        assert not has_appearance, "governed appearance must not be read again"
        return {"ai_name": "legacy-name", "avatar_data_url": None}

    monkeypatch.setattr(persona, "snapshot", capture_then_publish)
    application = SimpleNamespace(
        persona_store=persona,
        hub_settings=SimpleNamespace(load_legacy_appearance=legacy_appearance),
    )
    result = read_prompt_projection(application, section="personality")

    expected_name = "captured-name" if has_appearance else "legacy-name"
    assert f"captured-body {expected_name}" in result["content"]
    assert "new-body" not in result["content"]
    assert "new-name" not in result["content"]
    assert snapshot_calls == 1
    assert fallback_calls == (0 if has_appearance else 1)
    assert snapshot().personality == "new-body {{ASSISTANT_NAME}}"


@pytest.mark.parametrize("reader", ["configuration", "prompt_manager"])
def test_first_appearance_migration_preserves_legacy_name_in_captured_prompt(
    application, monkeypatch, reader
):
    application.hub_settings.path.write_text(
        '{"appearance":{"ai_name":"legacy-name","avatar_data_url":null}}',
        encoding="utf-8",
    )
    application.hub_settings.reload()
    application.persona_store.update_personality("captured-body {{ASSISTANT_NAME}}")
    snapshot = application.persona_store.snapshot
    assert snapshot().appearance is None
    snapshot_calls = 0

    def capture_then_migrate():
        nonlocal snapshot_calls
        snapshot_calls += 1
        captured = snapshot()
        if captured.appearance is None:
            application.persona_store.replace_governed_static_state(
                captured.model_copy(
                    update={
                        "personality": "new-body {{ASSISTANT_NAME}}",
                        "appearance": PersonaAppearance(ai_name="new-name"),
                    }
                ),
                expected_base_revision=application.persona_store.static_revision(),
            )
        return captured

    monkeypatch.setattr(application.persona_store, "snapshot", capture_then_migrate)
    if reader == "configuration":
        content = read_prompt_projection(application, section="personality")["content"]
    else:
        event = message_event("prompt-manager:first-appearance-migration")
        content = application.prompt_manager.assemble(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
        ).snapshot.system_prompt

    assert "captured-body legacy-name" in content
    assert "new-name" not in content
    assert "new-body" not in content
    assert snapshot_calls == 1
    assert application.hub_settings.load_appearance()["ai_name"] == "new-name"
    assert application.hub_settings.load_legacy_appearance()["ai_name"] == "legacy-name"


def test_work_mode_projection_omits_appearance_without_changing_authority(tmp_path):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    state = persona.snapshot().model_copy(update={
        "appearance": PersonaAppearance(
            ai_name="governed-name", avatar_data_url="data:image/png;base64," + "a" * 1_398_100
        ),
    })
    persona.replace_governed_static_state(
        state, expected_base_revision=persona.static_revision()
    )
    before = persona.snapshot()
    revision = persona.static_revision()
    projection = read_desktop_work_mode(SimpleNamespace(persona_store=persona))

    assert "appearance" not in projection["persona"]
    assert projection["persona"] == before.model_dump(mode="json", exclude={"appearance"})
    assert projection["target_work_mode_id"] == before.active_work_modes.get(projection["scope_key"], 1)
    assert persona.snapshot() == before
    assert persona.static_revision() == revision


def test_latest_prompt_never_falls_back_or_discloses_other_modules():
    store = SimpleNamespace(latest=lambda: None)
    app = SimpleNamespace(runtime_evidence=SimpleNamespace(prompt_snapshots=store))
    assert (
        read_prompt_projection(app, section="personality", source="latest")["state"]
        == "unavailable"
    )
    snapshot = SimpleNamespace(
        snapshot_id="snapshot-1",
        created_at=utc_now(),
        work_mode_id=2,
        modules=[
            SimpleNamespace(
                module_id=SimpleNamespace(value="personality"),
                rendered_content="actual persona",
            )
        ],
        context=SimpleNamespace(
            selected=[
                SimpleNamespace(
                    fragment=SimpleNamespace(
                        category="notebook",
                        provenance="notebook:v3:frozen",
                        content="[线程账本]\nprivate",
                    )
                ),
                SimpleNamespace(
                    fragment=SimpleNamespace(
                        category="notebook",
                        provenance="notebook:v3:frozen",
                        content="[主动笔记]\nnote",
                    )
                ),
                SimpleNamespace(
                    fragment=SimpleNamespace(
                        category="history",
                        provenance="conversation",
                        content="private conversation",
                    )
                ),
            ]
        ),
        messages=["private conversation"],
    )
    store.latest = lambda: snapshot
    assert (
        read_prompt_projection(app, section="personality", source="latest")["content"]
        == "actual persona"
    )
    notes = read_prompt_projection(app, section="notebook", source="latest")
    assert notes["content"] == "[主动笔记]\nnote"
    assert "private" not in str(notes)
    empty = read_prompt_projection(app, section="tool_navigation", source="latest")
    assert empty["content"] == "" and empty["token_estimate"] == 0


class Responder:
    def __init__(self):
        self.result = None
        self.error = None

    def complete(self, result):
        self.result = result

    def fail(self, code, **kwargs):
        self.error = code


def test_notebook_projection_save_rereads_and_rejects_stale_revision(application):
    runtime = SimpleNamespace(application=application)

    def call(operation, payload):
        responder = Responder()
        SidecarApplicationRuntime._handle_settings_projection(
            runtime, SimpleNamespace(operation=operation, payload=payload), responder
        )
        return responder

    initial = call("settings.notebook.read", {}).result
    assert initial["prompt"]["content"] == ""
    assert initial["prompt"]["token_estimate"] == 0
    row = initial["rows"][0]
    payload = dict(
        field_key=row["field_key"],
        content="saved note",
        expected_revision=row["revision"],
        modified_by="PID_TEST",
    )
    saved = call("settings.notebook.save", payload)
    assert saved.error is None
    assert saved.result["applied"] is True
    assert saved.result["row"]["content"] == "saved note"
    assert saved.result["row"] in saved.result["rows"]
    assert "saved note" in saved.result["prompt"]["content"]
    stale = call("settings.notebook.save", payload)
    assert stale.error == "notebook.active_note_revision_conflict"
    invalid = call("settings.notebook.read", {"workspace_id": "someone-else"})
    assert invalid.error == "beichen.settings_request_invalid"


def test_desktop_work_mode_switch_is_scoped_and_survives_next_message(application):
    from core.beichen_hub.connectors.native import (
        NativeInteractionConnector,
        NATIVE_DESKTOP_SESSION_ID,
    )
    from core.beichen_hub.prompting import work_mode_scope_key

    store = application.persona_store
    store.upsert_work_mode(
        store.get_work_mode(1).model_copy(update={"mode_id": 2, "title": "Review"})
    )
    before = read_desktop_work_mode(application)
    responder = Responder()
    SidecarApplicationRuntime._handle_settings_projection(
        SimpleNamespace(application=application),
        SimpleNamespace(
            operation="settings.work_mode.switch",
            payload={"target_work_mode_id": 2, "modified_by": "PID_TEST"},
        ),
        responder,
    )
    assert responder.error is None
    assert responder.result["applied"] is True
    assert responder.result["target_work_mode_id"] == 2
    assert responder.result["scope_key"] == before["scope_key"]
    connector = NativeInteractionConnector()
    info = connector.text_information(
        text="next message",
        channel_id="",
        model_id="",
        session_id=NATIVE_DESKTOP_SESSION_ID,
        work_mode_id=None,
    )
    event = connector.bridge.to_inbound_event(info)
    assert event.execution.work_mode_id is None
    resolved = store.resolve_work_mode(
        work_mode_scope_key(event), event.execution.work_mode_id
    )
    assert resolved.definition.mode_id == 2
    assert store.snapshot().active_work_modes == {before["scope_key"]: 2}
    invalid = Responder()
    SidecarApplicationRuntime._handle_settings_projection(
        SimpleNamespace(application=application),
        SimpleNamespace(
            operation="settings.work_mode.switch",
            payload={
                "target_work_mode_id": 1,
                "modified_by": "PID_TEST",
                "scope_key": "other",
            },
        ),
        invalid,
    )
    assert invalid.error == "beichen.settings_request_invalid"
    assert read_desktop_work_mode(application)["target_work_mode_id"] == 2


def test_qq_connector_activation_failure_restores_persisted_settings(
    application, monkeypatch
):
    frontend = application.create_native_frontend(port=0)
    before = application.napcat_settings.get()
    original = application.napcat_connector.update_settings
    calls = []

    def fail_once(settings):
        calls.append(settings)
        if len(calls) == 1:
            raise RuntimeError("activation failed")
        original(settings)

    monkeypatch.setattr(application.napcat_connector, "update_settings", fail_once)
    with pytest.raises(HubRuntimeError, match="previous settings were restored"):
        frontend._update_napcat_settings({"bot_qq": "987654"})
    assert application.napcat_settings.get()["settings"] == before["settings"]
    assert application.napcat_connector.settings.bot_qq == before["settings"]["bot_qq"]


def test_channel_failed_recovery_is_not_reported_as_restored():
    def fail_reload():
        raise RuntimeError("reload failed")

    runtime = SimpleNamespace(
        reload_repair=fail_reload,
        config_store=SimpleNamespace(replace_channels=lambda value: None),
    )
    with pytest.raises(ValueError, match="could not be confirmed active"):
        BeichenApplication._reload_llm_core_or_rollback(
            SimpleNamespace(llm_core_runtime=runtime), object()
        )


@pytest.mark.parametrize("prior_still_active", [True, False])
def test_busy_llm_core_rolls_back_channel_config_and_checks_active_catalog(prior_still_active):
    from core.llm_core.runtime import LLMCoreInFlightError

    attempts, restored = [], []

    def busy():
        attempts.append(True)
        raise LLMCoreInFlightError(active_tasks=1, generation=4)

    prior = object()
    runtime = SimpleNamespace(
        reload_repair=busy,
        config_store=SimpleNamespace(replace_channels=restored.append),
        channels_config=prior if prior_still_active else object(),
    )
    reason = "prior channel catalog is active" if prior_still_active else "could not be confirmed active"
    with pytest.raises(ValueError, match=reason):
        BeichenApplication._reload_llm_core_or_rollback(SimpleNamespace(llm_core_runtime=runtime), prior)
    assert attempts == [True, True] and restored == [prior]


def test_primary_save_has_one_durable_authority_and_rejects_mixed_updates(
    tmp_path, monkeypatch
):
    barrier = SimpleNamespace(
        prepare=lambda transition: None,
        drain=lambda transition: None,
        commit=lambda transition: None,
        abort=lambda transition, failure: None,
    )
    service = PersonalityModelControlService(
        tmp_path / "primary.json",
        switch_barrier=barrier,
        capacity_probe=SimpleNamespace(probe=lambda binding: 1),
    )
    routes = [
        dict(
            channel_id="test",
            model_id=model,
            enabled=True,
            selectable=True,
            operations=["chat", "embedding"],
        )
        for model in ("first", "second")
    ]
    settings = ModelRoleSettings(tmp_path / "roles.json", lambda: routes)
    settings.bind_personality_model(service)
    monkeypatch.setattr(
        settings,
        "_persist_roles",
        lambda roles: pytest.fail("primary save must not write legacy role mirror"),
    )
    initial = settings.update(
        {"roles": {"primary_chat": {"channel_id": "test", "model_id": "first"}}}
    )
    assert initial["selected"]["model_id"] == "first"
    before = service.snapshot()
    with pytest.raises(ValueError, match="separately"):
        settings.update_with_activation(
            {
                "roles": {
                    "primary_chat": {"channel_id": "test", "model_id": "second"},
                    "embedding": {"channel_id": "test", "model_id": "second"},
                }
            },
            lambda routes: pytest.fail(
                "mixed saves must fail before channel activation"
            ),
        )
    assert service.snapshot() == before
    saved = settings.update(
        {"roles": {"primary_chat": {"channel_id": "test", "model_id": "second"}}}
    )
    assert saved["selected"]["model_id"] == "second"
    assert service.read().binding.model_id == "second"


def test_system_event_page_has_real_total_and_invalidates_after_append(tmp_path):
    journal = SystemEventJournal(tmp_path / "logs")
    journal.start()
    for index in range(23):
        journal.record_operational_event(
            name="automation.owner_result", severity="info", source_component="beichen.automation",
            payload={"count": index},
        )
    first = journal.page(limit=10)
    assert first["total"] == 23
    assert [row["detail"]["count"] for row in first["records"]] == list(range(22, 12, -1))
    last = journal.page(limit=10, offset=100000)
    assert last["offset"] == 20 and len(last["records"]) == 3
    journal.record_operational_event(
        name="scheduler.tick_failed", severity="error", source_component="beichen.scheduler", payload={},
    )
    refreshed = journal.page(limit=5)
    assert refreshed["total"] == 24 and refreshed["records"][0]["name"] == "scheduler.tick_failed"


def test_automation_pages_query_only_visible_schedules(application, monkeypatch):
    repository = application.schedule_service._repository
    for index in range(23):
        repository.create(
            task(
                kind=ScheduleKind.ONCE,
                next_fire_at=utc_now() + timedelta(days=1, seconds=index),
            )
        )
    captured = []
    original = application.schedule_service.latest_occurrences
    monkeypatch.setattr(
        application.schedule_service,
        "latest_occurrences",
        lambda ids: captured.append(ids) or original(ids),
    )
    page = application.automation_payload(board="free", page=3, page_size=10)
    assert page["total"] == 23 and page["page"] == 3
    assert len(page["items"]) == 3 and len(captured[-1]) == 3
    assert page["system_tasks"] == []
    clamped = application.automation_payload(board="free", page=9999, page_size=10)
    assert clamped["page"] == 3


def test_automation_failed_apply_restores_file_and_effective_values(
    application, monkeypatch
):
    task_id = "schedule_event_source"
    before = application._load_automation_settings()
    effective = next(
        item["editable_settings"]
        for item in application._system_automation_tasks()
        if item["task_id"] == task_id
    )
    calls = []

    def fail_once(task_id, settings, *, restart):
        calls.append(settings)
        if len(calls) == 1:
            raise RuntimeError("task activation failed")

    monkeypatch.setattr(application, "_set_automation_task_config", fail_once)
    with pytest.raises(ValueError, match="previous settings were restored"):
        application.update_automation_task(
            {"task_id": task_id, "settings": {**effective, "poll_seconds": 2}}
        )
    assert application._load_automation_settings() == before
    assert calls[-1] == effective


def test_automation_save_does_not_replace_corrupt_existing_settings(application):
    path = application.automation_settings_path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("{broken settings", encoding="utf-8")
    with pytest.raises(ValueError, match="no changes were saved"):
        application.update_automation_task(
            {
                "task_id": "schedule_event_source",
                "settings": {"poll_seconds": 2, "due_batch_size": 1},
            }
        )
    assert path.read_text(encoding="utf-8") == "{broken settings"


def test_automation_save_receipt_is_built_inside_its_write_boundary(
    application, monkeypatch
):
    def receipt():
        assert application._automation_settings_lock._is_owned()
        return {"snapshot": "current"}

    monkeypatch.setattr(application, "automation_payload", receipt)
    saved = application.update_automation_task(
        {
            "task_id": "schedule_event_source",
            "settings": {"poll_seconds": 2, "due_batch_size": 1},
        }
    )
    assert saved == {"snapshot": "current", "applied": True}


def test_private_prompt_fragments_reject_plain_http(application):
    from urllib.error import HTTPError
    from .test_native_frontend import request_json, TEST_ACCESS_TOKEN

    frontend = application.create_native_frontend(
        port=0, access_token=TEST_ACCESS_TOKEN
    )
    frontend.start()
    try:
        for query in ("section=notebook", "section=personality&source=latest"):
            with pytest.raises(HTTPError) as error:
                request_json(frontend.url + "/api/hub/prompts?" + query)
            assert error.value.code == 403
    finally:
        frontend.stop()


def test_appearance_name_cannot_break_html_or_javascript(application, monkeypatch):
    import subprocess
    from html.parser import HTMLParser

    name = "O'Brien </script><img onerror=alert(1)> {{NAVIGATION}}"
    monkeypatch.setattr(
        application.hub_settings,
        "load_appearance",
        lambda: {
            "ai_name": name,
            "avatar_data_url": None,
        },
    )
    html = application.create_native_frontend(port=0)._page("/settings")

    class ScriptParser(HTMLParser):
        def __init__(self):
            super().__init__()
            self.scripts = []
            self.in_script = False
            self.dangerous_images = []

        def handle_starttag(self, tag, attrs):
            if tag == "script":
                self.scripts.append("")
                self.in_script = True
            if tag == "img" and "onerror" in dict(attrs):
                self.dangerous_images.append(attrs)

        def handle_endtag(self, tag):
            if tag == "script":
                self.in_script = False

        def handle_data(self, data):
            if self.in_script:
                self.scripts[-1] += data

    parser = ScriptParser()
    parser.feed(html)
    assert len(parser.scripts) == 1
    assert not parser.dangerous_images
    result = subprocess.run(
        ["node", "--check"],
        input=parser.scripts[0],
        text=True,
        encoding="utf-8",
        capture_output=True,
    )
    assert result.returncode == 0, result.stderr
