import os
from pathlib import Path
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from tests.conversation_framework.test_project_plugin_native_phases import PREFIX, frame
from tests.yichen_llm_workbench.test_conversation_engineering import native


def test_official_creation_projects_once_and_resumes_original_publication(native, tmp_path):
    host, gateway, invoke, _ = native
    selections = {}
    for folder, mode in (("first", "read"), ("second", "read_write")):
        gateway.selected = tmp_path / folder
        gateway.selected.mkdir()
        pick = invoke(PREFIX + "directory.select", request_id=uuid4().hex)
        selections[pick["directory_selection_ref"]] = mode
    request = dict(mutation_id=uuid4().hex, title="Official", purpose="Index material", directory_selections=selections)
    draft = frame(host, "plugin.create", request)
    assert frame(host, "plugin.create", request) == draft
    with pytest.raises(FrameworkError, match="mutation_conflict"):
        frame(host, "plugin.create", {**request, "title": "Changed"})
    [root] = frame(host, "list", {}, project_plugin_coordinator=True)["projects"]
    assert root["project_plugin"] == {"state": "prepared", "name": "Official", "plugin_id": draft["plugin_id"]}
    assert not host._catalog.state.sessions
    assert not host._catalog.state.directory_cleanup_refs
    assert sorted(draft["directory_access"].values()) == ["read", "read_write"]
    assert set(draft["directory_access"]) == {g["grant_ref"] for g in root["directories"]}
    assert frame(host, "plugin.view", {"project_id": draft["project_id"]})["binding"]["purpose"] == request["purpose"]
    update = dict(project_id=draft["project_id"], expected_revision=draft["revision"], name=request["title"],
        purpose=request["purpose"], plugin_id=draft["plugin_id"], mutation_id=draft["publish_mutation_id"],
        directory_access=draft["directory_access"])
    begin = frame(host, "plugin.update", update, project_plugin_phase={"kind": "begin"})
    assert begin["effect"] == "publish" and begin["fresh"] and begin["plugin_id"] == draft["plugin_id"]
    assert frame(host, "plugin.create", request) == draft
    assert not frame(host, "plugin.update", update, project_plugin_phase={"kind": "begin"})["fresh"]
    assert frame(host, "plugin.receipt", {"operation": "update", "request": update}) == {"status": "pending"}


def test_creation_rejects_control_and_invalid_picks_without_allocating_root(native):
    host, _, _, _ = native
    request = dict(mutation_id=uuid4().hex, title="No root", purpose="Test", directory_selections={uuid4().hex: "read"})
    with pytest.raises(FrameworkError, match="native_operation_denied"):
        with host.invocation(dict(owner_person_id="local-person", subject_id="native-engineering-test", workspace_id="workspace",
            identity_epoch="fixture", operation=PREFIX + "plugin.create", payload=request), _control_only=True):
            pytest.fail("control-only invocation admitted")
    with pytest.raises(FrameworkError, match="directory_selection_expired"):
        frame(host, "plugin.create", request)
    assert not host._catalog.state.projects
    assert not host._catalog.state.directory_cleanup_refs


@pytest.mark.parametrize("reason", ["directory_selection_stale", "project_directory_capacity_invalid"])
def test_creation_folder_preflight_writes_nothing_and_allows_corrected_request(native, tmp_path, reason):
    host, gateway, invoke, _ = native
    folders = [tmp_path / "keep"]
    if reason == "directory_selection_stale":
        folders.append(tmp_path / "removed")
    else:
        # Escaped paths exceed the aggregate page limit, not a filesystem component limit.
        base = Path("\\\\?\\" + str(tmp_path)) if os.name == "nt" else tmp_path
        parent = base / ("\u957f" * 65) / ("\u8def" * 65)
        folders.extend(parent / ("\u5f84" * 65 + str(i)) for i in range(15))
    selections = {}
    for folder in folders:
        folder.mkdir(parents=True)
        gateway.selected = folder
        pick = invoke(PREFIX + "directory.select", request_id=uuid4().hex)
        selections[pick["directory_selection_ref"]] = "read"
    if reason == "directory_selection_stale":
        folders[-1].rmdir()

    state = host._catalog.state
    grants = host.directory_authority.root / "grants"
    before = set(grants.iterdir())
    request = dict(mutation_id=uuid4().hex, title="Recoverable", purpose="Test", directory_selections=selections)
    with pytest.raises(FrameworkError, match=f"^conversation\\.framework\\.{reason}$"):
        frame(host, "plugin.create", request)
    assert host._catalog.state is state
    assert set(grants.iterdir()) == before

    corrected = dict(request, mutation_id=uuid4().hex, directory_selections={next(iter(selections)): "read"})
    draft = frame(host, "plugin.create", corrected)
    assert set(host._catalog.state.projects) == {draft["project_id"]}
    assert not host._catalog.state.directory_cleanup_refs
