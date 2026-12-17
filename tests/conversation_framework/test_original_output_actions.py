from base64 import b64decode
from hashlib import sha256
from io import BytesIO
import os
from pathlib import Path
from random import Random
from time import monotonic_ns
from uuid import uuid4
from zipfile import ZipFile

from PIL import Image
import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.additional_directories import LIST_ADDITIONAL_DIRECTORIES, REVOKE_ADDITIONAL_DIRECTORY
from core.conversation_framework.attachments import MAX_READ_BYTES
from core.conversation_framework.original_outputs import LIST_OUTPUTS, OPEN_OUTPUT, REVEAL_OUTPUT
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.agent_runtime.timeline import PhysicalTiming, segment_event_id
from tests.conversation_framework.test_note_tools import PNG, sample_notes
from tests.yichen_llm_workbench.test_conversation_engineering import REFS, _approve, _physical, native, start
from tests.yichen_llm_workbench.test_conversation_framework import MODEL
from tests.yichen_llm_workbench.test_conversation_original_outputs import create_file, finish, message, turn_keys


pytestmark = pytest.mark.skipif(os.name != "nt", reason="Windows original-object path")
PREVIEW = "conversation.framework.attachment.preview"
VISUAL = "conversation.framework.attachment.visual_preview"


def _call_notes(host, binding, turn, operation, arguments):
    effect, attempt = uuid4().hex, uuid4().hex
    keys, descriptor = turn_keys(turn), REFS["notes_" + operation]
    binding.append_event(uuid4().hex, "item.started", {**keys, "item_id": effect, "item_type": "tool_call",
                                                       "call_id": effect, "descriptor_ref": descriptor})
    clock = PhysicalTiming.tool(effect, attempt, keys["turn_id"], keys["turn_epoch"])
    token = "attempt-" + attempt
    binding.append_event(segment_event_id(clock.marker), "effect.state", {**keys, "effect_id": token,
                         "state": "dispatching", "timing": [clock.marker]})
    started = monotonic_ns()
    result = _physical(host, binding, turn, descriptor, arguments, attempt=token)
    assert result.payload["status"] == {"convert": "converted", "export": "exported"}[operation], result
    clock.observe(started, monotonic_ns())
    settled = clock.settle("succeeded")
    binding.append_event(segment_event_id(settled), "effect.state", {**keys, "effect_id": token,
                         "state": "observed", "timing": [settled]})
    return {**keys, "kind": "tool", "item_id": effect}, descriptor


def _report(binding, anchor, descriptor, state):
    binding.append_event(uuid4().hex, "tool.state", {**turn_keys(anchor), "effect_id": anchor["item_id"],
                         "descriptor_ref": descriptor, "state": state})


def _grant_directory(native, scope, binding, turn, path, *, access="write"):
    host, gateway, invoke, _ = native
    ref = REFS["request_directory"]
    arguments = {"path": str(path), "access": access, "reason": "fixture note directory"}
    approval = binding.authorize("tool", ref, arguments)
    assert isinstance(approval, InteractiveApprovalRequired)
    _approve(invoke, scope, approval)
    gateway.selected = path
    result = _physical(host, binding, turn, ref, arguments, approval.consume)
    assert result.payload["status"] == "granted" and result.payload["access"] == access
    return result.payload["grant_ref"]


def test_logical_managed_workspace_open_uses_its_real_original_and_never_retries(native, tmp_path, monkeypatch):
    host, gateway, invoke, session = native
    managed = tmp_path / "LocalAppData" / "YichenCommandWorkspaces" / "fixture" / "workbench"
    monkeypatch.setattr(host.directory_authority, "_managed_workspace_parent", managed)
    scope, binding = session(None)
    project = host._catalog.state.projects[scope["project_id"]]
    directory = Path(project.directory_display_path)
    assert project.logical and directory.is_relative_to(managed)
    turn = start(binding)
    create_file(host, binding, turn, "report.txt")
    answer = message(binding, turn, ["[Report](report.txt)"])
    finish(binding, turn)
    [file] = invoke(LIST_OUTPUTS, **scope, anchors=[answer])["outputs"]
    assert file["delivery"] is True and file["display_name"] == "report.txt"
    args = {**scope, "output_ref": file["output_ref"], "admission_ref": uuid4().hex}
    path = directory / "report.txt"
    calls = []
    gateway_request = gateway.request

    def dispatch(**request):
        envelope = request["payload"]
        if envelope.get("action") != "engineering.original.open":
            return gateway_request(**request)
        packet = envelope["payload"]
        original = packet["original"]
        assert packet["target"] == {**scope, "output_ref": file["output_ref"]}
        assert packet["admission_ref"] == args["admission_ref"]
        assert Path(original["project_root"]) / original["relative_file"] == path
        content = b"created original\n"
        assert (original["size_bytes"], original["sha256"]) == (len(content), sha256(content).hexdigest())
        with pytest.raises(PermissionError), path.open("r+b"):
            pytest.fail("the original was not pinned through native dispatch")
        calls.append(path)
        if len(calls) == 2:
            raise SidecarHostGatewayError("sidecar.host_request_timed_out")
        return {"status": "dispatched"}

    monkeypatch.setattr(gateway, "request", dispatch)
    assert invoke(OPEN_OUTPUT, **args) == {"status": "dispatched"}
    with pytest.raises(FrameworkError, match="engineering_original_open_unknown"):
        invoke(OPEN_OUTPUT, **args)
    with pytest.raises(FrameworkError, match="engineering_original_request_invalid"):
        invoke(OPEN_OUTPUT, **{**args, "path": str(path)})
    other, _ = session(None)
    with pytest.raises(FrameworkError, match="engineering_original_denied"):
        invoke(OPEN_OUTPUT, **{**args, **other})
    path.write_bytes(b"modified original\n")
    with pytest.raises(FrameworkError, match="engineering_original_unavailable"):
        invoke(OPEN_OUTPUT, **args)
    assert calls == [path, path]


def test_conversion_only_delivers_without_markdown_and_reads_exact_original_in_chunks(native, tmp_path):
    host, _, invoke, session = native
    root = tmp_path / "project"
    root.mkdir()
    with Image.frombytes("L", (1200, 1200), Random(14).randbytes(1200 * 1200)) as image:
        image.save(root / "source.png")
    scope, binding = session(root)
    turn = start(binding)
    converted, ref = _call_notes(host, binding, turn, "convert",
                                {"sources": [{"path": "source.png"}], "output_path": "album.docx"})
    _report(binding, converted, ref, "completed")
    answer = message(binding, turn, ["The conversion is complete."], "final_answer")
    assert invoke(LIST_OUTPUTS, **scope, anchors=[answer]) == {"outputs": []}
    finish(binding, turn)
    [file] = invoke(LIST_OUTPUTS, **scope, anchors=[answer])["outputs"]
    assert file["delivery"] is True and file["display_name"] == "album.docx"
    content = (root / "album.docx").read_bytes()
    assert file["size_bytes"] == len(content) > MAX_READ_BYTES
    with ZipFile(root / "album.docx") as doc:
        assert doc.testzip() is None and "word/document.xml" in doc.namelist()
    lookup = {**scope, "attachment_id": file["output_ref"], "original": True}
    expected = sha256(content).hexdigest()
    first = invoke(VISUAL, **lookup, offset=0)
    second = invoke(VISUAL, **lookup, offset=MAX_READ_BYTES, expected_sha256=expected)
    assert all(chunk["size_bytes"] == len(content) and chunk["sha256"] == expected for chunk in (first, second))
    assert b64decode(first["bytes_base64"]) + b64decode(second["bytes_base64"]) == content
    with pytest.raises(FrameworkError, match="engineering_original_request_invalid"):
        invoke(VISUAL, **lookup, offset=MAX_READ_BYTES, expected_sha256="0" * 64)


def test_note_exports_deliver_only_confirmed_current_editions_and_leave_draft_rows(native, tmp_path):
    host, _, invoke, session = native
    root = tmp_path / "project"
    root.mkdir()
    (root / "source.png").write_bytes(PNG)
    scope, binding = session(root)
    turn = start(binding)
    generic = create_file(host, binding, turn, "scratch.txt")
    converted, ref = _call_notes(host, binding, turn, "convert",
                                 {"sources": [{"path": "source.png"}], "output_path": "intermediate.docx"})
    _report(binding, converted, ref, "completed")
    for title, state in (("clean", "completed"), ("review", "completed"), ("unconfirmed", "unknown")):
        arguments = ({**sample_notes(), "output_path": f"{title}.docx"} if title != "review" else {
            "title": "Review", "output_path": "review.docx",
            "review_items": [{"kind": "unclear", "location": "Page 1", "text": "Check the figure."}],
        })
        output, ref = _call_notes(host, binding, turn, "export", arguments)
        _report(binding, output, ref, state)
    progress = message(binding, turn, ["Prepared the notes."], "commentary")
    answer = message(binding, turn, ["The two documents are ready."], "final_answer")
    finish(binding, turn)
    assert (root / "unconfirmed.docx").is_file()
    outputs = invoke(LIST_OUTPUTS, **scope, anchors=[generic, converted, progress, answer])["outputs"]
    assert [(row["anchor"], row["display_name"], row["delivery"]) for row in outputs] == [
        (0, "scratch.txt", False), (1, "intermediate.docx", False), (3, "clean.docx", True), (3, "review.docx", True),
    ]
    follow = start(binding)
    unrelated = message(binding, follow, ["[Prior notes](clean.docx)"])
    finish(binding, follow)
    assert invoke(LIST_OUTPUTS, **scope, anchors=[unrelated]) == {"outputs": []}


def _mixed_originals(native, tmp_path):
    host, _, invoke, session = native
    project, outside = tmp_path / "project", tmp_path / "outside"
    project.mkdir()
    outside.mkdir()
    scope, binding = session(project)
    turn = start(binding)
    _grant_directory(native, scope, binding, turn, outside)
    local = create_file(host, binding, turn, "project.txt")
    note, ref = _call_notes(host, binding, turn, "export",
                            {**sample_notes(), "output_path": str(outside / "notes.docx")})
    _report(binding, note, ref, "completed")
    answer = message(binding, turn, ["[Project](project.txt)"], "final_answer")
    finish(binding, turn)
    anchors = [local, note, answer]
    rows = invoke(LIST_OUTPUTS, **scope, anchors=anchors)["outputs"]
    assert [(item["anchor"], item["display_name"]) for item in rows[:2]] == [(0, "project.txt"), (1, "notes.docx")]
    originals = host.original_outputs
    events = originals._get(scope["conversation_id"], [item["output_ref"] for item in rows[:2]])
    return scope, anchors, [events[item["output_ref"]] for item in rows[:2]]


def test_additional_notes_do_not_change_project_codec_or_block_adjacent_cards(native, tmp_path, monkeypatch):
    host, _, invoke, _ = native
    scope, anchors, (project, note) = _mixed_originals(native, tmp_path)
    assert project["kind"] == "original.created" and "additional_note_operation" not in project["payload"]
    assert note["kind"] == "original.additional-note.created" and note["payload"]["additional_note_operation"] == "export"
    get = host.original_outputs._get

    def mixed_events(conversation, refs):
        events = get(conversation, refs)
        if note["event_id"] in events:
            events[note["event_id"]] = bad
        return events

    monkeypatch.setattr(host.original_outputs, "_get", mixed_events)
    for bad in ({**note, "kind": "original.created"},
                {**note, "payload": {**note["payload"], "additional_note_operation": None}},
                {**note, "payload": {**note["payload"], "additional_note_operation": "other"}}):
        rows = invoke(LIST_OUTPUTS, **scope, anchors=anchors)["outputs"]
        assert rows and {item["output_ref"] for item in rows} == {project["event_id"]}
        with pytest.raises(FrameworkError, match="engineering_original_denied"):
            invoke(OPEN_OUTPUT, **scope, output_ref=note["event_id"], admission_ref=uuid4().hex)


def test_additional_write_grant_delivers_real_note_editions_and_only_their_originals(native, tmp_path, monkeypatch):
    host, gateway, invoke, session = native
    project, outside = tmp_path / "project", tmp_path / "external notes"
    project.mkdir()
    outside.mkdir()
    (project / "source.png").write_bytes(PNG)
    historical = outside / "historical.docx"
    historical.write_bytes(b"pre-existing file")
    scope, binding = session(project)
    turn = start(binding)
    grant_ref = _grant_directory(native, scope, binding, turn, outside)
    assert binding.authorize("tool", REFS["notes_export"], {**sample_notes(), "output_path": str(historical)}) is False
    generic = create_file(host, binding, turn, str(outside / "generic.txt"))
    converted, ref = _call_notes(host, binding, turn, "convert", {
        "sources": [{"path": "source.png"}], "output_path": str(outside / "intermediate.docx"),
    })
    _report(binding, converted, ref, "completed")
    review = {"title": "Review", "review_items": [{"kind": "unclear", "location": "Page 1", "text": "Check the figure."}]}
    for name, arguments in (("clean.docx", sample_notes()), ("review.docx", review)):
        anchor, ref = _call_notes(host, binding, turn, "export", {**arguments, "output_path": str(outside / name)})
        _report(binding, anchor, ref, "completed")
    answer = message(binding, turn, [f"[Old](<{historical.as_posix()}>) [Other](<{(outside / 'generic.txt').as_posix()}>)"],
                     "final_answer")
    finish(binding, turn)
    anchors = [generic, converted, answer]
    listed = invoke(LIST_OUTPUTS, **scope, anchors=anchors)
    assert [(row["anchor"], row["display_name"], row["delivery"]) for row in listed["outputs"]] == [
        (1, "intermediate.docx", False), (2, "clean.docx", True), (2, "review.docx", True),
    ]
    assert historical.read_bytes() == b"pre-existing file"
    assert host.attachments.owner._state(scope["conversation_id"]).records == {}
    for name, text in (("clean.docx", sample_notes()["title"]), ("review.docx", "Check the figure.")):
        row = next(row for row in listed["outputs"] if row["display_name"] == name)
        contents = (outside / name).read_bytes()
        lookup = {**scope, "attachment_id": row["output_ref"], "original": True}
        assert row["size_bytes"] == len(contents) <= MAX_READ_BYTES
        chunk = invoke(VISUAL, **lookup, offset=0)
        assert chunk["sha256"] == sha256(contents).hexdigest()
        assert b64decode(chunk["bytes_base64"]) == contents
        with ZipFile(BytesIO(contents)) as doc:
            assert doc.testzip() is None and text.encode() in doc.read("word/document.xml")

    clean = outside / "clean.docx"
    output = next(row["output_ref"] for row in listed["outputs"] if row["display_name"] == clean.name)
    lookup = {**scope, "attachment_id": output, "original": True}
    preview = invoke(PREVIEW, **lookup, max_bytes=9)
    assert preview["truncated"] and b64decode(preview["bytes_base64"]) == clean.read_bytes()[:9]
    target = {**scope, "output_ref": output}
    admission = uuid4().hex
    calls, prior = [], gateway.request

    def dispatch(**request):
        envelope = request["payload"]
        action, body = envelope.get("action"), envelope.get("payload")
        if action not in {"engineering.original.reveal", "engineering.original.open"}:
            return prior(**request)
        if action.endswith(".open"):
            assert body["target"] == target and body["admission_ref"] == admission
            body = body["original"]
        assert Path(body["project_root"]) == outside and body["relative_file"] == clean.name
        assert body["sha256"] == sha256(clean.read_bytes()).hexdigest()
        with pytest.raises(PermissionError), clean.open("r+b"):
            pytest.fail("the additional original was not pinned through native dispatch")
        calls.append(action)
        return {"status": "dispatched"}

    monkeypatch.setattr(gateway, "request", dispatch)
    assert invoke(OPEN_OUTPUT, **target, admission_ref=admission) == {"status": "dispatched"}
    assert invoke(REVEAL_OUTPUT, **target) == {"status": "dispatched"}

    follow = start(binding)
    unrelated = message(binding, follow, [f"[Old result](<{clean.as_posix()}>)"])
    finish(binding, follow)
    assert invoke(LIST_OUTPUTS, **scope, anchors=[unrelated]) == {"outputs": []}
    assert invoke(LIST_OUTPUTS, **scope, anchors=anchors) == listed

    another = invoke("conversation.framework.session.create", project_id=scope["project_id"],
                     mutation_id=uuid4().hex, title="Second note session", permission_mode="full")["session"]
    other = {**scope, "conversation_id": another["session"]["conversation_id"]}
    other_binding = invoke("llm.interactive.model_options", **other)
    other_turn = start(other_binding)
    assert _grant_directory(native, other, other_binding, other_turn, outside) != grant_ref
    finish(other_binding, other_turn)
    assert invoke(LIST_OUTPUTS, **other, anchors=anchors) == {"outputs": []}
    with pytest.raises(FrameworkError, match="engineering_original_denied"):
        invoke(OPEN_OUTPUT, **other, output_ref=output, admission_ref=uuid4().hex)
    with pytest.raises(FrameworkError, match="engineering_original_denied"):
        invoke(VISUAL, **other, attachment_id=output, original=True, offset=0)
    assert calls == ["engineering.original.open", "engineering.original.reveal"]


def test_additional_note_directory_is_not_delegated_with_the_note_tool(native, tmp_path):
    host, _, _, session = native
    project, outside = tmp_path / "project", tmp_path / "outside"
    project.mkdir()
    outside.mkdir()
    scope, binding = session(project)
    turn = start(binding)
    grant = _grant_directory(native, scope, binding, turn, outside)
    ref = REFS["notes_export"]
    path = outside / "unavailable.docx"
    arguments = {**sample_notes(), "output_path": str(path)}
    assert binding.authorize("tool", ref, arguments) is True
    assert host.additional_directory_grants(binding, access="write") == (grant,)
    admitted = []

    def launch(child, request):
        receipt = {"request_id": request.request_id, "request_sha256": "a" * 64, "action": "start",
                   "disposition": "accepted", "model_option_ref": MODEL, "text": request.text,
                   "turn_id": uuid4().hex, "turn_epoch": uuid4().hex}
        child.append_event(uuid4().hex, "turn.command", receipt)
        child.transition(receipt["turn_id"], "queued")
        child.append_event(uuid4().hex, "turn.state", {**turn_keys(receipt), "state": "queued"})
        admitted.append(child)
        return receipt

    host.execute_agent_effect(binding, turn["turn_id"], uuid4().hex,
        {"action": "spawn", "text": "Check the note directory fence", "tool_refs": [ref]}, launch=launch)
    [child] = admitted
    assert child.authorize("tool", ref, {**arguments, "output_path": "inside.docx"}) is True
    assert child.authorize("tool", ref, arguments) is False
    assert host.additional_directory_grants(child, access="write") == ()
    assert not path.exists()


@pytest.mark.parametrize("change", ["modified", "same_name", "root", "revoked"])
def test_additional_note_output_stops_working_after_file_or_grant_changes(native, tmp_path, change):
    host, gateway, invoke, session = native
    project, outside = tmp_path / "project", tmp_path / "outside"
    project.mkdir()
    outside.mkdir()
    scope, binding = session(project)
    turn = start(binding)
    path = outside / "clean.docx"
    arguments = {**sample_notes(), "output_path": str(path)}
    if change == "revoked":
        read_grant = _grant_directory(native, scope, binding, turn, outside, access="read")
        assert binding.authorize("tool", REFS["notes_export"], arguments) is False
    grant = _grant_directory(native, scope, binding, turn, outside)
    anchor, ref = _call_notes(host, binding, turn, "export", arguments)
    _report(binding, anchor, ref, "completed")
    answer = message(binding, turn, ["The document is ready."], "final_answer")
    finish(binding, turn)
    [output] = invoke(LIST_OUTPUTS, **scope, anchors=[answer])["outputs"]
    assert output["delivery"] is True
    file_ref = output["output_ref"]
    content = path.read_bytes()
    if change == "modified":
        path.write_bytes(content + b"modified")
    elif change == "same_name":
        saved = path.stat()
        replacement = outside / "replaced.docx"
        replacement.write_bytes(content)
        os.utime(replacement, ns=(saved.st_atime_ns, saved.st_mtime_ns))
        os.replace(replacement, path)
        observed = path.stat()
        assert (observed.st_size, observed.st_mtime_ns) == (saved.st_size, saved.st_mtime_ns)
        assert observed.st_ino != saved.st_ino
    elif change == "root":
        previous = outside.rename(tmp_path / "previous")
        outside.mkdir()
        (previous / path.name).rename(path)
    else:
        directories = invoke(LIST_ADDITIONAL_DIRECTORIES, **scope)
        current = invoke(REVOKE_ADDITIONAL_DIRECTORY, **scope, grant_ref=grant, expected_revision=directories["revision"])
        assert [(row["grant_ref"], row["access"]) for row in current["grants"]] == [(read_grant, "read")]

    def assert_disabled(reason):
        assert invoke(LIST_OUTPUTS, **scope, anchors=[anchor, answer]) == {"outputs": []}
        for operation, arguments in (
            (OPEN_OUTPUT, {"output_ref": file_ref, "admission_ref": uuid4().hex}),
            (REVEAL_OUTPUT, {"output_ref": file_ref}),
            (PREVIEW, {"attachment_id": file_ref, "original": True}),
            (VISUAL, {"attachment_id": file_ref, "original": True, "offset": 0}),
        ):
            with pytest.raises(FrameworkError, match="engineering_original_" + reason):
                invoke(operation, **scope, **arguments)

    assert_disabled("denied" if change == "revoked" else "unavailable")
    if change == "revoked":
        new_turn = start(binding)
        assert _grant_directory(native, scope, binding, new_turn, outside) != grant
        finish(binding, new_turn)
        assert_disabled("denied")
        assert path.read_bytes() == content
    assert not any(action.startswith("engineering.original.") for action, _ in gateway.requests)
