from pathlib import Path
from time import monotonic_ns
from types import SimpleNamespace
from uuid import uuid4
import os

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.engineering_files import file_digest
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.original_outputs import LIST_OUTPUTS, REVEAL_OUTPUT
from core.yichen_llm_workbench.v2.agent_runtime.timeline import PhysicalTiming, segment_event_id

from .test_conversation_engineering import REFS, _physical, native
from .test_conversation_framework import start


pytestmark = pytest.mark.skipif(os.name != "nt", reason="Windows original-object path")


def create_output(native, root):
    host, _, invoke, session = native
    root.mkdir()
    (root / "with spaces").mkdir()
    scope, binding = session(root)
    path = root / "with spaces" / "result.txt"
    assert invoke(LIST_OUTPUTS, **scope) == {"outputs": []}
    turn = start(binding)
    source = create_file(host, binding, turn, "with spaces/result.txt")
    final = message(binding, turn, ["[结果](<with spaces/", "result.txt>)"])
    finish(binding, turn)
    [output] = invoke(LIST_OUTPUTS, **scope, anchors=[final])["outputs"]
    assert output == {"anchor": 0, "delivery": True, "output_ref": output["output_ref"], "display_name": path.name,
                      "size_bytes": len(b"created original\n")}
    return scope, output["output_ref"], path, [source, final]


def turn_keys(turn):
    return {key: turn[key] for key in ("turn_id", "turn_epoch")}


def create_file(host, binding, turn, name):
    logical, attempt = uuid4().hex, uuid4().hex
    keys = turn_keys(turn)
    ident = {"item_id": logical, "item_type": "tool_call", "call_id": logical, "descriptor_ref": REFS["write_text"]}
    binding.append_event(uuid4().hex, "item.started", {**keys, **ident})
    clock = PhysicalTiming.tool(logical, attempt, keys["turn_id"], keys["turn_epoch"])
    token = "attempt-" + attempt
    binding.append_event(segment_event_id(clock.marker), "effect.state",
                         {**keys, "effect_id": token, "state": "dispatching", "timing": [clock.marker]})
    started = monotonic_ns()
    written = _physical(host, binding, turn, REFS["write_text"], {
        "path": name, "expected_sha256": None, "content": "created original\n",
    }, attempt=token)
    assert written.payload["created"] is True and "output_ref" not in written.payload
    clock.observe(started, monotonic_ns())
    fact = clock.settle("succeeded")
    binding.append_event(segment_event_id(fact), "effect.state", {**keys, "effect_id": token, "state": "observed", "timing": [fact]})
    binding.append_event(uuid4().hex, "tool.state", {**keys, "effect_id": logical, "descriptor_ref": REFS["write_text"], "state": "completed"})
    return {**keys, "kind": "tool", "item_id": logical}


def message(binding, turn, parts, channel=None, complete=True):
    keys, uid = turn_keys(turn), uuid4().hex
    common = {**keys, "item_id": uid, "item_type": "assistant_message", **({"channel": channel} if channel else {})}
    binding.append_event(uuid4().hex, "item.started", common)
    for index, part in enumerate(parts):
        binding.append_event(uuid4().hex, "item.completed", {**common, "text": part, "part_index": index,
            "complete": complete and index + 1 == len(parts)})
    return {**keys, "kind": "message", "item_id": uid}


def finish(binding, turn, state="completed"):
    binding.transition(turn["turn_id"], state)
    binding.append_event(uuid4().hex, "turn.state", {**turn_keys(turn), "state": state})


def test_confirmed_owner_write_reveals_only_the_original_without_copy(native, tmp_path, monkeypatch):
    host, gateway, invoke, session = native
    root = tmp_path / "project"
    scope, ref, path, _ = create_output(native, root)
    original_request = gateway.request
    callback_paths = []

    def request(**message):
        payload = message["payload"]
        if payload.get("action") != "engineering.original.reveal":
            return original_request(**message)
        assert (payload["owner_person_id"], payload["subject_id"], payload["workspace_id"], payload["identity_epoch"]) == (
            "local-person", "native-engineering-test", "workspace", "fixture")
        body = payload["payload"]
        assert set(body) == {"project_root", "relative_file", "sha256", "size_bytes", "expires_at_unix_ms"}
        target = Path(body["project_root"]) / body["relative_file"]
        assert target == path and body["sha256"] == file_digest(target.read_bytes())
        with pytest.raises(PermissionError), target.open("r+b"):
            pytest.fail("the reveal callback did not retain the original's read-only pin")
        callback_paths.append(target)
        return {"status": "dispatched"}

    monkeypatch.setattr(gateway, "request", request)
    assert invoke(REVEAL_OUTPUT, **scope, output_ref=ref) == {"status": "dispatched"}
    assert callback_paths == [path]
    assert list(root.rglob("*.txt")) == [path]
    assert host.attachments.owner._state(scope["conversation_id"]).records == {}
    with pytest.raises(FrameworkError, match="engineering_original_request_invalid"):
        invoke(REVEAL_OUTPUT, **scope, output_ref=ref, path=str(path))
    other, _ = session(None)
    with pytest.raises(FrameworkError, match="engineering_original_denied"):
        invoke(REVEAL_OUTPUT, **other, output_ref=ref)
    assert invoke(LIST_OUTPUTS, **other) == {"outputs": []}
    assert callback_paths == [path]


def test_original_reference_rejects_same_bytes_replacement_and_grant_revocation(native, tmp_path):
    _, gateway, invoke, _ = native
    scope, ref, path, anchors = create_output(native, tmp_path / "project")
    info = path.stat()
    replacement = path.with_name("replacement.txt")
    replacement.write_bytes(path.read_bytes())
    os.utime(replacement, ns=(info.st_atime_ns, info.st_mtime_ns))
    os.replace(replacement, path)
    with pytest.raises(FrameworkError, match="engineering_original_unavailable"):
        invoke(REVEAL_OUTPUT, **scope, output_ref=ref)
    assert not any(action == "engineering.original.reveal" for action, _ in gateway.requests)

    [project] = invoke("conversation.framework.project.list", cursor=None)["projects"]
    invoke("conversation.framework.project.directory.update", project_id=scope["project_id"],
           mutation_id=uuid4().hex, expected_revision=project["revision"], retain_grant_refs=[], directory_selection_refs=[])
    assert invoke(LIST_OUTPUTS, **scope, anchors=anchors) == {"outputs": []}
    with pytest.raises(FrameworkError, match="engineering_original_denied"):
        invoke(REVEAL_OUTPUT, **scope, output_ref=ref)
    assert path.read_bytes() == b"created original\n"


def test_attribution_survives_reopen_without_upgrading_progress_or_other_turns(native, tmp_path):
    host, gateway, invoke, session = native
    root = tmp_path / "project"
    root.mkdir()
    scope, binding = session(root)
    turn = start(binding)
    draft = create_file(host, binding, turn, "draft.txt")
    delivered = create_file(host, binding, turn, "final.txt")
    progress = message(binding, turn, ["[草稿](draft.txt)"], "commentary")
    superseded = message(binding, turn, ["[早先回答](draft.txt)"], "final_answer")
    binding.append_event(uuid4().hex, "turn.state", {**turn_keys(turn), "state": "waiting_model"})
    partial = message(binding, turn, ["[不完整](draft.txt)"], "final_answer", complete=False)
    final = message(binding, turn, [r"普通文字 draft.txt；`[示例](draft.txt)`" + "\n",
        "[仅此交付](<" + (root / "final.txt").as_posix() + ">) [同一个](./final.txt)\n"
        "[未核验](missing.txt) [外部](https://example.org/draft.txt) [越界](../draft.txt) [不是文件](draft.txt/)\n"
        "```md\n[不交付](draft.txt)\n```"], "final_answer")
    anchors = [draft, delivered, progress, superseded, partial, final]
    before = invoke(LIST_OUTPUTS, **scope, anchors=anchors)
    assert [row["delivery"] for row in before["outputs"]] == [False] * 5
    finish(binding, turn)
    follow = start(binding)
    unrelated = message(binding, follow, ["[过往文件](final.txt)"])
    finish(binding, follow)
    anchors += [unrelated, {**final, "turn_epoch": follow["turn_epoch"]}, {**final, "item_id": uuid4().hex}]
    expected = [(0, "draft.txt", False), (1, "final.txt", False), (2, "draft.txt", False),
                (3, "draft.txt", False), (5, "final.txt", True)]
    def check(rows):
        assert [(r["anchor"], r["display_name"], r["delivery"]) for r in rows["outputs"]] == expected
        assert rows["outputs"][1]["output_ref"] == rows["outputs"][-1]["output_ref"]
    rendered = invoke(LIST_OUTPUTS, **scope, anchors=anchors)
    check(rendered)
    assert invoke(LIST_OUTPUTS, **scope) == {"outputs": []}
    public = invoke("llm.interactive.events.read", **scope)
    assert all("original." not in e["kind"] and "root_path" not in e["payload"] for e in public["events"])
    host.close()
    reopened = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources"),
        model_options=lambda: (), tool_options=lambda: (), gateway=gateway, enable_plugin_mcp=False)
    try:
        args = {**scope, "anchors": anchors}
        with reopened.invocation({"owner_person_id": "local-person", "subject_id": "native-engineering-test",
                "workspace_id": "workspace", "identity_epoch": "fixture", "operation": LIST_OUTPUTS, "payload": args}):
            assert reopened.dispatch(LIST_OUTPUTS, args) == rendered
            assert reopened.dispatch(LIST_OUTPUTS, {**scope, "anchors": [final]})["outputs"] == [
                {**rendered["outputs"][-1], "anchor": 0}]
    finally:
        reopened.close()


def test_failed_turn_and_unproved_physical_write_never_deliver(native, tmp_path):
    host, _, invoke, session = native
    root = tmp_path / "project"
    root.mkdir()
    scope, binding = session(root)
    turn = start(binding)
    source = create_file(host, binding, turn, "draft.txt")
    untied = _physical(host, binding, turn, REFS["write_text"], {
        "path": "external.txt", "expected_sha256": None, "content": "no source effect"})
    assert untied.payload["created"]
    answer = message(binding, turn, ["[草稿](draft.txt) [无来源](external.txt)"])
    finish(binding, turn, "failed")
    rows = invoke(LIST_OUTPUTS, **scope, anchors=[source, answer])["outputs"]
    assert [(row["display_name"], row["delivery"]) for row in rows] == [("draft.txt", False)] * 2


def test_optional_record_failure_cannot_turn_a_verified_file_write_into_a_retry(native, tmp_path, monkeypatch):
    host, _, invoke, session = native
    root = tmp_path / "project"
    root.mkdir()
    scope, binding = session(root)
    turn = start(binding)
    def unavailable(*_):
        raise OSError("private index unavailable")
    monkeypatch.setattr(host.original_outputs, "_put", unavailable)
    source = create_file(host, binding, turn, "result.txt")
    answer = message(binding, turn, ["[交付](result.txt)"])
    finish(binding, turn)
    assert (root / "result.txt").read_bytes() == b"created original\n"
    assert invoke(LIST_OUTPUTS, **scope, anchors=[source, answer]) == {"outputs": []}
    assert not (host.root / "original-output-refs").exists()
