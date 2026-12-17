"""Search recovery through the real Module Task and Interactive tool owners."""
from __future__ import annotations

import json
from time import monotonic
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_INVOKE, NATIVE_ROUTE
from core.shared.workbench_control_wire import SEQUENCE_CONTROL_ACCESS
from core.web_search.research_policy import SEARCH_STRATEGY_GUIDANCE
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION, CONVERSATION_BROWSER_HOST_ROUTE
from core.yichen_llm_workbench.v2.kernel import WorkbenchV2ProductionKernel
from core.yichen_llm_workbench.v2.sequence_external_transport import SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE
from core.yichen_llm_workbench.v2.sidecar_runtime import SIDECAR_MODULE_TASK_PORT_REF
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentTaskToolRuntime
from core.yichen_llm_workbench.v2.tools.web import WEB_SEARCH_DESCRIPTOR_REF

from ..v2.test_module_task_authorization import native_registration
from ..v2.test_sidecar_runtime import _call
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state


_QUERY = "primary public record"
_WRONG_CLUSTER = "wrong cluster distinct witness"
_OTHER_TASK = "Try an unowned search snapshot."
_TOOL_NAME = tool_function_name(WEB_SEARCH_DESCRIPTOR_REF)


def _initial_query(query, *, after_miss=None):
    arguments = {"query": query, "query_cluster": [query], "intent": {
        "purpose": "Find the public record", "unknowns": ["Where is the record?"]}}
    if after_miss is not None:
        arguments["after_miss"] = after_miss
    return arguments


def _interactive_reply(arguments=None):
    if arguments is None:
        message, reason = {"content": "Continued after the search tool result."}, "stop"
    else:
        message, reason = {"content": "", "tool_calls": [{
            "id": "call-" + uuid4().hex, "type": "function",
            "function": {"name": _TOOL_NAME, "arguments": json.dumps(arguments)},
        }]}, "tool_calls"
    return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130}})


def _standard_module_task(fixture, caller_scope, *, goal):
    key = uuid4().hex
    admitted = _call(fixture.sidecar, "module.llm_workbench.task.submit", {
        "caller_scope": {**caller_scope, "task_type_id": "test.module.review.v1"},
        "task": {"schema_version": "2.0", "operation": "llm.task.submit",
            "caller_idempotency_key": key, "task_port_ref": SIDECAR_MODULE_TASK_PORT_REF,
            "goal": goal, "acceptance_contract": {"summary": "Check the search route", "criteria": ["Report the search result"]}},
    })
    assert admitted.failure is None and admitted.completed["admitted"] is True, admitted.failure
    execution_ref = admitted.completed["execution_ref"]
    public_ref = fixture.kernel.task_port_service.execution_ref
    [session] = [s for s in fixture.kernel.coordinator.sessions() if public_ref(s) == execution_ref]
    assert session.done.wait(25), (session.summary, session.errors)
    state = _call(fixture.sidecar, "module.llm_workbench.task.get", {
        "caller_scope": caller_scope,
        "task": {"schema_version": "2.0", "operation": "llm.task.get", "execution_ref": execution_ref},
    })
    assert state.failure is None, state.failure
    assert state.completed["task"]["execution_ref"] == execution_ref
    assert state.completed["task"]["terminal_disposition"] == "completed", (session.summary, session.errors)
    return session.execution_id


def _interactive_turn(fixture):
    def native(operation, payload):
        reply = _call(fixture.sidecar, NATIVE_INVOKE, {
            "owner_person_id": "local-person", "subject_id": "search-recovery-fixture",
            "workspace_id": "workbench", "identity_epoch": "search-recovery-local",
            "operation": operation, "payload": payload,
        })
        assert reply.failure is None, (operation, reply.failure)
        return reply.completed

    row = native("conversation.framework.session.create", {"mutation_id": uuid4().hex,
        "project_id": None, "title": "Search recovery", "permission_mode": "full"})["session"]
    scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
    turn = native("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex,
        "text": "Check the search route and continue after a rejected query."})
    cursor, last = 0, []
    deadline = monotonic() + 25
    while monotonic() < deadline:
        page = native("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
        cursor = page["next_sequence"]
        last = page["events"] or last
        for event in page["events"]:
            if event["kind"] != "turn.state" or event["payload"]["turn_id"] != turn["turn_id"]:
                continue
            state = event["payload"]["state"]
            if state in {"completed", "failed", "interrupted", "unknown"}:
                assert state == "completed", event
                return "interactive-" + turn["turn_id"]
    pytest.fail(f"No terminal event: {last[-6:]!r}")


@pytest.mark.parametrize("mode", ["module", "interactive"])
def test_search_rejection_can_be_corrected_on_the_same_task(tmp_path, monkeypatch, mode):
    provider_calls, observations, outcomes, foreign = [], [], [], []

    def runner(query, _region, _safesearch, _time_range, _requested, _timeout):
        provider_calls.append(query)
        if query != _QUERY:
            return []
        return [{"title": f"Public result {index}", "url": f"https://example.test/result-{index}",
                 "snippet": f"Result {index} is a discovery excerpt."} for index in range(1, 21)]

    build_web = WorkbenchV2ProductionKernel._build_managed_web_services

    def fixture_web(kernel):
        search, opened = build_web(kernel)
        search._so360_runner = runner
        search._local_no_api_min_interval_seconds = 0
        return search, opened

    def host_call(_self, *, parent_request_id, operation, payload, timeout_seconds):
        if (parent_request_id, operation) == (NATIVE_ROUTE, NATIVE_CALLBACK):
            assert payload["action"] == "browser.close_owned"
            return {"closed": 0}
        if (parent_request_id, operation) == (CONVERSATION_BROWSER_HOST_ROUTE, BROWSER_SERVICE_HOST_OPERATION):
            assert payload["kind"] == "sequence_visibility"
            return {"state": "unavailable"}
        if (parent_request_id, operation) == (SEQUENCE_CONTROL_ACCESS, SEQUENCE_CONTROL_ACCESS):
            assert payload["resource"] in {"schedule", "guide", "conversation"}
            return {"state": "unavailable"}
        assert (parent_request_id, operation, payload["kind"]) == (SEQUENCE_HOST_ROUTE, SEQUENCE_HOST_OPERATION, "discover")
        return {"state": "unavailable"}

    original_execute = CurrentTaskToolRuntime.execute

    def observe_execute(runtime, **kwargs):
        result = original_execute(runtime, **kwargs)
        if kwargs["descriptor_ref"] == WEB_SEARCH_DESCRIPTOR_REF:
            outcomes.append(result)
        return result

    monkeypatch.setattr(WorkbenchV2ProductionKernel, "_build_managed_web_services", fixture_web)
    monkeypatch.setattr(SidecarHostGateway, "request", host_call)
    monkeypatch.setattr(CurrentTaskToolRuntime, "execute", observe_execute)

    def propose(arguments=None):
        if mode == "interactive":
            return _interactive_reply(arguments)
        if arguments is None:
            return response("Continued after the search tool result.")
        return proposal_response({"kind": "progress", "proposal": {"summary": "Use the disclosed search tool.",
            "tool_call": {"descriptor_ref": WEB_SEARCH_DESCRIPTOR_REF, "arguments": arguments}}})

    def respond(request):
        if mode == "module":
            state = task_state(request)
            tool = next(row for row in state["tools"] if row["descriptor_ref"] == WEB_SEARCH_DESCRIPTOR_REF)
            description, schema = tool["description"], tool["input_schema"]
            history = [row["content"] for row in state["history"] if row["kind"] == "tool"]
            receipt = history[-1] if history else None
            if state["goal"] == _OTHER_TASK:
                if receipt is None:
                    return propose({"snapshot_id": observations[-2]["result"]["pagination"]["snapshot_id"], "page": 1})
                foreign.append(receipt)
                return propose()
        else:
            wire = json.loads(request.content)
            tool = next(row["function"] for row in wire["tools"] if row["function"]["name"] == _TOOL_NAME)
            description, schema = tool["description"], tool["parameters"]
            last = wire["messages"][-1]
            receipt = json.loads(last["content"]) if last["role"] == "tool" else None

        assert SEARCH_STRATEGY_GUIDANCE in description
        assert schema["properties"]["query_cluster"]["maxItems"] == 32
        if receipt is None:
            return propose({**_initial_query(_QUERY), "query_cluster": [_WRONG_CLUSTER]})

        observations.append(receipt)
        result = receipt["result"]
        step = len(observations)
        if step == 1:
            assert receipt["status"] == "failed" and receipt["outcome_known"] is True and receipt["executed"] is False
            assert result["failure_code"] == receipt["error"]["code"] == "llm.web_search.request_invalid"
            assert result["correction"]["field"] == "query_cluster"
            assert result["correction"]["reason"] == "query_not_in_cluster" and "[query]" in result["correction"]["guidance"]
            assert result["sources"] == [] and _WRONG_CLUSTER not in json.dumps(result)
            assert provider_calls == []
            return propose({**_initial_query(_QUERY), "query_cluster": ["  primary   public record  "]})

        if step == 2:
            assert receipt["status"] == "succeeded" and receipt["error"] is None
            assert result["status"] == "succeeded" and result["backend"] == "local_no_api" and result["provider"] == "so360_html"
        if mode == "interactive" and step == 3:
            assert receipt["status"] == "failed" and receipt["executed"] is False and receipt["outcome_known"] is True
            assert result["failure_code"] == "llm.web_search.request_invalid"
            assert result["correction"]["reason"] == "snapshot_query_mismatch"
            assert "pagination" not in result and provider_calls == [_QUERY]
            return propose(observations[1]["result"]["pagination"]["next_call"])
        if step <= (4 if mode == "interactive" else 5):
            pagination = result["pagination"]
            page = 2 if mode == "interactive" and step == 4 else step - 1
            assert pagination["page"] == page and pagination["has_next"] is (page < 4)
            assert pagination["total_results"] == 20 and pagination["total_pages"] == 4
            assert pagination["snapshot_id"] == observations[1]["result"]["pagination"]["snapshot_id"]
            assert [row["rank"] for row in result["sources"]] == list(range((page - 1) * 5 + 1, page * 5 + 1))
            assert result["evidence_status"] == "discovery_only" and provider_calls == [_QUERY]
            if mode == "interactive" and page == 2:
                return propose()
            if page < 4:
                next_call = {"snapshot_id": pagination["snapshot_id"], "page": page + 1}
                if mode == "interactive":
                    assert pagination["next_call"] == {**next_call, "query": _QUERY}
                    return propose({**next_call, "query": "mismatched continuation query"})
                assert pagination["next_call"] == next_call
                return propose(next_call)
            return propose(_initial_query("public archive record", after_miss=pagination["snapshot_id"]))

        if step in (6, 7):
            pagination = result["pagination"]
            assert pagination["attempt"] == step - 4 and result["sources"] == [] and not pagination["has_next"]
            if step == 7:
                assert "三组" in pagination["feedback"]
            next_query = "public register record" if step == 6 else "fourth attempt must not run"
            return propose(_initial_query(next_query, after_miss=pagination["snapshot_id"]))

        assert step == 8 and result["failure_code"] == "search.no_match" and "主任务" in result["feedback"]
        assert receipt["status"] == "failed" and receipt["executed"] is False
        return propose()

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        if mode == "module":
            registration = _call(fixture.sidecar, "module.llm_workbench.grant.register", {
                "schema_version": "1.0", "scope": native_registration(private_tools=None)})
            assert registration.failure is None, registration.failure
            scope = {key: registration.completed[key] for key in ("scope_ref", "grant_ref")}
            execution_id = _standard_module_task(fixture, scope, goal="Check the search route and continue.")
            other_id = _standard_module_task(fixture, scope, goal=_OTHER_TASK)
            assert other_id != execution_id and outcomes[-1].request.execution_id == other_id
            [cross_task] = foreign
            assert cross_task["result"]["failure_code"] == "search.snapshot_unavailable"
            assert cross_task["executed"] is False and "pagination" not in cross_task["result"]
            assert provider_calls == [_QUERY, "public archive record", "public register record"]
            same_task, pages = outcomes[:-1], outcomes[2:5]
        else:
            execution_id = _interactive_turn(fixture)
            assert provider_calls == [_QUERY]
            same_task, pages = outcomes, outcomes[3:4]

        assert len(observations) == len(same_task) == (8 if mode == "module" else 4)
        assert {row.request.execution_id for row in same_task} == {execution_id}
        assert len({row.request.attempt_ref for row in same_task}) == len(same_task)
        assert same_task[0].outcome.cumulative_usage.search_queries.value == 0
        assert same_task[1].outcome.cumulative_usage.search_queries.value == 1
        for row in pages:
            assert row.outcome.executed and row.outcome.outcome_known and row.outcome.receipt_ref
            usage = row.outcome.cumulative_usage
            assert usage.tool_cost_units.value == 1
            assert usage.search_queries.value == usage.page_reads.value == usage.site_rate_units.value == 0
