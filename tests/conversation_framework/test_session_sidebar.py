from contextlib import closing
import json
from threading import Event
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import FrameworkError, schedule_control, schedule_dispatch
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.conversation_framework.schedule_dispatch import SCHEDULE_AUTHORIZE, SCHEDULE_EFFECT_CURRENT, SCHEDULE_POLL
from core.conversation_framework.session_sidebar import READ_SESSION_SIDEBAR
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_SCOPE = {"owner_person_id": "local-person", "subject_id": "local-principal", "workspace_id": "workspace",
          "identity_epoch": "test-identity"}


def _frame(operation, payload, **identity):
    return {**_SCOPE, **identity, "operation": operation, "payload": payload}


def _ref(session):
    return {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"],
            "owner_epoch": session["owner_epoch"]}


def _statuses(snapshot):
    return {row["conversation_id"]: row["status"] for row in snapshot["activity"]}


def test_five_live_native_conversations_include_a_new_scheduled_session_without_history_reads(tmp_path, monkeypatch):
    direct = [f"Untouched background turn {index}" for index in range(4)]
    scheduled = "Run from the scheduled source"
    started = {text: Event() for text in [*direct, scheduled]}
    release = {text: Event() for text in started}
    clock = SimpleNamespace(wall=600_000, steady=0)
    monkeypatch.setattr(schedule_control, "time_ns", lambda: clock.wall * 1_000_000)
    monkeypatch.setattr(schedule_dispatch, "_now_ms", lambda: clock.wall)
    monkeypatch.setattr(schedule_dispatch, "monotonic_ns", lambda: clock.steady)

    def provider(request):
        text = json.loads(request.content)["messages"][-1]["content"]
        started[text].set()
        assert release[text].wait(20), text
        return httpx.Response(200, json={"choices": [{"message": {"content": "done"}, "finish_reason": "stop"}]})

    with current_kernel_fixture(tmp_path, monkeypatch, provider, sidecar_facade=True, runtime_concurrency=5) as fixture:
        host = fixture.sidecar._interactive_framework
        request = host._native_gateway.request

        def gateway(**fields):
            if fields["operation"] in {SCHEDULE_AUTHORIZE, SCHEDULE_EFFECT_CURRENT}:
                assert fields["payload"] == {}
                return {"current": True}
            return request(**fields)

        monkeypatch.setattr(host._native_gateway, "request", gateway)

        def call(operation, **payload):
            response = _call(fixture.sidecar, NATIVE_INVOKE, _frame(operation, payload))
            assert response.failure is None, (operation, response.failure)
            return response.completed

        def session(title):
            return call("conversation.framework.session.create", mutation_id=uuid4().hex, title=title, project_id=None)["session"]

        rows = [session(f"Direct {index}") for index in range(4)]
        idle = session("Idle")
        parent = call("conversation.framework.project.create", title="Original parent", mutation_id=uuid4().hex)["project"]
        child = call("conversation.framework.project.create", title="Original child", parent_project_id=parent["project_id"],
                     mutation_id=uuid4().hex)["project"]
        call("conversation.framework.schedule.create", operation_id=uuid4().hex, definition={
            "title": "Scheduled in the child project", "prompt": scheduled,
            "target": {"kind": "new_conversation", "project_id": child["project_id"]},
            "timing": {"kind": "once", "at_unix_ms": clock.wall + 1000},
        })
        assert _statuses(call(READ_SESSION_SIDEBAR)) == {}
        assert call(SCHEDULE_POLL)["claimed"] == 0
        try:
            for text, row in zip(direct, rows, strict=True):
                ref = _ref(row)
                ref.pop("owner_epoch")
                reply = call("llm.interactive.turn.start", **ref, text=text, request_id=uuid4().hex)
                assert reply["disposition"] == "accepted"
            clock.wall += 1100
            clock.steady += 1_100_000_000
            assert call(SCHEDULE_POLL)["claimed"] == 1
            assert all(event.wait(10) for event in started.values()), [text for text, event in started.items() if not event.is_set()]

            def history_read_is_not_a_status_source(*args, **kwargs):
                pytest.fail("sidebar attempted to read conversation history")

            with monkeypatch.context() as patch:
                for name in ("read", "locate", "unresolved_turns", "queue_snapshot"):
                    patch.setattr(host._history, name, history_read_is_not_a_status_source)
                snapshot = call(READ_SESSION_SIDEBAR, pins=[_ref(idle)])
                assert call(READ_SESSION_SIDEBAR, pins=[_ref(idle)], known_catalog_generation=snapshot["catalog_generation"])["pinned"] is None
            assert snapshot["pinned"] == [idle]
            by_id = {row["conversation_id"]: row for row in snapshot["activity"]}
            assert len(by_id) == 5 and {row["status"] for row in by_id.values()} == {"running"}
            assert {_ref(row)["conversation_id"] for row in rows} < by_id.keys()
            assert _ref(idle)["conversation_id"] not in by_id
            timer_row, = (row for row in by_id.values() if row["project_id"] == child["project_id"])
            assert timer_row["session"]["title"] == "Scheduled in the child project"
            assert {row["project_id"]: row["parent_project_id"] for row in snapshot["projects"]} == {
                parent["project_id"]: None, child["project_id"]: parent["project_id"],
            }

            first = _ref(rows[0])["conversation_id"]
            record = host._catalog.state.sessions[first]
            release[direct[0]].set()
            with host._changes:
                assert host._changes.wait_for(lambda: host._agents.owner_record(record.agent_uid).turn_id is None, timeout=10)
            after = _statuses(call(READ_SESSION_SIDEBAR))
            assert after == dict.fromkeys(by_id.keys() - {first}, "running")
        finally:
            for event in release.values():
                event.set()


def test_sidebar_reads_exact_owner_and_classifies_approval_queue_and_unconfirmed_without_replay(tmp_path):
    roots = SimpleNamespace(data_root=tmp_path / "data")

    def new_host():
        return closing(NativeConversationHost(roots=roots, model_options=lambda: ("fixture:model",),
                                              tool_options=lambda: (), gateway=None, enable_plugin_mcp=False))

    def call(host, operation, payload, **identity):
        with host.invocation(_frame(operation, payload, **identity)):
            return host.dispatch(operation, payload)

    with new_host() as host:
        with pytest.raises(FrameworkError, match="actor_denied"):
            host.dispatch(READ_SESSION_SIDEBAR, {})
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            with host.invocation(_frame(READ_SESSION_SIDEBAR, {}), _control_only=True):
                pytest.fail("non-renderer control ingress obtained sidebar scope")
        row = call(host, "conversation.framework.session.create", {
            "mutation_id": uuid4().hex, "title": "Kept conversation", "project_id": None,
        })["session"]
        ref = _ref(row)
        cid = ref["conversation_id"]
        with host.invocation(_frame(READ_SESSION_SIDEBAR, {})):
            binding = host.issue_binding(ref["project_id"], cid)
            turn = uuid4().hex
            binding.transition(turn, "queued")
            assert _statuses(host.dispatch(READ_SESSION_SIDEBAR, {})) == {cid: "queued"}
            binding.transition(turn, "waiting_approval")
            assert _statuses(host.dispatch(READ_SESSION_SIDEBAR, {})) == {cid: "waiting_approval"}
            binding.transition(turn, "cancelling")
            assert _statuses(host.dispatch(READ_SESSION_SIDEBAR, {})) == {cid: "running"}
            binding.transition(turn, "unknown")
            assert _statuses(host.dispatch(READ_SESSION_SIDEBAR, {})) == {cid: "unconfirmed"}
            binding.transition(uuid4().hex, "queued")
        with pytest.raises(FrameworkError, match="native_identity_changed"):
            call(host, READ_SESSION_SIDEBAR, {"pins": [ref]}, workspace_id="other")

    with new_host() as host:
        result = call(host, READ_SESSION_SIDEBAR, {"pins": [ref]}, workspace_id="other")
        assert result["pinned"] == [] and result["activity"] == []
    with new_host() as host:
        result = call(host, READ_SESSION_SIDEBAR, {"pins": [ref, {**ref, "owner_epoch": ref["owner_epoch"] + 1}]})
        assert result["pinned"] == [row] and result["activity"] == []
        assert not host._recovered, "cold sidebar read never recovers histories or runs"
