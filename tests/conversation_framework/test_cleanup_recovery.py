from time import monotonic

import httpx
import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_INVOKE
from tests.fixtures import rel022_conversation_sources as source
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


def _delete(row):
    return {**source.scope(row), "mutation_id": source.uid(), "expected_revision": row["revision"],
            "expected_owner_epoch": row["owner_epoch"]}


def test_cold_cleanup_isolates_a_failed_intent_in_the_same_project(tmp_path, monkeypatch):
    with source.opened(tmp_path) as old:
        project_id = old.cf("project.create", mutation_id=source.uid(), title="Shared project")["project"]["project_id"]
        damaged, healthy, peer = [old.cf("session.create", project_id=project_id, mutation_id=source.uid(),
                                 title=title, permission_mode="full")["session"] for title in ("Damaged", "Healthy", "Peer")]
        first, second = _delete(damaged), _delete(healthy)
        # The durable catalog orders mutations by their key on reopen.
        first["mutation_id"], second["mutation_id"] = sorted((first["mutation_id"], second["mutation_id"]),
            key=lambda mutation_id: old.host._mutation_key(old.host._native_actor, mutation_id))
        old.gateway.refuse_cleanup = True
        for request in (first, second):
            with pytest.raises(FrameworkError, match="deletion_result_unknown"):
                old.cf("session.delete", **request)

    # A malformed private usage archive is a local cleanup error, not a bad
    # mutation request or a failure of the conversation catalog writer.
    root = tmp_path / "data" / "conversation_framework"
    archive = root / "project-usage" / project_id / (first["conversation_id"] + ".usage.json")
    archive.parent.mkdir(parents=True)
    archive.write_bytes(b"{")
    attempts = []

    def gateway(*, operation, payload, **_):
        if operation == NATIVE_CALLBACK and payload["action"] == "browser.close_owned":
            attempts.append(payload["payload"]["conversation_id"])
            return {"closed": 0}
        return {"state": "unavailable"}

    def respond(_):
        return httpx.Response(200, json={"choices": [{"message": {"content": "Delivered."}, "finish_reason": "stop"}]})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as runtime:
        monkeypatch.setattr(runtime.sidecar._host_gateway, "request", gateway)

        def invoke(operation, /, **payload):
            return _call(runtime.sidecar, NATIVE_INVOKE, {**source.IDENTITY, "operation": operation, "payload": payload})

        def call(operation, /, **payload):
            result = invoke(operation, **payload)
            assert result.failure is None, (operation, result.failure)
            return result.completed

        def receipt(request):
            return call(source.PREFIX + "mutation.receipt", operation="session.delete", request=request)["status"]

        assert receipt(first) == receipt(second) == "unknown" and not attempts
        assert call(source.PREFIX + "session.list", project_id=project_id)["sessions"] == [peer]
        assert receipt(first) == "unknown" and receipt(second) == "committed"
        assert attempts == [first["conversation_id"], second["conversation_id"]]
        rejected = invoke("llm.interactive.turn.start", **source.scope(damaged), request_id=source.uid(), text="Hidden")
        assert rejected.failure == (source.PREFIX + "session_denied", False)
        fresh = call(source.PREFIX + "session.create", project_id=project_id, mutation_id=source.uid(),
                     title="Fresh", permission_mode="full")["session"]
        scope = source.scope(fresh)
        sent = call("llm.interactive.turn.start", **scope, request_id=source.uid(), text="Send while cleanup is deferred")
        assert sent["disposition"] == "accepted"
        cursor, deadline = 0, monotonic() + 15
        while monotonic() < deadline:
            page = call(source.READ, **scope, after_sequence=cursor, wait_ms=250)
            terminal = [event["payload"]["state"] for event in page["events"] if event["kind"] == "turn.state"
                        and event["payload"]["turn_id"] == sent["turn_id"]
                        and event["payload"]["state"] in {"completed", "failed", "unknown", "interrupted"}]
            if terminal:
                assert terminal == ["completed"]
                break
            cursor = page["next_sequence"]
        else:
            pytest.fail("the unrelated admitted turn did not settle")
        assert len(runtime.calls) == 1
        assert attempts == [first["conversation_id"], second["conversation_id"]]
        assert archive.read_bytes() == b"{"
        archive.unlink()
        closed = call(source.PREFIX + "session.delete", **first)
        assert closed["session"]["state"] == "closed" and receipt(first) == "committed"
        assert call(source.PREFIX + "session.delete", **first) == closed
        assert attempts == [first["conversation_id"], second["conversation_id"], first["conversation_id"]]
        assert not (root / "history" / first["conversation_id"]).exists()


@pytest.mark.parametrize("reason", ["revision_conflict", "session_busy"])
def test_delete_precondition_rejects_without_persisting_an_intent(tmp_path, reason):
    with source.opened(tmp_path) as lane:
        row = lane.cf("session.create", project_id=None, mutation_id=source.uid(), title="Keep me")["session"]
        delete = _delete(row)
        scope = source.scope(row)
        if reason == "revision_conflict":
            delete["expected_revision"] += 1
        else:
            with lane.host.invocation(lane.wire("llm.interactive.turn.start", {})):
                binding = lane.host.issue_binding(**scope)
                turn = {"turn_id": source.uid(), "turn_epoch": source.uid()}
                binding.append_event(source.uid(), "turn.command", {**turn, "request_id": source.uid(),
                    "request_sha256": "a" * 64, "action": "start", "disposition": "accepted"})
                binding.transition(turn["turn_id"], "queued")
                binding.transition(turn["turn_id"], "running")
                binding.append_event(source.uid(), "turn.state", {**turn, "state": "running"})

        catalog = lane.host.root / "directory.json"
        before = catalog.read_bytes()
        with pytest.raises(FrameworkError) as error:
            lane.cf("session.delete", **delete)
        assert error.value.code == source.PREFIX + reason
        assert catalog.read_bytes() == before
        assert lane.cf("session.list")["sessions"] == [row]
        assert not lane.gateway.actions
