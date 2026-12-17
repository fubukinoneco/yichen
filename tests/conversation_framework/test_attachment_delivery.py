from base64 import b64decode
from contextlib import closing
from hashlib import sha256
import os
from struct import pack
from time import monotonic_ns
from types import SimpleNamespace
from uuid import uuid4
from zlib import compress, crc32

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.native_host import NativeConversationHost
from core.yichen_llm_workbench.v2.agent_runtime.contracts import READ_EVENTS
from core.yichen_llm_workbench.v2.agent_runtime.timeline import PhysicalTiming, segment_event_id
from core.yichen_llm_workbench.v2.contracts import ArtifactRef
from core.yichen_llm_workbench.v2.sequence_external_transport import _declaration, is_sequence_chart_ref
from core.yichen_llm_workbench.v2.tool_artifacts import CanonicalArtifactCommitReadback
from tests.yichen_llm_workbench.test_conversation_engineering import native
from tests.yichen_llm_workbench.test_conversation_framework import start
from tests.yichen_llm_workbench.test_conversation_original_outputs import create_output, message, turn_keys


ATTACH = "conversation.framework.attachment."


def _long_png():
    def chunk(kind, body):
        return pack(">I", len(body)) + kind + body + pack(">I", crc32(kind + body))

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", pack(">IIBBBBB", 24, 6000, 8, 0, 0, 0, 0))
            + chunk(b"IDAT", compress(b"\0" * (25 * 6000))) + chunk(b"IEND", b""))


def _commit_proof(data, attempt):
    fingerprint = sha256(data).hexdigest()
    return CanonicalArtifactCommitReadback.create(
        attempt_ref=attempt, attachment_ref=uuid4().hex, source_sha256=fingerprint,
        source_media_type="image/png", source_size_bytes=len(data),
        artifact=ArtifactRef(artifact_ref="artifact-" + uuid4().hex, sha256=fingerprint,
                             media_type="image/png", size_bytes=len(data)),
        commit_receipt_ref="commit-" + uuid4().hex, committed=True, read_back_verified=True,
    )


def _attempt(binding, turn):
    keys = turn_keys(turn)
    physical = uuid4().hex
    attempt = "attempt-" + physical
    clock = PhysicalTiming.tool(uuid4().hex, physical, keys["turn_id"], keys["turn_epoch"])
    binding.append_event(segment_event_id(clock.marker), "effect.state", {**keys, "effect_id": attempt,
                         "state": "dispatching", "timing": [clock.marker]})
    started = monotonic_ns()

    def settle(outcome):
        clock.observe(started, monotonic_ns())
        fact = clock.settle(outcome)
        binding.append_event(segment_event_id(fact), "effect.state", {**keys, "effect_id": attempt,
                             "state": "observed", "timing": [fact]})

    return attempt, clock.marker, settle


def _final(binding, turn, text, *, state="completed"):
    anchor = message(binding, turn, [text], "final_answer")
    terminal = uuid4().hex
    binding.transition(turn["turn_id"], state)
    binding.append_event(terminal, "turn.state", {**turn_keys(turn), "state": state,
                         **({"final_item_id": anchor["item_id"]} if state == "completed" else {})})
    return {**turn_keys(turn), "item_id": anchor["item_id"], "terminal_event_id": terminal}


def test_generated_attachment_delivery_uses_exact_completed_turn_and_survives_paged_cold_read(native, tmp_path, monkeypatch):
    host, gateway, invoke, session = native
    descriptor, = (ref for ref in _declaration()[2] if is_sequence_chart_ref(ref))
    gateway.extra_tool_refs = (descriptor,)
    scope, binding = session(None)
    other, other_binding = session(None)
    data = _long_png()
    turn = start(binding)
    attempt, segment, settle = _attempt(binding, turn)
    first, second = _commit_proof(data, attempt), _commit_proof(data, attempt)

    def publish(proof, name, bound=binding):
        return host.publish_sequence_artifact(bound, descriptor, proof, name, data)

    with pytest.raises(FrameworkError, match="sequence_artifact_proof_denied"):
        publish(first, "wrong_owner.png", other_binding)
    with pytest.raises(FrameworkError, match="sequence_artifact_proof_denied"):
        publish(_commit_proof(data, "attempt-" + uuid4().hex), "wrong_attempt.png")
    rows = [publish(first, "z_first.png"), publish(second, "a_second.png")]
    assert publish(first, "z_first.png") == rows[0]
    saved = host.attachments.owner._state(scope["conversation_id"]).records[rows[0]["id"]]
    assert saved["generated_receipt_ref"] == first.commit_receipt_ref
    assert saved["generated_origin"] == {**scope, "owner_epoch": binding.owner_epoch, **turn_keys(turn),
        "tool_effect_id": segment["tool_effect_id"], "tool_timing_id": segment["segment_id"],
        "attempt_ref": attempt, "attachment_ref": first.attachment_ref, "proof_sha256": first.proof_sha256}
    settle("succeeded")

    attempt, _, settle = _attempt(binding, turn)
    publish(_commit_proof(data, attempt), "failed_effect.png")
    settle("failed")
    final = _final(binding, turn, "The figures are ready.")  # No Markdown or artifact names.
    later = start(binding)
    attempt, _, settle = _attempt(binding, later)
    publish(_commit_proof(data, attempt), "failed_turn.png")
    settle("succeeded")
    failed = _final(binding, later, "Failed.", state="failed")
    next_turn = _final(binding, start(binding), "Done without outputs.")

    cursor, timeline = 0, []
    while True:
        page = invoke(READ_EVENTS, **scope, after_sequence=cursor, limit=2)
        timeline.extend(page["events"])
        cursor = page["next_sequence"]
        if not page["has_more"]:
            break
    assert [event["sequence"] for event in timeline] == list(range(1, cursor + 1))
    end = next(event for event in timeline if event["event_id"] == final["terminal_event_id"])
    assert end["payload"] == {**turn_keys(turn), "state": "completed", "final_item_id": final["item_id"]}

    query = {**scope, "delivery_anchors": [failed, next_turn, {**final, "item_id": uuid4().hex},
        {**final, "turn_epoch": next_turn["turn_epoch"]}, {**final, "terminal_event_id": next_turn["terminal_event_id"]}, final]}
    expected = {"deliveries": [{"anchor": 5, "attachments": [
        {**row, "width": 24, "height": 6000, "media_ref": "artifact:" + proof.source_sha256}
        for row, proof in zip(rows, (first, second), strict=True)]}]}
    assert invoke(ATTACH + "list", **query) == expected
    assert invoke(ATTACH + "list", **other, delivery_anchors=[final]) == {"deliveries": []}
    raw = invoke(ATTACH + "visual_preview", **scope, attachment_id=rows[0]["id"], offset=0)
    assert b64decode(raw["bytes_base64"]) == data
    assert raw["sha256"] == first.source_sha256

    host.close()
    with closing(NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources"),
                                       model_options=lambda: (), tool_options=lambda: (), gateway=gateway,
                                       enable_plugin_mcp=False)) as reopened:
        ledger = reopened.attachments.owner._history
        read = ledger.read
        monkeypatch.setattr(ledger, "read", lambda cid, *, after_sequence: read(cid, after_sequence=after_sequence, limit=1))
        args = {"owner_person_id": "local-person", "subject_id": "native-engineering-test", "workspace_id": "workspace",
                "identity_epoch": "reopened", "operation": ATTACH + "list", "payload": query}
        with reopened.invocation(args):
            assert reopened.dispatch(ATTACH + "list", query) == expected
            reopened.attachments.owner.remove(scope["conversation_id"], request_id=uuid4().hex, attachment_id=rows[0]["id"])
            [group] = reopened.dispatch(ATTACH + "list", query)["deliveries"]
            assert group == {"anchor": 5, "attachments": expected["deliveries"][0]["attachments"][1:]}


@pytest.mark.skipif(os.name != "nt", reason="Windows original-object path")
def test_original_preview_reads_exact_proof_not_same_id_attachment(native, tmp_path):
    _, gateway, invoke, session = native
    scope, ref, original, _ = create_output(native, tmp_path / "project")
    other, _ = session(None)
    wrong = tmp_path / "unrelated.txt"
    wrong.write_bytes(b"unrelated attachment")
    gateway.selected = wrong
    item, = invoke(ATTACH + "select", **scope, request_id=uuid4().hex, limit=1)["items"]
    invoke(ATTACH + "add", **scope, request_id=ref, selection_ref=item["selection_ref"])

    preview = invoke(ATTACH + "preview", **scope, attachment_id=ref, original=True, max_bytes=7)
    assert preview["truncated"] and b64decode(preview["bytes_base64"]) == b"created"
    original_bytes = invoke(ATTACH + "visual_preview", **scope, attachment_id=ref, original=True, offset=0)
    assert not ({"path", "receipt"} & original_bytes.keys())
    assert b64decode(original_bytes["bytes_base64"]) == original.read_bytes() == b"created original\n"
    assert original_bytes["sha256"] == sha256(original.read_bytes()).hexdigest()
    ordinary = invoke(ATTACH + "preview", **scope, attachment_id=ref)
    assert b64decode(ordinary["bytes_base64"]) == wrong.read_bytes()
    with pytest.raises(FrameworkError, match="engineering_original_denied"):
        invoke(ATTACH + "preview", **other, attachment_id=ref, original=True)
    original.write_bytes(b"changed original\n")
    with pytest.raises(FrameworkError, match="engineering_original_unavailable"):
        invoke(ATTACH + "visual_preview", **scope, attachment_id=ref, original=True, offset=0)
