from dataclasses import replace
from pathlib import Path
from uuid import uuid4

import pytest
from pydantic import ValidationError

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.directory_grants import ProjectDirectoryAuthority
from core.conversation_framework.storage import Catalog


def uid():
    return uuid4().hex


@pytest.fixture
def host(tmp_path):
    actor = [FrameworkActor("owner", "workspace", core_admin=True)]
    guest = FrameworkActor("guest", "workspace", features=frozenset({
        "project.read", "project.manage", "project.create_session", "session.read", "session.create", "attachment.read"}))
    directories = ProjectDirectoryAuthority(tmp_path / "directories", native_select=lambda: None)
    framework = ConversationFramework(tmp_path / "framework", resolve_actor=lambda: actor[0], model_options=lambda: (),
        resolve_bound_actor=lambda subject, workspace: guest if (subject, workspace) == (guest.subject_id, guest.workspace_id) else actor[0],
        create_internal_directory=directories.create_internal, forget_directory_grant=directories.forget)
    def call(op, **payload):
        return framework.dispatch("conversation.framework." + op, payload)
    try:
        yield framework, actor, directories, call
    finally:
        framework.close()
        directories.close()


def create_project(call, title, parent=None):
    return call("project.create", mutation_id=uid(), title=title, parent_project_id=parent)["project"]


def create_session(call, project):
    return call("session.create", mutation_id=uid(), title="Conversation", project_id=project,
                permission_mode="user_approval")["session"]["session"]["conversation_id"]


def test_depth_and_reverse_directory_scope_without_sibling_inheritance(host):
    framework, actor, _, call = host
    parent = create_project(call, "Parent")
    child = create_project(call, "Child", parent["project_id"])
    sibling = create_project(call, "Sibling", parent["project_id"])
    assert child["parent_project_id"] == parent["project_id"]
    assert not child["capabilities"]["create_project"]
    with pytest.raises(FrameworkError, match="depth_exceeded"):
        create_project(call, "Too deep", child["project_id"])
    p = create_session(call, parent["project_id"])
    c = create_session(call, child["project_id"])
    parent_scope = framework.attachment_scope(p)[1]
    child_scope = framework.attachment_scope(c)[1]
    assert set(parent_scope.directory_grant_refs) == {parent["project_id"], child["project_id"], sibling["project_id"]}
    assert child_scope.directory_grant_refs == (child["project_id"],)
    original = framework._catalog.state.model_dump(mode="json")
    original["projects"][parent["project_id"]]["parent_project_id"] = child["project_id"]
    with pytest.raises(ValidationError, match="invalid project hierarchy"):
        Catalog.model_validate(original)


def test_cascade_deletion_preserves_every_working_directory_and_replays(host):
    framework, _, _, call = host
    parent = create_project(call, "Parent")
    child = create_project(call, "Child", parent["project_id"])
    session = create_session(call, child["project_id"])
    paths = [Path(row["directory_display_path"]) for row in (parent, child)]
    for path in paths:
        (path / "keep.txt").write_text("user work", encoding="utf-8")
    current = next(row for row in call("project.list")["projects"] if row["project_id"] == parent["project_id"])
    request = dict(mutation_id=uid(), project_id=parent["project_id"],
                   expected_revision=current["revision"], confirm_internal_only=True)
    deleted = call("project.delete", **request)
    assert call("project.delete", **request) == deleted
    assert call("project.list")["projects"] == []
    assert call("session.list")["sessions"] == []
    assert all((path / "keep.txt").read_text(encoding="utf-8") == "user work" for path in paths)
    assert not (framework.root / "history" / session).exists()
    Catalog.model_validate(framework._catalog.state.model_dump())


def test_child_metadata_permission_does_not_grant_directory_or_deletion(host):
    framework, actor, _, call = host
    parent = create_project(call, "Parent")
    child = create_project(call, "Child", parent["project_id"])
    framework.set_grant(project_id=parent["project_id"], subject_id="guest",
                        rights=frozenset({"read", "manage", "create_session"}), expected_revision=2)
    framework.set_grant(project_id=child["project_id"], subject_id="guest",
                        rights=frozenset({"read"}), expected_revision=1)
    actor[0] = replace(actor[0], subject_id="guest", core_admin=False, features=frozenset({
        "project.read", "project.manage", "project.create_session", "session.read", "session.create", "attachment.read"}))
    session = create_session(call, parent["project_id"])
    assert child["project_id"] not in framework.attachment_scope(session)[1].directory_grant_refs
    parent_now = next(row for row in call("project.list")["projects"] if row["project_id"] == parent["project_id"])
    with pytest.raises(FrameworkError, match="project_denied"):
        call("project.delete", mutation_id=uid(), project_id=parent["project_id"],
             expected_revision=parent_now["revision"], confirm_internal_only=True)
    assert len(call("project.list")["projects"]) == 2
