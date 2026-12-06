from copy import deepcopy
from pathlib import Path

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.owner import project_plugin_management_identity
from core.conversation_framework.storage import ProjectPluginNoEffect, ProjectPluginRegistration, ProjectPluginWithdrawal, digest
from core.conversation_framework.wire import PREFIX
from core.shared.sequence_skill_wire import SkillMaterialPin
from tests.conversation_framework.test_project_plugin_binding import NativeManager, call, create, prepare, uid


class SkillOwner:
    """Test double for a separate durable owner, never installed in the production dispatcher."""

    def __init__(self):
        self.head = None
        self.operations = {}
        self.access = 7
        self.reply = lambda result: result
        self.publish_count = self.withdraw_count = 0

    def publish(self, *, actor, project_id, plugin_id, name, purpose, directory_access, operation_id, previous,
                assert_current):
        if operation_id not in self.operations:
            assert_current()
            assert previous == self.head
            self.publish_count += 1
            skill = SkillMaterialPin(package_id="user.tools.imported_agent_skill.s_yichen_project_" + plugin_id,
                                     version=digest(["tree", purpose]), content_pin=digest(["accepted", purpose]))
            self.head = self.operations[operation_id] = ProjectPluginRegistration(skill=skill,
                registration_id="toolreg_" + uid(), registration_revision=self.publish_count, operation_id=operation_id)
        return self.reply(self.operations[operation_id])

    def current(self, *, actor, registration):
        return self.access if registration == self.head else None

    def withdraw(self, *, actor, registration, operation_id, assert_current):
        if operation_id not in self.operations:
            assert_current()
            assert self.head == registration
            self.withdraw_count += 1
            self.head = None
            self.operations[operation_id] = ProjectPluginWithdrawal(registration=registration,
                withdrawn_revision=registration.registration_revision + 1, operation_id=operation_id)
        return self.reply(self.operations[operation_id])


def attach(host, manager, owner):
    host._project_plugin_lifecycle.skill_owner = owner
    host._project_plugin_lifecycle.local_projection = lambda actor: actor is manager.local_actor


def invoke(manager, host, action, data):
    operation = PREFIX + "project.plugin." + action
    previous = manager.approval
    manager.approval = project_plugin_management_identity(operation, data)
    try:
        return host.dispatch_project_plugin(operation, data)
    finally:
        manager.approval = previous


def lookup(manager, host, action, data):
    return invoke(manager, host, "receipt", {"operation": action, "request": data})


def convert_request(project):
    return {"project_id": project["project_id"], "mutation_id": uid(), "expected_revision": project["revision"],
            "directory_access": {item["grant_ref"]: "read" for item in project["directories"]},
            "purpose": "Find the project's reference material."}


def mutation(project, view):
    return {"project_id": project["project_id"], "mutation_id": uid(), "expected_revision": view["revision"],
            "plugin_id": view["binding"]["plugin_id"]}


def test_prepared_metadata_only_preserves_mixed_access_without_skill_owner(tmp_path):
    manager = NativeManager(tmp_path)
    with manager.open() as host:
        project = create(host, "Original")
        pid = project["project_id"]
        first = project["directories"][0]["grant_ref"]
        access = {first: "read_write"}
        prepared = manager.invoke(host, "prepare", prepare(project, access))
        second = tmp_path / "selected"
        second.mkdir()
        project = manager.add_directory(host, {**project, "revision": prepared["committed_revision"]}, second, [first])
        view = manager.view(host, pid)
        assert not view["binding"]["grants_complete"] and len(project["directories"]) == 2
        req = {**mutation(project, view), "name": "Plugin draft", "purpose": "New purpose", "mode": "metadata_only"}
        receipt = invoke(manager, host, "update", req)
        assert lookup(manager, host, "update", req) == receipt
        updated = manager.view(host, pid)
        assert updated["binding"] == {**view["binding"], "name": "Plugin draft", "purpose": "New purpose", "directory_access": access}
        assert call(host, "project.list")["projects"][0]["directories"] == project["directories"]


def test_reuse_root_and_original_session_until_explicit_delete_never_remove_project_files(tmp_path):
    manager, owner = NativeManager(tmp_path), SkillOwner()
    with manager.open() as host:
        attach(host, manager, owner)
        root = create(host, "Original")
        child = create(host, "Nested", root["project_id"])
        [root] = [item for item in call(host, "project.list")["projects"] if item["parent_project_id"] is None]
        folders = [Path(item["directory_display_path"]) for item in (root, child)]
        for directory in folders:
            (directory / "keep").write_bytes(b"physical project data")
        session = call(host, "session.create", mutation_id=uid(), title="Maintenance", project_id=root["project_id"])["session"]
        sid = session["session"]["conversation_id"]
        host._history.append(sid, event_id=uid(), kind="message", payload={"text": "original"}, expected_sequence=0)
        history = host.root / "history" / sid / "events.jsonl"
        original_history = history.read_bytes()
        req = convert_request(root)
        first = invoke(manager, host, "convert", req)
        pid = req["project_id"]
        view = manager.view(host, pid)
        assert first["committed_revision"] == view["revision"] and first["plugin_id"] == view["binding"]["plugin_id"]
        assert view["binding"]["name"] == "Original" and view["binding"]["skill"] == owner.head.skill.model_dump(mode="json")
        assert view["binding"]["state"] == "active" and view["binding"]["skill_current"]
        assert invoke(manager, host, "convert", req) == lookup(manager, host, "convert", req) == first
        assert owner.publish_count == 1
        listed = next(item for item in call(host, "project.list")["projects"] if item["project_id"] == pid)
        assert listed["capabilities"]["manage_project_plugin"] and not listed["capabilities"]["delete"]
        assert listed["project_plugin"]["name"] == listed["title"]
        with pytest.raises(FrameworkError, match="project_plugin_management_denied"):
            call(host, "project.delete", project_id=pid, mutation_id=uid(), expected_revision=view["revision"],
                 confirm_internal_only=True)
        access = {ref: "read_write" for ref in req["directory_access"]}
        update = {**mutation(root, view), "name": "Plugin", "purpose": req["purpose"], "directory_access": access}
        invoke(manager, host, "update", update)
        assert owner.publish_count == 1 and owner.withdraw_count == 0
        view = manager.view(host, pid)
        assert view["binding"]["name"] == "Plugin" and view["binding"]["directory_access"] == access
        assert next(item for item in call(host, "project.list")["projects"] if item["project_id"] == pid)["title"] == "Original"
        with pytest.raises(FrameworkError, match="binding_conflict"):
            invoke(manager, host, "update", {**mutation(root, view), "purpose": "New instructions", "mode": "metadata_only"})
        invoke(manager, host, "update", {**mutation(root, view), "name": "Plugin", "purpose": "New instructions",
                                         "directory_access": access})
        assert owner.publish_count == 2 and owner.head.registration_revision == 2
        view = manager.view(host, pid)
        with pytest.raises(FrameworkError, match="binding_conflict"):
            manager.invoke(host, "prepare", prepare(view, access, expected_plugin_id=view["binding"]["plugin_id"]))
        release = mutation(root, view)
        released = invoke(manager, host, "release", release)
        assert owner.withdraw_count == 1 and owner.head is None
        assert manager.view(host, pid)["binding"] is None
        assert call(host, "session.list")["sessions"] == [session] and history.read_bytes() == original_history

    with manager.open() as host:
        attach(host, manager, owner)
        assert lookup(manager, host, "release", release) == released
        second = invoke(manager, host, "convert", {**req, "mutation_id": uid(), "name": "Second installation",
                                                   "expected_revision": released["committed_revision"]})
        assert second["plugin_id"] != first["plugin_id"]
        view = manager.view(host, pid)
        remove = {**mutation(root, view), "confirm_internal_only": True}
        with pytest.raises(FrameworkError, match="request_invalid"):
            invoke(manager, host, "delete", {**remove, "confirm_internal_only": 1})
        with pytest.raises(FrameworkError, match="binding_conflict"):
            invoke(manager, host, "delete", {**remove, "plugin_id": first["plugin_id"]})
        deleted = invoke(manager, host, "delete", remove)
        assert invoke(manager, host, "delete", remove) == lookup(manager, host, "delete", remove) == deleted
        assert owner.withdraw_count == 2 and owner.head is None
        assert call(host, "project.list")["projects"] == call(host, "session.list")["sessions"] == []
        assert not history.exists()
        assert all((directory / "keep").read_bytes() == b"physical project data" for directory in folders)


def test_no_owner_or_forged_registration_cannot_publish_and_read_only_queries_never_mutate(tmp_path):
    manager, owner = NativeManager(tmp_path), SkillOwner()
    with manager.open() as host:
        attach(host, manager, None)
        root = create(host, "Source")
        child = create(host, "Child", root["project_id"])
        [root] = [item for item in call(host, "project.list")["projects"] if item["parent_project_id"] is None]
        req = convert_request(root)
        catalog = host.root / "directory.json"
        before = catalog.read_bytes()
        assert not root["capabilities"].get("manage_project_plugin", False)
        with pytest.raises(FrameworkError, match="skill_unavailable"):
            invoke(manager, host, "convert", req)
        assert catalog.read_bytes() == before
        attach(host, manager, owner)
        for claim in ("skill", "registered", "skill_access_revision", "registration_id"):
            with pytest.raises(FrameworkError, match="request_invalid"):
                invoke(manager, host, "convert", {**req, claim: "trusted"})
        with pytest.raises(FrameworkError, match="directory_mismatch"):
            invoke(manager, host, "convert", {**req, "directory_access": {child["project_id"]: "read"}})
        with pytest.raises(FrameworkError, match="management_denied"):
            invoke(manager, host, "convert", convert_request(child))
        assert catalog.read_bytes() == before and owner.publish_count == 0
        owner.reply = lambda _: {"registered": True, "state": "active"}
        with pytest.raises(FrameworkError, match="skill_conflict"):
            invoke(manager, host, "convert", req)
        pending = catalog.read_bytes()
        assert lookup(manager, host, "convert", req) == {"status": "pending"}
        assert manager.view(host, req["project_id"])["binding"] is None
        assert catalog.read_bytes() == pending and owner.publish_count == 1
        with pytest.raises(FrameworkError, match="operation_pending"):
            invoke(manager, host, "convert", {**req, "mutation_id": uid()})
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            invoke(manager, host, "convert", {**req, "purpose": "different"})
        owner.reply = lambda result: result
        owner.access = True  # A boolean or global availability signal is not a per-Skill use revision.
        invoke(manager, host, "convert", req)
        view = manager.view(host, req["project_id"])
        assert view["binding"]["state"] == "prepared" and not view["binding"]["skill_current"]
        with pytest.raises(FrameworkError, match="binding_conflict"):
            invoke(manager, host, "update", {**mutation(root, view), "purpose": "Metadata only", "mode": "metadata_only"})
        assert owner.publish_count == 1
        owner.access = 9
        invoke(manager, host, "update", {**mutation(root, view), "purpose": req["purpose"],
                                       "directory_access": req["directory_access"]})
        assert manager.view(host, req["project_id"])["binding"]["skill_current"]
        owner.access = 10
        assert not manager.view(host, req["project_id"])["binding"]["skill_current"]


@pytest.mark.parametrize("action", ["release", "delete"])
def test_lost_withdraw_ack_keeps_project_until_durable_original_receipt_is_reconciled(tmp_path, action):
    manager, owner = NativeManager(tmp_path), SkillOwner()
    with manager.open() as host:
        attach(host, manager, owner)
        root = create(host, "Keep")
        req = convert_request(root)
        invoke(manager, host, "convert", req)
        project_id = root["project_id"]
        args = mutation(root, manager.view(host, project_id))
        if action == "delete":
            args["confirm_internal_only"] = True
        owner.reply = lambda _: (_ for _ in ()).throw(OSError("lost original acknowledgement"))
        with pytest.raises(FrameworkError, match="skill_unavailable"):
            invoke(manager, host, action, args)
        assert owner.withdraw_count == 1
    with manager.open() as host:
        attach(host, manager, owner)
        host.recover_cleanup()
        assert project_id in host._catalog.state.projects
        assert lookup(manager, host, action, args) == {"status": "pending"}
        assert manager.view(host, project_id)["pending"] == {"operation": action, "request": args}
        owner.reply = lambda result: result
        resolved = invoke(manager, host, action, deepcopy(args))
        assert lookup(manager, host, action, args) == resolved and owner.withdraw_count == 1
        assert (project_id in host._catalog.state.projects) == (action == "release")
        assert Path(root["directory_display_path"]).is_dir()


@pytest.mark.parametrize("action", ["convert", "delete"])
def test_terminal_no_effect_from_original_owner_unblocks_existing_project_and_sessions(tmp_path, monkeypatch, action):
    manager, owner = NativeManager(tmp_path), SkillOwner()
    with manager.open() as host:
        attach(host, manager, owner)
        root = create(host, "Original")
        child = create(host, "Child", root["project_id"])
        session = call(host, "session.create", mutation_id=uid(), title="Nested", project_id=child["project_id"])["session"]
        [root] = [item for item in call(host, "project.list")["projects"] if item["parent_project_id"] is None]
        req = convert_request(root)
        staged = []
        if action == "delete":
            invoke(manager, host, "convert", req)
            req = {**mutation(root, manager.view(host, root["project_id"])), "confirm_internal_only": True}
        previous = owner.head

        def refuse(**kwargs):
            staged.append(kwargs["operation_id"])
            if action == "convert":
                call(host, "project.rename", project_id=root["project_id"], mutation_id=uid(),
                     expected_revision=root["revision"], title="Retitled during generation")
                with pytest.raises(FrameworkError, match="revision_conflict"):
                    kwargs["assert_current"]()
            else:
                [pending] = call(host, "project.list")["projects"]
                assert pending["project_plugin_pending"] and not pending["directories"]
                assert not call(host, "session.list")["sessions"]
            return ProjectPluginNoEffect(previous=previous, operation_id=kwargs["operation_id"])

        monkeypatch.setattr(owner, "withdraw" if action == "delete" else "publish", refuse)
        for _ in range(2):
            with pytest.raises(FrameworkError, match="skill_not_applied"):
                invoke(manager, host, action, req)
        assert len(staged) == 1 and lookup(manager, host, action, req) == {"status": "rejected"}
        assert owner.head == previous and owner.withdraw_count == 0
        assert "pending" not in manager.view(host, root["project_id"])
        assert {row["project_id"] for row in call(host, "project.list")["projects"]} == {root["project_id"], child["project_id"]}
        [restored] = call(host, "session.list")["sessions"]
        assert restored["session"] == session["session"] and restored["state"] == "open" and restored["capabilities"]["send"]
