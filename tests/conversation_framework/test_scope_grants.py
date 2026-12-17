from contextlib import contextmanager
import json
from types import SimpleNamespace
from uuid import uuid4
from zipfile import ZipFile

import pytest

from core.conversation_framework.additional_directories import (
    LIST_ADDITIONAL_DIRECTORIES, REVOKE_ADDITIONAL_DIRECTORY, SELECT_SCOPE_DIRECTORY,
)
from core.conversation_framework.contracts import FrameworkError
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.contracts import ToolExecutionDisposition
from tests.yichen_llm_workbench.test_conversation_engineering import REFS, _Gateway, _approve, _physical
from tests.yichen_llm_workbench.test_conversation_framework import MODEL, start


def uid():
    return uuid4().hex


def packet(operation, arguments):
    return {"owner_person_id": "local-person", "subject_id": "scope-owner",
            "workspace_id": "workspace", "identity_epoch": "test", "operation": operation, "payload": arguments}


def call(host, operation, **arguments):
    with host.invocation(packet(operation, arguments)):
        if operation == "llm.interactive.model_options":
            return host.issue_binding(**arguments)
        if operation == "llm.interactive.events.read":
            return host.read_events(**arguments)
        return host.dispatch(operation, arguments)


@pytest.fixture
def local(tmp_path):
    gateway = _Gateway()

    @contextmanager
    def open_host():
        host = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "data"),
            model_options=lambda: (MODEL,), tool_options=lambda: (AGENT_DESCRIPTOR_REF, *REFS.values()),
            gateway=gateway, enable_plugin_mcp=False)
        try:
            yield host
        finally:
            host.close()

    return gateway, open_host


def project(host, **options):
    return call(host, "conversation.framework.project.create", mutation_id=uid(), title="Project", **options)["project"]


def session(host, project_id, mode="full"):
    row = call(host, "conversation.framework.session.create", mutation_id=uid(), project_id=project_id,
               title="Conversation", permission_mode=mode)["session"]
    target = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
    return target, call(host, "llm.interactive.model_options", **target)


def grant(host, gateway, target, folder):
    current = call(host, LIST_ADDITIONAL_DIRECTORIES, **target)
    request_id = uid()
    gateway.selected = folder
    result = call(host, SELECT_SCOPE_DIRECTORY, **target, scope_access="read",
                  expected_revision=current["revision"], request_id=request_id)
    assert result["request_id"] == request_id and result["status"] == "granted"
    assert result["revision"] == current["revision"] + 1
    return result


def revoke(host, target, grant):
    return call(host, REVOKE_ADDITIONAL_DIRECTORY, **target, grant_ref=grant["grant_ref"],
                expected_revision=grant["revision"])


def archive_in(folder):
    folder.mkdir()
    archive_path = folder / "notes.zip"
    with ZipFile(archive_path, "w") as archive:
        archive.writestr("sample.txt", "contents")
    return archive_path


def test_scoped_choice_is_local_readonly_and_native_picked(local, tmp_path):
    gateway, open_host = local
    with open_host() as host:
        row = project(host)
        target = {"project_id": row["project_id"]}
        intent = {**target, "scope_access": "read", "expected_revision": row["revision"], "request_id": uid()}
        with pytest.raises(FrameworkError, match="actor_denied"):
            host.dispatch(SELECT_SCOPE_DIRECTORY, intent)
        for invalid in ({"scope_access": "write"}, {"path": str(tmp_path)}):
            with pytest.raises(FrameworkError, match="directory_access_request_invalid"):
                call(host, SELECT_SCOPE_DIRECTORY, **(intent | invalid))
        with pytest.raises(FrameworkError, match="directory_access_conflict"):
            call(host, SELECT_SCOPE_DIRECTORY, **(intent | {"expected_revision": row["revision"] - 1}))
        assert not gateway.requests
        assert call(host, SELECT_SCOPE_DIRECTORY, **intent) == {"request_id": intent["request_id"], "status": "cancelled"}
        gateway.selected = host.root
        with pytest.raises(FrameworkError, match="directory_access_denied"):
            call(host, SELECT_SCOPE_DIRECTORY, **intent)
        assert call(host, LIST_ADDITIONAL_DIRECTORIES, **target) == {
            **target, "conversation_id": None, "revision": row["revision"], "grants": []}
        assert gateway.requests == [("directory.select", {})] * 2


def test_scope_grants_are_exact_and_survive_owner_restart(local, tmp_path):
    gateway, open_host = local
    single = archive_in(tmp_path / "conversation-only")
    shared = archive_in(tmp_path / "project-only")
    list_zip = REFS["list_zip"]
    with open_host() as host:
        top = {"project_id": project(host)["project_id"]}
        child = project(host, parent_project_id=top["project_id"])
        first, binding = session(host, top["project_id"])
        _, sibling = session(host, top["project_id"])
        _, nested = session(host, child["project_id"])
        single_args, project_args = {"path": str(single)}, {"path": str(shared)}
        assert binding.authorize("tool", list_zip, single_args) is False
        one = grant(host, gateway, first, single.parent)
        both = grant(host, gateway, top, shared.parent)
        assert binding.authorize("tool", list_zip, single_args) is True
        assert sibling.authorize("tool", list_zip, single_args) is False
        assert sibling.authorize("tool", list_zip, project_args) is True
        assert nested.authorize("tool", list_zip, project_args) is False
        assert binding.authorize("tool", REFS["list_directory"], {"path": str(single.parent)}) is True
        assert binding.authorize("tool", REFS["read_text"], single_args) is False
        assert binding.authorize("tool", REFS["present_html"], {
            "path": str(single.parent / "page.html"), "expected_sha256": "a" * 64}) is False
        assert binding.authorize("tool", REFS["write_text"], {
            "path": str(single.parent / "new.txt"), "expected_sha256": None, "content": "no"}) is False
        assert {root.ref for root in host._engineering._projects(host._issued[binding], access="process")[0]}.isdisjoint(
            {one["grant_ref"], both["grant_ref"]})
        read = _physical(host, binding, start(binding), REFS["read_zip_text"], {**single_args, "member": "sample.txt"})
        assert read.payload["content"] == "contents"
        assert call(host, LIST_ADDITIONAL_DIRECTORIES, **first)["grants"] == [
            {"grant_ref": one["grant_ref"], "access": "read", "display_path": str(single.parent), "version": 1}]
        assert call(host, LIST_ADDITIONAL_DIRECTORIES, **top)["grants"] == [
            {"grant_ref": both["grant_ref"], "access": "read", "display_path": str(shared.parent), "version": 1}]
    with open_host() as host:
        reopened = call(host, "llm.interactive.model_options", **first)
        assert reopened.authorize("tool", list_zip, single_args) is True
        assert reopened.authorize("tool", list_zip, project_args) is True
        assert revoke(host, first, one)["grants"] == []
        assert reopened.authorize("tool", list_zip, single_args) is False
        assert reopened.authorize("tool", list_zip, project_args) is True
        assert single.is_file() and shared.is_file()


def test_revoke_changes_grant_version_and_rejudges_waiting_reads(local, tmp_path):
    gateway, open_host = local
    archive = archive_in(tmp_path / "selected")
    ref = REFS["read_zip_text"]
    args = {"path": str(archive), "member": "sample.txt"}
    with open_host() as host:
        # This case needs a waiting approval; ordinary low-risk reads default to allow.
        call(host, "conversation.framework.permissions.set", kind="defaults", expected_revision=0,
             default_mode="auto_review", custom_rules={}, review_risk_rules={"low": "user_approval"})
        target = {"project_id": project(host)["project_id"]}
        conv, binding = session(host, target["project_id"], "auto_review")
        invoke = lambda operation, **payload: call(host, operation, **payload)
        turn = start(binding)
        initial = grant(host, gateway, target, archive.parent)
        approval = binding.authorize("tool", ref, args)
        assert isinstance(approval, InteractiveApprovalRequired)
        _approve(invoke, conv, approval)
        assert revoke(host, target, initial)["revision"] == initial["revision"] + 1
        assert approval.consume() is False
        stored = json.loads((host.root / "directory.json").read_bytes())["projects"][target["project_id"]]
        tombstone = stored["scope_grants"][initial["grant_ref"]]
        assert tombstone["version"] == 2 and tombstone["revoked"] is True
        assert host.validate_binding(binding) and binding.authorize("tool", ref, args) is False

        again = grant(host, gateway, target, archive.parent)
        assert again["grant_ref"] != initial["grant_ref"]
        approval = binding.authorize("tool", ref, args)
        _approve(invoke, conv, approval)
        result = _physical(host, binding, turn, ref, args, approval.consume,
                           before=lambda: revoke(host, target, again))
        assert result.disposition is ToolExecutionDisposition.NOT_EXECUTED and archive.is_file()


def test_scoped_reads_exclude_child_delegated_steer_and_later_foreign_overlap(local, tmp_path):
    gateway, open_host = local
    archive = archive_in(tmp_path / "external")
    ref = REFS["list_zip"]
    args = {"path": str(archive)}
    with open_host() as host:
        target, binding = session(host, project(host)["project_id"])
        grant(host, gateway, target, archive.parent)
        turn = start(binding)
        children = []

        def launch(child, request):
            receipt = {**turn, "turn_id": uid(), "request_id": request.request_id, "text": request.text}
            child.append_event(uid(), "turn.command", receipt)
            child.transition(receipt["turn_id"], "queued")
            child.append_event(uid(), "turn.state", {"turn_id": receipt["turn_id"], "turn_epoch": receipt["turn_epoch"],
                                                     "state": "queued"})
            children.append(child)
            return receipt

        host.execute_agent_effect(binding, turn["turn_id"], uid(),
                                  {"action": "spawn", "text": "Read", "tool_refs": [ref]}, launch=launch)
        assert children[0].authorize("tool", ref, args) is False
        with host.invocation(packet("llm.interactive.model_options", target)):
            delegated = host.issue_binding(**target, _control_current=lambda: True)
        assert delegated.authorize("tool", ref, args) is False
        assert binding.authorize("tool", ref, args) is True
        request_id = uid()
        delegated.append_event(uid(), "turn.command", {**turn, "request_id": request_id,
                               "action": "steer", "disposition": "queued", "text": "Delegated request"})
        assert binding._apply_steer_policy(delegated, turn["turn_id"], turn["turn_epoch"], request_id)
        assert binding.authorize("tool", ref, args) is False

        _, unaffected = session(host, target["project_id"])
        grant(host, gateway, {"project_id": target["project_id"]}, archive.parent)
        assert unaffected.authorize("tool", ref, args) is True
        gateway.selected = archive.parent
        picked = call(host, SELECT_SCOPE_DIRECTORY, request_id=uid())
        project(host, directory_selection_ref=picked["directory_selection_ref"])
        assert unaffected.authorize("tool", ref, args) is False
