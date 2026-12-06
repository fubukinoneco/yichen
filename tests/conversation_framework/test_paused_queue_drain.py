"""Cold direct sessions retain history but never resume old work."""

import json
from pathlib import Path
import subprocess
import sys
from time import monotonic

import httpx
import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE
from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event
from tests.fixtures import rel022_conversation_sources as source
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


QUEUE = "llm.interactive.queue."
TURN = "llm.interactive.turn."
RECOVERED = "conversation.framework.reopened_without_execution"
ROOT = Path(__file__).resolve().parents[2]
W22T06 = ROOT / ".validation/w22t06/e/tree"
W22T06_MANIFEST = ROOT / "build/yichen-0.2.2-w22t06/program/yichen-release-manifest.json"
W22T06_MANIFEST_SHA = "ebd87292c6b797e3afb9844a0db5cff9653b7deab99c5a9e91040ba2885ff140"


@pytest.mark.parametrize("turn_state,effect_state,paused,operation", [
    pytest.param("running", None, False, "start", id="running"),
    pytest.param("cancelling", None, True, "queue", id="cancelling"),
    pytest.param("waiting_approval", None, False, "start", id="waiting-approval"),
    pytest.param("running", "dispatching", False, "queue", id="dispatching-effect"),
    pytest.param("unknown", "unknown", True, "start", id="unknown-effect"),
])
def test_reopened_queue_discards_execution_without_rewriting_history(
    tmp_path, monkeypatch, turn_state, effect_state, paused, operation,
):
    with source.opened(tmp_path) as old:
        seeded = source.seed_direct_cold_history(old, turn_state=turn_state, effect_state=effect_state, paused=paused)
    _assert_reopened(tmp_path, monkeypatch, seeded, operation)


def test_exact_w22t06_direct_history_opens_without_replay(tmp_path, monkeypatch):
    if not W22T06.is_dir() or not W22T06_MANIFEST.is_file():
        pytest.skip("requires retained W22T06 source and release manifest")
    result = subprocess.run(
        [sys.executable, "-IB", str(Path(source.__file__)), str(W22T06), str(W22T06_MANIFEST), W22T06_MANIFEST_SHA,
         str(tmp_path), "direct-cold-queue"], cwd=tmp_path, text=True, encoding="utf-8", capture_output=True, timeout=60,
    )
    assert result.returncode == 0, result.stderr
    _assert_reopened(tmp_path, monkeypatch, json.loads(result.stdout), "start")


def _assert_reopened(tmp_path, monkeypatch, seeded, operation):
    scope, old_turn, receipts = seeded["scope"], seeded["turn"], seeded["receipts"]
    effect, approval, revision = seeded["effect"], seeded["approval"], seeded["revision"]
    turn_state, effect_state = seeded["turn_state"], seeded["effect_state"]
    history = tmp_path / "data" / "conversation_framework" / "history" / scope["conversation_id"] / "events.jsonl"
    old_bytes = history.read_bytes()

    def respond(request):
        assert request.url.path == "/v1/chat/completions"
        return httpx.Response(200, json={"choices": [{"message": {"content": "Sent once."}, "finish_reason": "stop"}]})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as host:
        def native(operation, *, failure=None, **payload):
            reply = _call(host.sidecar, NATIVE_INVOKE,
                          {**source.IDENTITY, "operation": operation, "payload": {**scope, **payload}})
            assert reply.failure == (None if failure is None else (failure, False)), (operation, reply.failure)
            return reply.completed

        for receipt in receipts:
            assert native(QUEUE + "receipt", request_id=receipt["request_id"]) == {"receipt": receipt}
        assert history.read_bytes() == old_bytes  # Receipt lookup stays read-only on cold open.

        idle = {"revision": revision + 1, "paused": False, "entries": []}
        framework = host.sidecar._interactive_framework
        store = framework._history
        with monkeypatch.context() as patch:
            if effect_state == "unknown":
                # Exercise the real paged reader with effect transitions split across pages.
                original_read = store.read
                patch.setattr(store, "read", lambda uid, *, after_sequence=0: original_read(
                    uid, after_sequence=after_sequence, limit=2))
            assert native(QUEUE + "list") == idle

        old_count = len(old_bytes.splitlines())
        page = native(source.READ, after_sequence=old_count)
        assert not page["tail_incomplete"] and not page["has_more"] and page["queue"] == idle
        events = page["events"]
        assert [event["payload"] for event in events if event["kind"] == "queue.state"] == [idle]
        assert [event["payload"] for event in events if event["kind"] == "effect.state"] == ([] if effect is None else [
            {**effect, "state": "resolved", "physical_outcome": "unknown", "result_delivery": "unconfirmed",
             "code": RECOVERED}])
        expected_turns = [] if turn_state == "unknown" else [{**old_turn,
            "state": "interrupted" if turn_state == "waiting_approval" else "unknown", "code": RECOVERED}]
        assert [event["payload"] for event in events if event["kind"] == "turn.state"] == expected_turns
        if approval is not None:
            assert [event["payload"] for event in events if event["kind"] == "approval.resolved"] == [
                {**approval, **old_turn, "status": "expired"}]
            native(source.PREFIX + "approval.resolve", decision="approve", **approval,
                   failure=source.PREFIX + "approval_denied")
        native(QUEUE + "start", request_id=source.uid(), expected_revision=idle["revision"],
               entry_id=receipts[0]["entry_id"], failure="llm.interactive.queue_entry_missing")
        assert not host.calls and not store.pending_effects(scope["conversation_id"])
        assert history.read_bytes().startswith(old_bytes)

        if effect is not None:
            with framework.invocation({**source.IDENTITY, "operation": source.READ, "payload": scope}):
                binding = framework.issue_binding(**scope)
                assert binding.authorize("context.compact", None, None) is True

        if turn_state == "cancelling":
            # A same-generation settlement still cannot pause an empty queue.
            with framework.invocation({**source.IDENTITY, "operation": source.READ, "payload": scope}):
                binding = framework.issue_binding(**scope)
                binding.append_event(source.uid(), "queue.state", queue_event(idle, [], paused=True))
            idle = {**idle, "revision": idle["revision"] + 1}
            assert native(QUEUE + "list") == idle

        request = dict(request_id=source.uid(), text="Fresh message after reopen")
        receipt = native(TURN + operation, **request)
        assert receipt["turn_epoch"] != old_turn["turn_epoch"] and receipt["turn_id"] != old_turn["turn_id"]
        assert native(TURN + operation, **request) == receipt
        cursor, deadline, activations = page["next_sequence"], monotonic() + 10, []
        while monotonic() < deadline:
            page = native(source.READ, after_sequence=cursor, wait_ms=250)
            cursor = page["next_sequence"]
            assert not page["tail_incomplete"]
            activations.extend(event["payload"]["activated"] for event in page["events"]
                               if event["kind"] == "queue.state" and "activated" in event["payload"])
            terminals = [event["payload"]["state"] for event in page["events"]
                         if event["kind"] == "turn.state" and event["payload"].get("turn_id") == receipt["turn_id"]
                         and event["payload"]["state"] in {"completed", "failed", "unknown", "interrupted"}]
            if terminals:
                assert terminals == ["completed"]
                break
        else:
            pytest.fail("The first post-restart turn did not complete")
        assert activations == ([] if operation == "start" else [
            {key: receipt[key] for key in ("turn_id", "turn_epoch")}])
        final_queue = {**idle, "revision": idle["revision"] + (2 if operation == "queue" else 0)}
        assert native(QUEUE + "list") == final_queue
        assert len(host.calls) == 1 and request["text"].encode() in host.calls[0].content
        assert b"Old pending" not in host.calls[0].content

    after = history.read_bytes()
    with source.opened(tmp_path) as reopened:
        page = reopened.call(source.READ, {**scope, "after_sequence": len(after.splitlines())})
        assert page["events"] == [] and not page["tail_incomplete"] and page["queue"] == final_queue
    assert history.read_bytes() == after
