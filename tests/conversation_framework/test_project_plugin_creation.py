import os
from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.storage import digest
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
    [creation] = [m for m in host._catalog.state.mutations.values() if m.operation == "project.plugin.create"]
    assert creation.request_sha256 == digest(["project.plugin.create", request])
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


@pytest.mark.parametrize("existing", [False, True], ids=["empty", "existing-files"])
def test_blank_creation_preserves_the_chosen_root_and_has_no_skill_or_author_pages(native, tmp_path, monkeypatch, existing):
    host, gateway, invoke, _ = native
    root = tmp_path / "original-root"
    root.mkdir()
    if existing:
        (root / "README.md").write_bytes(b"Original, not a generated guide.\r\n")
        (root / "notes").mkdir()
        (root / "notes" / "draft.bin").write_bytes(b"\x00\x81\xff")

    def snapshot():
        return {path.relative_to(root): (path.stat().st_mtime_ns, path.read_bytes() if path.is_file() else None)
                for path in (root, *root.rglob("*"))}

    def unexpected(*_args, **_kwargs):
        pytest.fail("blank creation must not capture sources, run navigation generation or consult Sequence")

    monkeypatch.setattr(host._project_plugin_lifecycle, "_capture", unexpected)
    monkeypatch.setattr(host._project_plugin_lifecycle, "skill_owner",
                        SimpleNamespace(publish=unexpected, current=unexpected, withdraw=unexpected))
    before = snapshot()
    gateway.selected = root
    pick = invoke(PREFIX + "directory.select", request_id=uuid4().hex)
    access = "read_write" if existing else "read"
    request = dict(mutation_id=uuid4().hex, title="Blank project", purpose="Keep project materials in place",
                   directory_selections={pick["directory_selection_ref"]: access})
    saved = frame(host, "plugin.create", request)
    assert frame(host, "plugin.create", request) == saved
    [row] = frame(host, "list", {}, project_plugin_coordinator=True)["projects"]
    assert row["project_id"] == saved["project_id"]
    assert row["directory_display_path"] == pick["display_path"]
    assert row["directories"] == [{"grant_ref": next(iter(saved["directory_access"])), "display_path": pick["display_path"]}]
    assert list(saved["directory_access"].values()) == [access]

    view = frame(host, "plugin.view", {"project_id": saved["project_id"]})
    assert view["binding"]["state"] == "prepared"
    assert not (view["binding"].keys() & {"skill", "skill_current", "archive_skills", "archive_draft_present"})
    assert "pending" not in view and "skill_change_pending" not in view

    def current(action, payload, *, timeout):
        assert action == "project.pages.current" and payload == {} and timeout > 0
        return {"current": True}

    monkeypatch.setattr(host, "_native_request", current)
    pages = frame(host, "plugin.pages.list", {"project_id": saved["project_id"], "plugin_id": saved["plugin_id"],
                                            "expected_revision": saved["revision"]})
    assert pages["pages"] == [] and not (host.root / "project-pages").exists()
    assert [action for action, _ in gateway.requests] == ["directory.select"]
    assert not host._catalog.state.sessions and not host._catalog.state.directory_cleanup_refs
    assert snapshot() == before


def test_creation_binds_explicit_root_order_independently_of_json_map_order(native, tmp_path):
    host, gateway, invoke, _ = native
    selections = {}
    paths = []
    for name, mode in (("primary", "read_write"), ("additional", "read")):
        gateway.selected = tmp_path / name
        gateway.selected.mkdir()
        pick = invoke(PREFIX + "directory.select", request_id=uuid4().hex)
        selections[pick["directory_selection_ref"]] = mode
        paths.append(pick["display_path"])
    [primary, additional] = selections
    request = dict(mutation_id=uuid4().hex, title="Ordered", purpose="First pick is the root",
                   directory_selections=dict(reversed(tuple(selections.items()))), directory_order=[primary, additional])
    before = host._catalog.state
    for order in ([primary], [primary, primary], [primary, uuid4().hex]):
        with pytest.raises(FrameworkError, match="request_invalid"):
            frame(host, "plugin.create", {**request, "directory_order": order})
    assert host._catalog.state is before

    saved = frame(host, "plugin.create", request)
    [row] = frame(host, "list", {}, project_plugin_coordinator=True)["projects"]
    assert row["directory_display_path"] == paths[0]
    assert [item["display_path"] for item in row["directories"]] == paths
    assert [saved["directory_access"][item["grant_ref"]] for item in row["directories"]] == ["read_write", "read"]
    assert frame(host, "plugin.create", {**request, "directory_selections": selections}) == saved
    with pytest.raises(FrameworkError, match="mutation_conflict"):
        frame(host, "plugin.create", {**request, "directory_order": [additional, primary]})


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
