from contextlib import contextmanager
from dataclasses import replace
import json
from pathlib import Path
from uuid import uuid4

import pytest
from pydantic import ValidationError

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError, storage
from core.conversation_framework.directory_grants import ProjectDirectoryAuthority
from core.conversation_framework.native_host import NATIVE_OPERATIONS
from core.conversation_framework.wire import COMMANDS, PREFIX, PROJECT_PLUGIN_NATIVE_COMMANDS


def uid():
    return uuid4().hex


def call(host, action, **payload):
    return host.dispatch(PREFIX + action, payload)


def create(host, title, parent=None):
    return call(host, "project.create", mutation_id=uid(), title=title, parent_project_id=parent)["project"]


def prepare(project, access, *, expected_plugin_id=None):
    return {"project_id": project["project_id"], "expected_revision": project["revision"], "mutation_id": uid(),
            "expected_plugin_id": expected_plugin_id, "directory_access": access}


class NativeManager:
    """The test host attests only one exact native action, never the admin role alone."""

    def __init__(self, root):
        self.root = root
        self.local_actor = self.actor = FrameworkActor("owner", "workspace", core_admin=True)
        self.approval = self.selected = None

    def authorized(self, actor, operation, request_sha):
        return actor is self.local_actor and self.approval == (operation, request_sha)

    @contextmanager
    def open(self, *, native=True):
        directory = ProjectDirectoryAuthority(self.root / "directories", native_select=lambda: self.selected)
        try:
            host = ConversationFramework(self.root / "framework", resolve_actor=lambda: self.actor, model_options=lambda: (),
                select_project_directory=directory.select, resolve_directory_selection=directory.resolve_selection,
                resolve_project_selections=directory.resolve_project_selections, create_internal_directory=directory.create_internal,
                forget_directory_grant=directory.forget, authorize_project_plugin_management=self.authorized if native else None)
            try:
                yield host
            finally:
                host.close()
        finally:
            directory.close()

    def invoke(self, host, action, payload):
        operation = "project.plugin." + action
        base = operation.removesuffix(".receipt")
        self.approval = (operation, storage.digest([base, payload]))
        try:
            if action == "view":
                return host.project_plugin_view(payload["project_id"])
            if action.endswith(".receipt"):
                return host.project_plugin_receipt(action.removesuffix(".receipt"), payload)
            return (host.prepare_project_plugin if action == "prepare" else host.release_project_plugin)(payload)
        finally:
            self.approval = None

    def view(self, host, project_id):
        return self.invoke(host, "view", {"project_id": project_id})

    def add_directory(self, host, project, folder, keep):
        self.selected = folder
        pick = call(host, "project.directory.select", project_id=project["project_id"], request_id=uid())
        return call(host, "project.directory.update", project_id=project["project_id"], mutation_id=uid(),
                    expected_revision=project["revision"], retain_grant_refs=keep,
                    directory_selection_refs=[pick["directory_selection_ref"]])["project"]


def test_draft_and_receipts_survive_restart_release_keeps_original_project_and_history(tmp_path):
    local = NativeManager(tmp_path)
    with local.open() as host:
        project = create(host, "Original")
        pid = project["project_id"]
        first = project["directories"][0]["grant_ref"]
        original_file = Path(project["directory_display_path"]) / "keep.txt"
        original_file.write_text("source bytes", encoding="utf-8")
        second = tmp_path / "selected"
        second.mkdir()
        project = local.add_directory(host, project, second, [first])
        second_ref = project["directories"][1]["grant_ref"]
        session = call(host, "session.create", mutation_id=uid(), title="Session", project_id=pid)["session"]
        sid = session["session"]["conversation_id"]
        host._history.append(sid, event_id=uid(), kind="message", payload={"text": "original"}, expected_sequence=0)
        history_path = host.root / "history" / sid / "events.jsonl"
        original_history = history_path.read_bytes()
        catalog = host.root / "directory.json"
        assert "project_plugin" not in json.loads(catalog.read_bytes())["projects"][pid]
        req = prepare(project, {first: "read", second_ref: "read_write"})
        assert local.invoke(host, "prepare.receipt", req) == {"status": "unknown"}
        prepared = local.invoke(host, "prepare", req)
        plugin_id = prepared["plugin_id"]
        assert len(plugin_id) == 32 and plugin_id != pid
        assert local.invoke(host, "prepare", req) == prepared
        assert local.view(host, pid) == {"project_id": pid, "revision": project["revision"] + 1,
            "binding": {"state": "prepared", "plugin_id": plugin_id, "directory_access": req["directory_access"],
                        "grants_complete": True}}
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            local.invoke(host, "prepare", {**req, "directory_access": {first: "read", second_ref: "read"}})

    with local.open() as host:
        assert local.invoke(host, "prepare.receipt", req) == prepared
        [listed] = call(host, "project.list")["projects"]
        assert "project_plugin" not in listed and listed["directories"] == project["directories"]
        renamed = call(host, "project.rename", project_id=pid, expected_revision=listed["revision"],
                       mutation_id=uid(), title="New name")["project"]
        assert local.view(host, pid)["binding"]["plugin_id"] == plugin_id
        release = {"mutation_id": uid(), "project_id": pid, "expected_revision": renamed["revision"], "plugin_id": plugin_id}
        with pytest.raises(FrameworkError, match="binding_conflict"):
            local.invoke(host, "release", {**release, "plugin_id": uid()})
        released = local.invoke(host, "release", release)
        assert local.invoke(host, "release", release) == released
        assert local.invoke(host, "prepare", req) == prepared
        assert local.view(host, pid) == {"project_id": pid, "revision": released["committed_revision"], "binding": None}
        assert "project_plugin" not in json.loads(catalog.read_bytes())["projects"][pid]
        assert call(host, "session.list")["sessions"] == [session]
        [live] = call(host, "project.list")["projects"]
        assert live["title"] == "New name" and live["directories"] == project["directories"]
        assert original_file.read_text(encoding="utf-8") == "source bytes" and history_path.read_bytes() == original_history
        assert set(host.attachment_scope(sid)[1].directory_grant_refs) == {first, second_ref}
        fresh = local.invoke(host, "prepare", prepare(live, {first: "read", second_ref: "read"}))
        assert fresh["plugin_id"] != plugin_id
        assert local.invoke(host, "release.receipt", release) == released
        assert local.invoke(host, "release", release) == released and local.view(host, pid)["binding"]["plugin_id"] == fresh["plugin_id"]


def test_exact_own_grants_and_no_inheritance_on_same_path_reselection(tmp_path):
    local = NativeManager(tmp_path)
    with local.open() as host:
        parent = create(host, "Source")
        pid = parent["project_id"]
        child = create(host, "Child", pid)
        other = create(host, "Other")
        parent = next(row for row in call(host, "project.list")["projects"] if row["project_id"] == pid)
        first = parent["directories"][0]["grant_ref"]
        for invalid in ({}, {first: "read", child["project_id"]: "read_write"}, {other["project_id"]: "read"}):
            with pytest.raises(FrameworkError, match="directory_mismatch"):
                local.invoke(host, "prepare", prepare(parent, invalid))
        with pytest.raises(FrameworkError, match="management_denied"):
            local.invoke(host, "prepare", prepare(child, {child["project_id"]: "read"}))
        logical = call(host, "session.create", mutation_id=uid(), title="Solo", project_id=None)["session"]["project_id"]
        with pytest.raises(FrameworkError, match="management_denied"):
            local.view(host, logical)
        req = prepare(parent, {first: "read_write"})
        with pytest.raises(FrameworkError, match="revision_conflict"):
            local.invoke(host, "prepare", {**req, "expected_revision": parent["revision"] - 1})
        prepared = local.invoke(host, "prepare", req)
        plugin_id = prepared["plugin_id"]
        reselected = local.add_directory(host, local.view(host, pid), Path(parent["directory_display_path"]), [])
        [replacement] = reselected["directories"]
        new_ref = replacement["grant_ref"]
        assert replacement["display_path"] == parent["directory_display_path"] and new_ref != first
        assert local.view(host, pid)["binding"] == {"plugin_id": plugin_id, "state": "prepared", "directory_access": {},
                                                   "grants_complete": False}
        with pytest.raises(FrameworkError, match="binding_conflict"):
            local.invoke(host, "prepare", prepare(reselected, {new_ref: "read"}))
        with pytest.raises(FrameworkError, match="directory_mismatch"):
            local.invoke(host, "prepare", prepare(reselected, {first: "read_write"}, expected_plugin_id=plugin_id))
        patched = local.invoke(host, "prepare", prepare(reselected, {new_ref: "read"}, expected_plugin_id=plugin_id))
        assert patched["plugin_id"] == plugin_id and local.view(host, pid)["binding"]["directory_access"] == {new_ref: "read"}
        other_session = call(host, "session.create", mutation_id=uid(), title="Other session", project_id=other["project_id"])["session"]
        assert host.attachment_scope(other_session["session"]["conversation_id"])[1].directory_grant_refs == (other["project_id"],)
        damaged = json.loads((host.root / "directory.json").read_bytes())
        damaged["projects"][pid]["project_plugin"]["directory_access"] = {other["project_id"]: "read_write"}
        with pytest.raises(ValidationError, match="invalid project plugin binding"):
            storage.Catalog.model_validate(damaged)
        empty = call(host, "project.directory.update", project_id=pid, mutation_id=uid(),
                     expected_revision=patched["committed_revision"], retain_grant_refs=[], directory_selection_refs=[])["project"]
        assert local.view(host, pid)["binding"] == {"plugin_id": plugin_id, "state": "prepared", "directory_access": {},
                                                   "grants_complete": False}
        with pytest.raises(FrameworkError, match="directory_mismatch"):
            local.invoke(host, "prepare", prepare(empty, {}, expected_plugin_id=plugin_id))
        removed = local.invoke(host, "release", {"project_id": pid, "plugin_id": plugin_id, "mutation_id": uid(),
                                                "expected_revision": empty["revision"]})
        with pytest.raises(FrameworkError, match="directory_mismatch"):
            local.invoke(host, "prepare", prepare({"project_id": pid, "revision": removed["committed_revision"]}, {}))


def test_no_dispatcher_conversion_or_management_by_admin_role_path_or_claimed_skill(tmp_path):
    local = NativeManager(tmp_path)
    with local.open(native=False) as host:
        project = create(host, "Source")
        pid = project["project_id"]
        req = prepare(project, {pid: "read"})
        with pytest.raises(FrameworkError, match="management_denied"):
            local.invoke(host, "prepare", req)
    with local.open() as host:
        for action in ("view", "prepare", "release", "publish", "convert"):
            command = PREFIX + "project.plugin." + action
            assert command not in COMMANDS
            if command in NATIVE_OPERATIONS:
                assert command in PROJECT_PLUGIN_NATIVE_COMMANDS
            with pytest.raises(FrameworkError, match="operation_unsupported"):
                host.dispatch(command, req)
        with pytest.raises(FrameworkError, match="management_denied"):
            host.prepare_project_plugin(req)
        local.approval = ("project.plugin.prepare", storage.digest(["project.plugin.prepare", req]))
        with pytest.raises(FrameworkError, match="management_denied"):
            host.prepare_project_plugin({**req, "directory_access": {pid: "read_write"}})
        for actor in (replace(local.local_actor, subject_id="remote"), replace(local.local_actor, core_admin=False)):
            local.actor = actor
            with pytest.raises(FrameworkError, match="management_denied"):
                local.invoke(host, "prepare", req)
        local.actor = local.local_actor
        for invalid in ({**req, "registered": True}, {**req, "skill_pin": "a" * 64},
                        {**req, "directory_access": {str(tmp_path): "read"}}, {**req, "directory_access": {pid: "execute"}}):
            with pytest.raises(FrameworkError, match="request_invalid"):
                local.invoke(host, "prepare", invalid)
        assert local.view(host, pid) == {"project_id": pid, "revision": project["revision"], "binding": None}


@pytest.mark.parametrize("persisted", [False, True])
def test_uncertain_prepare_recovers_from_atomic_catalog_without_replaying(tmp_path, monkeypatch, persisted):
    local = NativeManager(tmp_path)
    with local.open() as host:
        project = create(host, "Original")
        pid = project["project_id"]
        req = prepare(project, {pid: "read"})
        write = storage._atomic_write_bytes
        def lose_ack(path, data, **kwargs):
            if persisted:
                write(path, data, **kwargs)
            raise OSError("synthetic catalog acknowledgement loss")
        with monkeypatch.context() as patch:
            patch.setattr(storage, "_atomic_write_bytes", lose_ack)
            with pytest.raises(FrameworkError, match="storage_result_unknown"):
                local.invoke(host, "prepare", req)
            with pytest.raises(FrameworkError, match="storage_result_unknown"):
                local.invoke(host, "prepare.receipt", req)
    with local.open() as host:
        before = (host.root / "directory.json").read_bytes()
        receipt = local.invoke(host, "prepare.receipt", req)
        assert receipt["status"] == ("committed" if persisted else "unknown")
        view = local.view(host, pid)
        assert view["revision"] == project["revision"] + int(persisted)
        if persisted:
            assert receipt["plugin_id"] == view["binding"]["plugin_id"] and view["binding"]["state"] == "prepared"
        else:
            assert view["binding"] is None
        assert (host.root / "directory.json").read_bytes() == before
