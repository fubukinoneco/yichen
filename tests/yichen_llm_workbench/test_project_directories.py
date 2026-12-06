from dataclasses import replace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.directory_grants import ProjectDirectoryAuthority


def uid():
    return uuid4().hex


def test_native_selection_is_actor_bound_and_replay_does_not_reopen_dialog(tmp_path):
    directory = tmp_path / "chosen"
    directory.mkdir()
    actor = FrameworkActor("owner", "workspace", core_admin=True)
    calls = []
    authority = ProjectDirectoryAuthority(tmp_path / "authority", native_select=lambda: calls.append(True) or directory)
    try:
        request = uid()
        selected = authority.select(actor, request)
        assert authority.select(actor, request) == selected
        assert calls == [True]
        with pytest.raises(FrameworkError, match="selection_expired"):
            authority.resolve_selection(replace(actor, permission_revision=1), selected["directory_selection_ref"])
        grant = authority.resolve_selection(actor, selected["directory_selection_ref"])
        assert authority.resolve_grant(actor, grant.grant_ref) == directory
        another = authority.resolve_selection(actor, selected["directory_selection_ref"])
        assert another.grant_ref != grant.grant_ref
        authority.forget(grant.grant_ref)
        assert authority.resolve_grant(actor, another.grant_ref) == directory
        assert directory.is_dir()
        with pytest.raises(FrameworkError, match="selection_denied"):
            authority.select(replace(actor, core_admin=False), uid())
    finally:
        authority.close()


def test_changed_selected_directory_cannot_be_bound(tmp_path):
    directory = tmp_path / "chosen"
    directory.mkdir()
    actor = FrameworkActor("owner", "workspace", core_admin=True)
    authority = ProjectDirectoryAuthority(tmp_path / "authority", native_select=lambda: directory)
    try:
        selected = authority.select(actor, uid())
        directory.rename(tmp_path / "original")
        directory.mkdir()
        with pytest.raises(FrameworkError, match="selection_changed"):
            authority.resolve_selection(actor, selected["directory_selection_ref"])
    finally:
        authority.close()


def test_framework_binds_real_directory_and_deletes_records_not_originals(tmp_path):
    directory = tmp_path / "chosen"
    directory.mkdir()
    original = directory / "manual.txt"
    original.write_text("user-owned", encoding="utf-8")
    actor = FrameworkActor("owner", "workspace", core_admin=True)
    authority = ProjectDirectoryAuthority(tmp_path / "authority", native_select=lambda: directory)
    owner = ConversationFramework(tmp_path / "framework", resolve_actor=lambda: actor, model_options=lambda: (),
        select_project_directory=authority.select, resolve_directory_selection=authority.resolve_selection,
        create_internal_directory=authority.create_internal, forget_directory_grant=authority.forget)
    call = lambda op, **payload: owner.dispatch("conversation.framework." + op, payload)
    try:
        with pytest.raises(FrameworkError, match="request_invalid"):
            call("project.directory.select", request_id=uid(), path=str(directory))
        with pytest.raises(FrameworkError, match="selection_expired"):
            call("project.create", mutation_id=uid(), title="forged", directory_selection_ref=uid())
        selected = call("project.directory.select", request_id=uid())
        request = dict(mutation_id=uid(), title="Chosen", directory_selection_ref=selected["directory_selection_ref"])
        result = call("project.create", **request)
        assert call("project.create", **request) == result
        project = result["project"]
        assert project["has_directory"] and project["directory_display_path"] == str(directory)
        call("project.delete", mutation_id=uid(), project_id=project["project_id"],
             expected_revision=project["revision"], confirm_internal_only=True)
        assert original.read_text(encoding="utf-8") == "user-owned"
        internal = call("project.create", mutation_id=uid(), title="Internal")["project"]
        assert internal["has_directory"]
        assert internal["directory_display_path"].startswith(str(tmp_path / "authority" / "workspaces"))
    finally:
        owner.close()
        authority.close()


def test_durable_internal_grant_survives_owner_restart(tmp_path):
    actor = FrameworkActor("owner", "workspace", core_admin=True)
    authority = ProjectDirectoryAuthority(tmp_path, native_select=lambda: None)
    grant = authority.create_internal(actor, uid())
    authority.close()
    reopened = ProjectDirectoryAuthority(tmp_path, native_select=lambda: None)
    try:
        assert str(reopened.resolve_grant(actor, grant.grant_ref)) == grant.display_path
        with pytest.raises(FrameworkError, match="grant_denied"):
            reopened.resolve_grant(replace(actor, workspace_id="other"), grant.grant_ref)
    finally:
        reopened.close()
