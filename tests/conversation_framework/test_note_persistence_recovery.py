from __future__ import annotations

import os
from uuid import uuid4

import pytest

from core.conversation_framework import engineering_files, note_tools
from core.conversation_framework.additional_directories import LIST_ADDITIONAL_DIRECTORIES, REVOKE_ADDITIONAL_DIRECTORY
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.contracts import ToolAttemptState, ToolExecutionDisposition
from tests.conversation_framework.test_note_tools import _word_tree, sample_notes
from tests.yichen_llm_workbench.test_conversation_engineering import REFS, _approve, _physical, native, start


def _set(native, scope, binding, turn, *, format, revision):
    host, _, invoke, _ = native
    ref = REFS["notes_set_default"]
    args = {"format": format, "expected_revision": revision}
    pending = binding.authorize("tool", ref, args)
    assert type(pending) is InteractiveApprovalRequired
    _approve(invoke, scope, pending)
    return _physical(host, binding, turn, ref, args, approve=pending.consume)


def test_workbench_preference_interrupted_stage_and_malformed_authority_do_not_replace_saved_value(native, monkeypatch):
    host, _, _, session = native
    scope, binding = session(None)
    turn = start(binding)
    result = _set(native, scope, binding, turn, format="ycnote", revision=0)
    assert result.state is ToolAttemptState.SUCCEEDED
    leaf, = host.root.glob("note-format-*.json")
    prior = leaf.read_bytes()

    def incomplete_stage(writer, payload):
        assert payload == b'{"format": "docx", "revision": 2}'
        writer.write(payload[:8])
        writer.flush()
        raise OSError("fault before publication")

    with monkeypatch.context() as fault:
        fault.setattr(note_tools, "_write_bytes", incomplete_stage)
        outcome = _set(native, scope, binding, turn, format="docx", revision=1)
        assert outcome.disposition is ToolExecutionDisposition.NOT_EXECUTED
        assert leaf.read_bytes() == prior
        assert not tuple(host.root.glob(".note-format-*.tmp"))

    def read_value():
        return _physical(host, binding, turn, REFS["notes_get_default"], {}).payload

    assert read_value()["revision"] == 1 and read_value()["format"] == "ycnote"
    corrupt = b'{"format":"ycnote","format":"docx","revision":1}'
    leaf.write_bytes(corrupt)
    assert binding.authorize("tool", REFS["notes_get_default"], {}) is False
    assert binding.authorize("tool", REFS["notes_set_default"], {"format": "docx", "expected_revision": 1}) is False
    assert leaf.read_bytes() == corrupt
    leaf.write_bytes(prior)
    assert read_value()["format"] == "ycnote"
    assert _set(native, scope, binding, turn, format="docx", revision=1).payload["revision"] == 2


@pytest.mark.skipif(os.name != "nt", reason="Windows share-delete contract")
def test_workbench_locked_preference_is_not_a_missing_setting(native):
    from core.yichen_llm_workbench.v2.store.store import _open_windows_regular_file

    host, _, _, session = native
    scope, binding = session(None)
    turn = start(binding)
    assert _set(native, scope, binding, turn, format="ycnote", revision=0).payload["revision"] == 1
    leaf, = host.root.glob("note-format-*.json")
    prior = leaf.read_bytes()
    handle, _ = _open_windows_regular_file(leaf, desired_access=0x80000000, share_mode=0,
        creation_disposition=3, flags_and_attributes=0x80, descriptor_flags=os.O_RDONLY | os.O_BINARY, mode="rb")
    with handle:
        assert binding.authorize("tool", REFS["notes_get_default"], {}) is False
        assert binding.authorize("tool", REFS["notes_set_default"], {"format": "docx", "expected_revision": 1}) is False
    assert leaf.read_bytes() == prior


def test_workbench_notes_use_exact_extra_grant_and_deny_publication_after_revoke(native, tmp_path, monkeypatch):
    host, gateway, invoke, session = native
    project, external = tmp_path / "project", tmp_path / "outside"
    project.mkdir()
    external.mkdir()
    scope, binding = session(project)
    turn = start(binding)
    output = external / "notes.docx"
    arguments = {**sample_notes(), "output_path": str(output)}
    assert not binding.authorize("tool", REFS["notes_export"], arguments)

    extra_ref = REFS["request_directory"]
    request = {"path": str(external), "access": "write", "reason": "Write the selected note output."}
    gateway.selected = external
    pending = binding.authorize("tool", extra_ref, request)
    _approve(invoke, scope, pending)
    grant = _physical(host, binding, turn, extra_ref, request, approve=pending.consume).payload
    assert grant["status"] == "granted"
    assert not binding.authorize("tool", extra_ref, request)  # No second matching persisted grant.
    current = invoke(LIST_ADDITIONAL_DIRECTORIES, **scope)
    render = note_tools.prepare_note_result

    def revoke_after_render(*args, **kwargs):
        result = render(*args, **kwargs)
        invoke(REVOKE_ADDITIONAL_DIRECTORY, **scope, grant_ref=grant["grant_ref"],
               expected_revision=current["revision"])
        return result

    monkeypatch.setattr(note_tools, "prepare_note_result", revoke_after_render)
    attempt = _physical(host, binding, turn, REFS["notes_export"], arguments)
    assert attempt.disposition is ToolExecutionDisposition.NOT_EXECUTED
    assert not output.exists() and not tuple(external.iterdir())
    assert not binding.authorize("tool", REFS["notes_export"], arguments)


def test_workbench_note_post_publish_read_failure_is_unknown_and_not_retried(native, tmp_path, monkeypatch):
    host, _, _, session = native
    project = tmp_path / "project"
    project.mkdir()
    _, binding = session(project)
    turn = start(binding)
    output = project / "notes.docx"
    arguments = {**sample_notes(), "output_path": output.name}
    original_inspect = engineering_files.inspect_target
    failed = []

    def fail_after_publication(path):
        if path == output and path.exists():
            failed.append(path)
            # A changed/unsafe destination is not a clean denial after publish.
            raise engineering_files.EngineeringUnavailable("engineering_path_unsafe")
        return original_inspect(path)

    with monkeypatch.context() as fault:
        fault.setattr(engineering_files, "inspect_target", fail_after_publication)
        result = _physical(host, binding, turn, REFS["notes_export"], arguments, attempt=uuid4().hex)
    assert failed == [output]
    assert result.disposition is ToolExecutionDisposition.OUTCOME_UNKNOWN
    assert result.error.code == "conversation.framework.engineering_result_unknown"
    assert result.error.retryable is False and "backup_ref" not in result.payload
    assert output.exists() and _word_tree(output) is not None
    assert not binding.authorize("tool", REFS["notes_export"], arguments)
    assert not tuple(project.glob(".yichen-engineering-*.tmp"))
