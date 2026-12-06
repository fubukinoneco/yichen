from contextlib import contextmanager
from dataclasses import replace
from hashlib import sha256
import os
from threading import RLock
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError, engineering_files
from core.conversation_framework.project_plugin_files import (
    ProjectPluginFiles, ProjectSkillFileAdmission, file_request_digest,
)
from core.conversation_framework.owner import project_plugin_management_identity
from core.conversation_framework.storage import digest
from core.conversation_framework.wire import PREFIX
from tests.conversation_framework.test_project_plugin_lifecycle import SkillOwner
from tests.yichen_llm_workbench.test_conversation_engineering import native


def uid():
    return uuid4().hex


class _Issuer:
    """The missing external owner is simulated here, never installed on the regular host."""

    def __init__(self, host, project, plugin_id):
        self.project, self.plugin_id = project, plugin_id
        self.actor = host._bound_actor("native-engineering-test", "workspace")
        self.skill = project.project_plugin.registration.skill
        self.grant_revision = project.project_plugin.skill_access_revision
        self.link = self.call = None
        self.lock = RLock()
        self.files = ProjectPluginFiles(host, hold_admission=self.hold, hold_create=self.hold_create)

    @contextmanager
    def hold_create(self, receipt, ref, relative, content):
        with self.hold() as current:
            if current() is not receipt:
                raise FrameworkError("project_plugin_file_denied")
            yield

    @contextmanager
    def hold(self):
        with self.lock:
            def current():
                call = self.call
                if (call is not None and self.link == (call.project_id, call.plugin_id, call.skill)
                        and self.grant_revision == call.skill_access_revision):
                    return call
                return None
            yield current

    def enable(self):
        self.link = self.project.project_id, self.plugin_id, self.skill

    def admit(self, action, ref, relative, detail):
        self.call = ProjectSkillFileAdmission(self.actor, self.project.project_id, self.project.revision,
            self.plugin_id, self.skill, self.grant_revision, file_request_digest(action, ref, relative, detail))
        return self.call

    def read(self, ref, relative):
        return self.files.read_text(self.admit("read", ref, relative, 0), ref, relative)

    def create(self, ref, relative, content):
        call = self.admit("create", ref, relative, sha256(content.encode()).hexdigest())
        return self.files.create_text(call, ref, relative, content)


@pytest.fixture
def linked(native, tmp_path, monkeypatch):
    host, gateway, invoke, session = native
    writable = tmp_path / "project"
    readonly = writable / "reference"
    readonly.mkdir(parents=True)
    (readonly / "notes.txt").write_bytes(b"source")
    scope, _ = session(writable)
    pid = scope["project_id"]
    [row] = invoke("conversation.framework.project.list")["projects"]
    first = row["directories"][0]["grant_ref"]
    gateway.selected = readonly
    pick = invoke("conversation.framework.project.directory.select", project_id=pid, request_id=uid())
    row = invoke("conversation.framework.project.directory.update", project_id=pid, mutation_id=uid(),
                 expected_revision=row["revision"], retain_grant_refs=[first],
                 directory_selection_refs=[pick["directory_selection_ref"]])["project"]
    second = row["directories"][1]["grant_ref"]
    req = {"project_id": pid, "mutation_id": uid(), "expected_revision": row["revision"],
           "purpose": "Read the reference and create new material.", "directory_access": {first: "read_write", second: "read"}}
    operation = PREFIX + "project.plugin.convert"
    with host.invocation({"owner_person_id": "local-person", "subject_id": "native-engineering-test",
            "workspace_id": "workspace", "identity_epoch": "fixture", "operation": "conversation.framework.project.list",
            "payload": {}}):
        actor = host._actor()
        monkeypatch.setattr(host._project_plugin_lifecycle, "skill_owner", SkillOwner())
        monkeypatch.setattr(host, "_authorize_project_plugin_management", lambda current, action, request_sha:
            current is actor and (action, request_sha) == project_plugin_management_identity(operation, req))
        activated = host.dispatch_project_plugin(operation, req)
    issuer = _Issuer(host, host._catalog.state.projects[pid], activated["plugin_id"])
    return issuer, first, second, writable, readonly


def test_only_an_explicit_enabled_exact_skill_call_can_use_project_files(linked):
    issuer, rw, ro, writable, readonly = linked
    with pytest.raises(FrameworkError, match="file_denied"):
        issuer.files.read_text(issuer.project.project_plugin, ro, "notes.txt")
    with pytest.raises(FrameworkError, match="file_denied"):
        issuer.read(ro, "notes.txt")
    issuer.enable()
    reads = ProjectPluginFiles(issuer.files._host, hold_admission=issuer.hold)
    with pytest.raises(FrameworkError, match="file_denied"):
        reads.create_text(issuer.admit("create", rw, "never.txt", sha256(b"x").hexdigest()), rw, "never.txt", "x")
    assert not (writable / "never.txt").exists()
    call = issuer.admit("read", ro, "notes.txt", 0)
    for receipt, ref, path, offset in ((replace(call), ro, "notes.txt", 0), (call, rw, "notes.txt", 0),
                                        (call, ro, "other.txt", 0), (call, ro, "notes.txt", 1)):
        with pytest.raises(FrameworkError, match="file_denied"):
            issuer.files.read_text(receipt, ref, path, offset=offset)
    with pytest.raises(FrameworkError, match="file_denied"):
        issuer.files.create_text(call, ro, "notes.txt", "not allowed")
    assert issuer.files.read_text(call, ro, "notes.txt")["content"] == "source"
    listing = issuer.admit("list", ro, ".", digest([0, 60]))
    assert issuer.files.list_directory(listing, ro)["entries"][0]["name"] == "notes.txt"
    with pytest.raises(FrameworkError, match="file_denied"):
        issuer.files.list_directory(listing, ro, limit=1)
    with pytest.raises(FrameworkError, match="file_denied"):
        issuer.create(ro, "new.txt", "must not write")
    assert not (readonly / "new.txt").exists()
    created = issuer.create(rw, "new.txt", "own output")
    assert created["created"] and issuer.read(rw, "new.txt")["content"] == "own output"
    with pytest.raises(FrameworkError, match="revision_conflict"):
        issuer.create(rw, "new.txt", "never overwrite")
    assert (writable / "new.txt").read_bytes() == b"own output"
    with pytest.raises(FrameworkError, match="file_denied"):
        issuer.read(uid(), "notes.txt")


def test_nested_grant_protected_paths_links_and_replaced_root_do_not_expand_access(linked, tmp_path):
    issuer, rw, ro, writable, readonly = linked
    issuer.enable()
    for relative in ("../outside.txt", str(tmp_path / "outside.txt"), ".git/config", "x.txt:stream",
                     "reference/from-broader-root.txt"):
        with pytest.raises(FrameworkError):
            issuer.create(rw, relative, "forbidden")
    assert not (readonly / "from-broader-root.txt").exists()
    outside = tmp_path / "outside.txt"
    outside.write_bytes(b"outside")
    os.link(outside, writable / "alias.txt")
    with pytest.raises(FrameworkError):
        issuer.read(rw, "alias.txt")
    with pytest.raises(FrameworkError):
        issuer.create(rw, "alias.txt", "changed")
    assert outside.read_bytes() == b"outside"
    readonly.rename(writable / "previous")
    readonly.mkdir()
    (readonly / "notes.txt").write_bytes(b"impostor")
    with pytest.raises(FrameworkError, match="path_changed"):
        issuer.read(ro, "notes.txt")


def test_revoke_at_read_return_and_create_publication_withdraws_the_effect(linked, monkeypatch):
    issuer, rw, ro, writable, _ = linked
    issuer.enable()
    read = engineering_files.ProjectFiles.read_text
    def after_read(files, args):
        value = read(files, args)
        issuer.grant_revision += 1
        return value
    with monkeypatch.context() as patch:
        patch.setattr(engineering_files.ProjectFiles, "read_text", after_read)
        with pytest.raises(FrameworkError, match="file_denied"):
            issuer.read(ro, "notes.txt")
    write = engineering_files._write_bytes
    def after_staging(handle, data):
        write(handle, data)
        issuer.link = None
    monkeypatch.setattr(engineering_files, "_write_bytes", after_staging)
    with pytest.raises(FrameworkError, match="file_denied"):
        issuer.create(rw, "withheld.txt", "withdrawn before publication")
    assert list(writable.iterdir()) == [writable / "reference"]


def test_private_issuer_cannot_expand_a_prepared_stale_or_pending_catalog_binding(linked):
    issuer, _, ro, _, _ = linked
    issuer.enable()
    host, original = issuer.files._host, issuer.project
    binding = original.project_plugin
    for changes in ({"project_plugin": binding.model_copy(update={"state": "prepared", "skill_access_revision": None})},
                    {"project_plugin_pending": "a" * 64},
                    {"project_plugin": binding.model_copy(update={"skill_access_revision": issuer.grant_revision + 1})},
                    {"project_plugin": binding.model_copy(update={"registration": binding.registration.model_copy(update={
                        "skill": issuer.skill.model_copy(update={"version": "e" * 64})})})}):
        host._catalog.state.projects[original.project_id] = original.model_copy(update=changes)
        try:
            with pytest.raises(FrameworkError, match="file_denied"):
                issuer.read(ro, "notes.txt")
        finally:
            host._catalog.state.projects[original.project_id] = original
