import json
from time import monotonic, time_ns
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import engineering_tools, tools
from core.conversation_framework.engineering_files import ProjectFiles
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeAttemptKind
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_engineering import REFS, _Gateway

from .test_sidecar_runtime import _call


@pytest.mark.parametrize("case", ["without_tail", "within_tail", "past_tail"])
def test_scanner_cancellation_closes_once_and_only_funded_model_can_continue(tmp_path, monkeypatch, case):
    project = tmp_path / "project"
    project.mkdir()
    document = project / "source.txt"
    document.write_bytes(b"unchanged")
    search_ref = REFS["search_text"]
    search_name = tool_function_name(search_ref)
    if case == "without_tail":
        monkeypatch.setattr(engineering_tools, "_SEARCH_RESERVATION_TAIL_MS", 0)
    elapsed_ms = 11_001 if case == "past_tail" else 10_001
    observed_results = []

    def respond(request):
        wire = json.loads(request.content)
        if not observed_results:
            assert [item["function"]["name"] for item in wire["tools"]] == [search_name]
            message = {"content": "", "tool_calls": [{"id": "one_search", "type": "function", "function": {
                "name": search_name, "arguments": json.dumps({"text": "synthetic"}),
            }}]}
            finish = "tool_calls"
            observed_results.append(None)
        else:
            assert observed_results == [None]
            last = wire["messages"][-1]
            assert last["role"] == "tool" and last["tool_call_id"] == "one_search"
            observed_results.append(json.loads(last["content"]))
            message, finish = {"content": "The search timed out without a result."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": finish}]})

    now_ns = 0
    searched = []

    def search(files, arguments, *, text):
        nonlocal now_ns
        searched.append((arguments["text"], text))
        now_ns += elapsed_ms * 1_000_000
        files._assert_current()  # Real search checkpoint and dispatch's deadline predicate.
        pytest.fail("cooperative scan should have observed its original deadline")

    monkeypatch.setattr(ProjectFiles, "search", search)
    monkeypatch.setattr(engineering_tools, "monotonic_ns", lambda: now_ns)
    monkeypatch.setattr(tools, "time", SimpleNamespace(monotonic_ns=lambda: now_ns, time_ns=time_ns))
    gateway = _Gateway()
    gateway.selected = project

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        framework = fixture.sidecar._interactive_framework
        monkeypatch.setattr(fixture.sidecar._host_gateway, "request", gateway.request)
        monkeypatch.setattr(framework, "_tool_options", lambda: (search_ref,))
        monkeypatch.setattr(fixture.kernel._current_tool_runtime, "_monotonic_ns", lambda: now_ns)
        settle = fixture.kernel.coordinator._settle
        accounted = []

        def observe_settlement(turn, token, *args, **kwargs):
            result = settle(turn, token, *args, **kwargs)
            if token.kind is RuntimeAttemptKind.TOOL:
                usage = result.cumulative_usage
                accounted.append((usage.wall_time_ms.value, usage.active_time_ms.value, usage.tool_cost_units.value))
            return result

        monkeypatch.setattr(fixture.kernel.coordinator, "_settle", observe_settlement)
        profiles = fixture.kernel.configuration.budget_policy
        for key in ("search_text", "search_paths", "write_text"):
            profile = profiles.tool_attempt_profile(REFS[key])
            assert profile.timeout_ms == 10_000
            expected_tail = 0 if key == "write_text" or case == "without_tail" else 1_000
            assert profile.reservation.wall_time_ms == profile.reservation.active_time_ms == 10_000 + expected_tail

        def native(operation, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "budget-fixture", "workspace_id": "workbench",
                "identity_epoch": "budget-test", "operation": operation, "payload": payload,
            })
            assert reply.failure is None, (operation, reply.failure)
            return reply.completed

        picked = native("conversation.framework.project.directory.select", request_id=uuid4().hex)
        project_id = native("conversation.framework.project.create", mutation_id=uuid4().hex, title="Budget project",
            directory_selection_ref=picked["directory_selection_ref"])["project"]["project_id"]
        session = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=project_id,
            title="Budget turn", permission_mode="full")["session"]["session"]
        target = {"project_id": project_id, "conversation_id": session["conversation_id"]}
        turn = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Search the fixture once.")
        cursor, events, terminal = 0, [], None
        deadline = monotonic() + 10
        while terminal is None and monotonic() < deadline:
            page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
            cursor = page["next_sequence"]
            events.extend(page["events"])
            terminal = next((row["payload"] for row in page["events"] if row["kind"] == "turn.state"
                and row["payload"]["state"] in {"completed", "failed", "unknown", "interrupted"}), None)
        assert terminal is not None, events[-8:]
        assert terminal["turn_id"] == turn["turn_id"] and terminal["turn_epoch"] == turn["turn_epoch"]
        assert not page["can_continue"] and "_budget_refusal" not in terminal
        assert accounted == [(elapsed_ms, elapsed_ms, 0)]
        assert searched == [("synthetic", True)] and document.read_bytes() == b"unchanged"
        assert not any(row["kind"].startswith("approval.") for row in events)

        persisted = framework._history.read(target["conversation_id"], after_sequence=0, limit=100).events
        [closed_exchange] = [row for row in persisted if row["kind"] == "rollout.exchange"]
        result = json.loads(closed_exchange["payload"]["messages"][-1]["content"])
        assert result["status"] == "cancelled" and result["outcome_known"] and not result["executed"]
        assert result["disposition"] == "not_executed"
        assert result["error"]["code"] == "conversation.framework.engineering_cancelled"
        if case == "within_tail":
            assert terminal["state"] == "completed" and observed_results == [None, result]
        else:
            assert terminal["state"] == "failed" and terminal["code"] == "llm.interactive.budget_exhausted"
            assert observed_results == [None]  # No second physical model request.
            denial = persisted[-1]["payload"]["_budget_refusal"]
            assert denial == {"effect": "provider", "mode": "fused", "decision": "emergency_fused",
                "hard_shortfall": [], "soft_shortfall": [], "unknown": [],
                "fuse_dimensions": ["wall_time_ms", "active_time_ms"]}
