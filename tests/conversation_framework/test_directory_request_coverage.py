from uuid import uuid4

import pytest

from core.conversation_framework.additional_directories import LIST_ADDITIONAL_DIRECTORIES
from core.conversation_framework.contracts import FrameworkError
from tests.yichen_llm_workbench.test_conversation_engineering import (
    InteractiveApprovalRequired, REFS, _approve, _physical, native, start,
)


def request_args(directory, access):
    return {"path": str(directory), "access": access, "reason": "work with fixture notes"}


def approvals(invoke, scope):
    return [event for event in invoke("llm.interactive.events.read", **scope)["events"]
            if event["kind"] == "approval.requested"]


def pickers(gateway):
    return [payload for action, payload in gateway.requests if action == "directory.access.select"]


@pytest.mark.parametrize("mode", ["full", "user_approval", "auto_review"])
def test_project_folder_needs_no_new_directory_approval_or_picker(native, tmp_path, mode):
    host, gateway, invoke, session = native
    project = tmp_path / "project"
    folder = project / "nested"
    folder.mkdir(parents=True)
    text = folder / "note.txt"
    text.write_text("one", encoding="utf-8")
    scope, binding = session(project, mode)
    turn = start(binding)
    before = approvals(invoke, scope)
    for path in (project, folder):
        for access in ("read", "write"):
            assert binding.authorize("tool", REFS["request_directory"], request_args(path, access)) is False
    assert approvals(invoke, scope) == before
    assert not pickers(gateway) and not invoke(LIST_ADDITIONAL_DIRECTORIES, **scope)["grants"]
    if mode == "full":
        result = _physical(host, binding, turn, REFS["read_text"], {"path": str(text)})
        assert result.payload["content"] == "one"
        _physical(host, binding, turn, REFS["write_text"],
                  {"path": str(text), "expected_sha256": result.payload["sha256"], "content": "two"})
        assert text.read_text(encoding="utf-8") == "two" and not pickers(gateway)
    elif mode == "user_approval":
        # Suppressing a directory request is not approval of a separate file write.
        create = {"path": str(folder / "new.txt"), "expected_sha256": None, "content": "new"}
        assert isinstance(binding.authorize("tool", REFS["write_text"], create), InteractiveApprovalRequired)
        assert not (folder / "new.txt").exists()


def test_read_grant_covers_subfolders_but_write_upgrade_still_requires_exact_selection(native, tmp_path):
    host, gateway, invoke, session = native
    scope, binding = session(None)
    outside = tmp_path / "outside"
    folder = outside / "subset"
    folder.mkdir(parents=True)
    turn = start(binding)
    read, write = request_args(outside, "read"), request_args(folder, "write")

    def select(args, chosen):
        approval = binding.authorize("tool", REFS["request_directory"], args)
        assert isinstance(approval, InteractiveApprovalRequired)
        _approve(invoke, scope, approval)
        gateway.selected = chosen
        return _physical(host, binding, turn, REFS["request_directory"], args, approval.consume)

    assert select(read, outside).payload["status"] == "granted"
    assert binding.authorize("tool", REFS["request_directory"], request_args(folder, "read")) is False
    assert len(pickers(gateway)) == 1
    assert select(write, None).payload["status"] == "cancelled"
    assert select(write, outside).payload["failure_code"].endswith("directory_selection_changed")
    assert host.additional_directory_grants(binding, access="write") == ()
    assert select(write, folder).payload["status"] == "granted"
    assert binding.authorize("tool", REFS["request_directory"], write) is False
    assert len(pickers(gateway)) == 4
    # A write grant for the narrower child did not promote the read-only parent.
    assert isinstance(binding.authorize("tool", REFS["request_directory"], request_args(outside, "write")),
                      InteractiveApprovalRequired)


def test_directory_owner_rechecks_existing_access_before_opening_a_late_picker(native, tmp_path):
    host, gateway, _, session = native
    project = tmp_path / "project"
    folder = project / "nested"
    folder.mkdir(parents=True)
    _, binding = session(project)
    start(binding)
    with pytest.raises(FrameworkError, match="engineering_directory_already_granted"):
        host.request_additional_directory(binding, path=str(folder), access="read", effect_id=uuid4().hex,
            expected_identity=host.directory_authority.inspect_directory(folder), is_current=lambda: True)
    assert not pickers(gateway) and not host.additional_directory_grants(binding, access="read")
