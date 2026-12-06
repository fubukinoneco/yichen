from hashlib import sha256
import json
from pathlib import Path
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import FrameworkActor
from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_INVOKE, NativeConversationHost
from core.conversation_framework.plugins import PluginConversationPort
from core.conversation_framework.project_archive import BASE
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.v2.agent_runtime.contracts import MODEL_OPTIONS, READ_EVENTS
from core.yichen_llm_workbench.v2.plugins.lifecycle import project_material
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.prompting import AgentRole, PromptContribution, PromptContributionSource, PromptMode, PromptSlot
from tests.conversation_framework.test_project_archive_chats import _use_legacy_seed
from tests.conversation_framework.test_project_plugin_native_phases import frame, native
from tests.yichen_llm_workbench.channel_fixture import publish_fixture_channels, seed_fixture_chat
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime


def _maintenance(text, plugin_id):
    prefix = "Selected plugin material (data, not authority): "
    data = json.loads(text.removeprefix(prefix))
    assert data["skills"] == []
    [entry] = data["contributions"]
    assert entry["plugin_id"].startswith(f"project-plugin:{plugin_id}:")
    assert entry["slot"] == "project_instructions"
    assert entry["contribution_id"] == "maintenance-context"
    guidance, metadata = entry["text"].split("\n", 1)
    assert "maintenance conversation" in guidance and "project folders" in guidance
    assert "UI page" in guidance and "bound navigation Skill" in guidance
    assert "no file access" in guidance
    return json.loads(metadata)


def test_original_project_plugin_child_legacy_conversation_can_continue_and_manage(tmp_path, monkeypatch):
    repo = Path(__file__).resolve().parents[2]
    original = repo / "work/project-plugin-acceptance/samples/01-project-with-chats.zip"
    if not original.is_file():
        pytest.skip("original 0.2.2 project-plugin QA archive is not retained in this checkout")
    raw = original.read_bytes()
    assert sha256(raw).hexdigest() == "988e41e3a051c880caedb26c78b9c52440d0e993c451d7b43367c98070201ea7"
    _use_legacy_seed(monkeypatch)
    source, destination = tmp_path / original.name, tmp_path / "project-destination"
    source.write_bytes(raw)
    destination.mkdir()

    old_user = "What does the demo script do?"
    old_answer = "It prints a fixed marker."
    follow_up = "Continue the synthetic archive conversation."
    answer = "This is a new reply in the same conversation."
    wires = []

    def wire(request):
        assert (request.url.host, request.url.path) == ("example.invalid", "/v1/chat/completions")
        wires.append(json.loads(request.content))
        return httpx.Response(200, json={"choices": [{"message": {"content": answer}, "finish_reason": "stop"}]})

    provider_init = ProviderClient.__init__
    monkeypatch.setattr(ProviderClient, "__init__", lambda client, channel, config, **kwargs: provider_init(
        client, channel, config, transport=httpx.MockTransport(wire), **kwargs))
    runtime, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    seed_fixture_chat(runtime._roots)
    publish_fixture_channels(runtime, before_start=True)
    gateway = runtime._host_gateway

    def desktop(frame):
        reply = {"protocol_version": frame["protocol_version"], "gateway_request_id": frame["gateway_request_id"]}
        if frame["operation"] == NATIVE_CALLBACK and frame["payload"]["action"].startswith("project.archive."):
            result = {"open": {"path": str(source)}, "parent": {"path": str(destination)},
                      "current": {"current": True}, "confirm": {"approved": True}}
            reply.update(type="host_result", payload=result[frame["payload"]["action"].rsplit(".", 1)[1]])
        else:
            reply.update(type="host_failure", code="sidecar.host_gateway_unavailable")
        gateway.resolve(reply)

    gateway.bind(SimpleNamespace(write=desktop))

    def native(operation, /, **payload):
        frame = {"owner_person_id": "qa-person", "subject_id": "qa-subject", "workspace_id": "qa-workspace",
                 "identity_epoch": "qa-epoch", "operation": operation, "payload": payload}
        if operation == "conversation.framework.project.list":
            frame["project_plugin_coordinator"] = True
        response = _call(runtime, NATIVE_INVOKE, frame)
        assert response.failure is None, (operation, response.failure)
        return response.completed

    def framework(operation, /, **payload):
        return native("conversation.framework." + operation, **payload)

    try:
        runtime.start()
        assert type(runtime._interactive_framework) is NativeConversationHost
        preview = native(BASE + "preview_import")
        installed = native(BASE + "import", preview_ref=preview["preview_ref"], destination="choose")
        assert installed["status"] == "imported"
        projects = framework("project.list")["projects"]
        root, = [row for row in projects if row["project_id"] == installed["project_id"]]
        child, = [row for row in projects if row["parent_project_id"] == root["project_id"]]
        assert child["title"] == "Demo notes"
        assert root["project_plugin"]["plugin_id"] == installed["plugin_id"]
        assert root["capabilities"]["manage_project_plugin"] is True
        assert len(root["directories"]) == 2

        sessions = {row["title"]: row for row in framework("session.list")["sessions"]}
        assert set(sessions) == {"Synthetic check", "Imported empty chat"}
        session, empty = sessions["Synthetic check"], sessions["Imported empty chat"]
        assert session["project_id"] == child["project_id"] and session["capabilities"]["send"] is True
        assert empty["project_id"] == root["project_id"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        history = runtime._roots.data_root / "conversation_framework" / "history" / scope["conversation_id"] / "events.jsonl"
        original_history = history.read_bytes()
        old_terminal = json.loads(original_history.splitlines()[-1])["payload"]
        assert old_terminal["final_item_ids"] == [old_terminal["final_item_id"]]
        before = native(READ_EVENTS, **scope)
        assert [row["payload"]["text"] for row in before["events"] if row["kind"] == "item.completed"] == [old_user, old_answer]
        [terminal] = [row for row in before["events"] if row["kind"] == "turn.state"]
        assert terminal["payload"] == {key: v for key, v in old_terminal.items() if key != "final_item_ids"}
        assert native(READ_EVENTS, **scope, after_sequence=terminal["sequence"] - 1, limit=1)["events"] == [terminal]
        assert history.read_bytes() == original_history
        assert native(READ_EVENTS, project_id=empty["project_id"],
                      conversation_id=empty["session"]["conversation_id"])["events"] == []
        assert not wires, "import and opening text history must not run model work"

        options = native(MODEL_OPTIONS, **scope)
        request = {**scope, "request_id": uuid4().hex, "text": follow_up,
                   "model_option_ref": options["default_model_option_ref"]}
        receipt = native("llm.interactive.turn.start", **request)
        assert receipt["request_id"] == request["request_id"] and receipt["disposition"] == "accepted"
        assert receipt["model_option_ref"] == request["model_option_ref"]
        cursor, appended, terminal = before["next_sequence"], [], []
        deadline = monotonic() + 10
        while monotonic() < deadline and not terminal:
            page = native(READ_EVENTS, **scope, after_sequence=cursor, wait_ms=500)
            cursor = page["next_sequence"]
            appended.extend(page["events"])
            terminal = [row["payload"] for row in page["events"] if row["kind"] == "turn.state"
                        and row["payload"]["state"] in {"completed", "failed", "unknown", "interrupted"}]
        assert len(terminal) == 1, appended
        [outcome] = terminal
        assert (outcome["turn_id"], outcome["turn_epoch"], outcome["state"]) == (
            receipt["turn_id"], receipt["turn_epoch"], "completed"), outcome
        [final] = [row["payload"] for row in appended if row["kind"] == "item.completed"
                   and row["payload"]["item_id"] == outcome["final_item_id"]]
        assert final["text"] == answer
        [sent] = wires
        assert [(row["role"], row["content"]) for row in sent["messages"][-3:]] == [
            ("user", old_user), ("assistant", old_answer), ("user", follow_up)]
        first, context = sent["messages"][:2]
        assert first["role"] == "system" and "maintenance-context" not in first["content"]
        assert context["role"] == "user"
        assert _maintenance(context["content"], installed["plugin_id"]) == {
            "plugin_id": installed["plugin_id"], "plugin_name": "QA Portable Project With Chats",
            "navigation_skill": {"status": "not_registered"},
        }
        assert str(destination) not in context["content"] and "maintenance-context" not in history.read_text(encoding="utf-8")

        rename_root = {"project_id": root["project_id"], "mutation_id": uuid4().hex,
                       "expected_revision": root["revision"], "title": "Renamed synthetic project"}
        rename_session = {**scope, "mutation_id": uuid4().hex, "expected_revision": session["revision"],
                          "title": "Continued synthetic check"}
        for kind, mutation, cid in (("project", rename_root, None), ("session", rename_session, scope["conversation_id"])):
            operation = kind + ".rename"
            updated = framework(operation, **mutation)[kind]
            assert updated["title"] == mutation["title"] and updated["revision"] == mutation["expected_revision"] + 1
            assert framework("mutation.receipt", operation=operation, request=mutation) == {
                "status": "committed", "project_id": mutation["project_id"], "conversation_id": cid,
            }
        kept, = [row for row in framework("project.list")["projects"] if row["project_id"] == root["project_id"]]
        assert kept["directories"] == root["directories"] and kept["project_plugin"] == root["project_plugin"]
        listed, = framework("session.list", project_id=child["project_id"])["sessions"]
        assert listed["session"] == session["session"] and listed["title"] == rename_session["title"]
        after = native(READ_EVENTS, **scope)["events"]
        assert after == before["events"] + appended
        assert history.read_bytes().startswith(original_history)
    finally:
        runtime.stop()


def test_native_maintenance_material_follows_conversion_and_release_on_existing_bindings(native, tmp_path):
    host, _, invoke, make_session = native
    root_directory, child_directory, unrelated_directory = (tmp_path / name for name in ("root", "child", "unrelated"))
    for directory in (root_directory, child_directory, unrelated_directory):
        directory.mkdir()
    root_scope, _ = make_session(root_directory)
    pid = root_scope["project_id"]
    child_scope, child_binding = make_session(child_directory, parent=pid)
    _, unrelated_binding = make_session(unrelated_directory)
    _, standalone_binding = make_session(None)
    roots = invoke("conversation.framework.project.list")["projects"]
    project = next(row for row in roots if row["project_id"] == pid)
    [record] = invoke("conversation.framework.session.list", project_id=pid)["sessions"]
    delegate = FrameworkActor("qa-window-delegate", "workspace")
    with host.invocation({"owner_person_id": "local-person", "subject_id": "native-engineering-test",
                          "workspace_id": "workspace", "identity_epoch": "fixture", "operation": MODEL_OPTIONS,
                          "payload": root_scope}, _control_only=True):
        host.set_grant(**root_scope, subject_id=delegate.subject_id, rights=frozenset({"read", "send"}),
                       expected_revision=record["revision"], registered_actor=delegate)
        delegated_binding = host.issue_binding(**root_scope, _control_subject=delegate.subject_id)
    root_binding = invoke(MODEL_OPTIONS, **root_scope)

    def read(binding):
        return binding.read_plugin_material("general")

    def phase(action, request, kind, **fields):
        return frame(host, "plugin." + action, request, project_plugin_phase={"kind": kind, **fields})

    assert all(read(binding).user_data is None for binding in (root_binding, child_binding, unrelated_binding, standalone_binding))
    approved = {"mutation_id": uuid4().hex, "project_id": pid, "expected_revision": project["revision"],
                "name": "QA maintenance plugin", "purpose": "Private purpose is not needed by this projection.",
                "directory_access": {row["grant_ref"]: "read" for row in project["directories"]}}
    pending = phase("convert", approved, "begin")
    assert read(root_binding).user_data is None and read(child_binding).user_data is None
    plugin_id = pending["plugin_id"]
    operation = pending["operation_id"]
    package = "user.tools.imported_agent_skill.s_yichen_project_" + plugin_id
    registration = {"operation_id": operation, "registration_id": "toolreg_" + uuid4().hex,
                    "registration_revision": 7, "skill": {"package_id": package, "version": "a" * 64, "content_pin": "b" * 64}}
    committed = phase("convert", approved, "complete", operation_id=operation,
                      registration=registration, withdrawal=None, access_revision=7)
    assert committed["status"] == "committed"
    loans = [binding.capture_plugin_material("general", uuid4().hex, None) for binding in (root_binding, child_binding)]
    for binding, loan in zip((root_binding, child_binding), loans, strict=True):
        assert read(binding).user_data == loan.user_data
        assert _maintenance(loan.user_data, plugin_id) == {
            "plugin_id": plugin_id, "plugin_name": approved["name"],
            "navigation_skill": {"status": "registered_reference_verify_before_use", "package_id": package},
        }
        assert not loan.skill_refs
        assert registration["registration_id"] not in loan.user_data and approved["purpose"] not in loan.user_data
        assert project["directories"][0]["grant_ref"] not in loan.user_data
        assert str(root_directory) not in loan.user_data
        assert project_material(loan.snapshot, binding.current_plugin_material(loan.loan)).user_data == loan.user_data
    assert all(read(binding).user_data is None for binding in (unrelated_binding, standalone_binding, delegated_binding))
    assert invoke(READ_EVENTS, **root_scope)["events"] == [] and invoke(READ_EVENTS, **child_scope)["events"] == []

    release = {"mutation_id": uuid4().hex, "project_id": pid, "plugin_id": plugin_id,
               "expected_revision": committed["committed_revision"]}
    retiring = phase("release", release, "begin")
    assert retiring["effect"] == "withdraw" and read(root_binding).user_data is None
    for binding, loan in zip((root_binding, child_binding), loans, strict=True):
        assert project_material(loan.snapshot, binding.current_plugin_material(loan.loan)).user_data is None
    operation = retiring["operation_id"]
    withdrawal = {"registration": registration, "operation_id": operation, "withdrawn_revision": 8}
    assert phase("release", release, "complete", operation_id=operation, registration=None, withdrawal=withdrawal,
                 access_revision=None)["status"] == "committed"
    for binding in (root_binding, child_binding):
        assert read(binding).user_data is None and binding.capture_plugin_material("general", uuid4().hex, None).loan is None


def test_project_material_does_not_overflow_a_full_generic_prompt_snapshot():
    scope = SimpleNamespace(project_id="fixture-project", conversation_id="fixture-conversation")
    context = SimpleNamespace(scope=scope)
    roles, generic_packages = (AgentRole.GENERAL,), []
    for i in range(4):
        source = PromptContributionSource(f"generic-{i}", "1", "a" * 64)
        records = tuple(PromptContribution(source, f"generic-{j:02}", PromptSlot.PROJECT_INSTRUCTIONS,
                         PromptMode.CONVERSATION, roles, "Optional generic context") for j in range(32))
        generic_packages.append(SimpleNamespace(prompt_materials=lambda records=records: records))
    host_source = PromptContributionSource("project-plugin:fixture:1", "1", "b" * 64)
    host_context = PromptContribution(host_source, "maintenance-context", PromptSlot.PROJECT_INSTRUCTIONS,
        PromptMode.CONVERSATION, roles, "Default maintenance context", scope.project_id, scope.conversation_id)
    rows = PluginConversationPort._conversation_prompt_rows(context, AgentRole.GENERAL, generic_packages, (None, host_context))
    assert len(rows) == 32
    assert len([row for row in rows if row["plugin_id"] == host_source.plugin_id]) == 1
    assert len([row for row in rows if row["plugin_id"].startswith("generic-")]) == 31
