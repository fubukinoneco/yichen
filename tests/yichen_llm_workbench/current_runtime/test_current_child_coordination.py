"""Exercise child coordination through the real current Task and tool runtime."""
from datetime import timedelta
from threading import Event

import httpx
import pytest

from ..channel_fixture import configured_fixture_roots
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_runtime_host import ProviderRuntimeHost
from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
from core.yichen_llm_workbench.v2.task_runtime_tools import current_tool_failure
from core.yichen_llm_workbench.v2.tools.child_coordination import (
    CHILD_COORDINATION_DESCRIPTOR_REF,
    ChildCoordinationToolBackend,
)

from .current_kernel_fixture import current_kernel_fixture
from .test_current_child_diagnostics import OBJECTIVES, allocate, enable_children
from .test_current_task_flow import proposal_response, response, submit, task_state


def _coordinate(action, **arguments):
    return proposal_response({"kind": "progress", "proposal": {
        "summary": "Observe a child assignment.",
        "tool_call": {"descriptor_ref": CHILD_COORDINATION_DESCRIPTOR_REF,
                      "arguments": {"action": action, **arguments}},
    }})


def _tool_history(state):
    return [row["content"] for row in state["history"] if row["kind"] == "tool"]


def _tool_results(fixture, session):
    return [event.payload for event in fixture.kernel.journal.read(session.execution_id).events
            if event.location.kind == "tool_result" and event.location.execution_id == session.execution_id]


def _complete(session, disposition="completed"):
    session.future.result(timeout=20)
    assert session.terminal_disposition.value == disposition, (session.summary, session.errors)


def _observe_condition_wait(monkeypatch, coordinator, entered):
    original = ChildCoordinationToolBackend._wait_current

    def observe(backend, **kwargs):
        target = coordinator.get(kwargs["target_execution_id"])
        wait = target.changed.wait

        def observed(timeout=None):
            entered.set()
            return wait(timeout)

        with monkeypatch.context() as patch:
            patch.setattr(target.changed, "wait", observed)
            return original(backend, **kwargs)

    monkeypatch.setattr(ChildCoordinationToolBackend, "_wait_current", observe)


def test_empty_child_wait_keeps_cursor_through_its_own_model_and_tool_accounting(tmp_path, monkeypatch):
    timeout_ms = 80

    def respond(request):
        tools = _tool_history(task_state(request))
        if not tools:
            return _coordinate("list")
        if len(tools) <= 3:
            return _coordinate("wait", after_sequence=tools[-1]["result"]["sequence"], timeout_ms=timeout_ms)
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        assert submit(f.task).admitted
        session, = f.kernel.coordinator.sessions()
        _complete(session)
        listed, *waits = _tool_results(f, session)
        assert len(waits) == 3 and len(f.calls) == 5
        assert not listed["payload"]["timed_out"]
        assert listed["payload"]["assignments"] == []
        for outcome in waits:
            payload = outcome["payload"]
            assert payload["timed_out"] and payload["assignments"] == []
            assert payload["sequence"] == listed["payload"]["sequence"]
            assert outcome["cumulative_usage"]["wall_time_ms"]["value"] >= timeout_ms - 1
        assert session.owner.snapshot().version.revision > listed["payload"]["sequence"]


def test_self_wait_observes_second_child_before_parent_drains_delivery(tmp_path, monkeypatch):
    entered, release_child = Event(), Event()
    timeout_ms = 3_000

    def respond(request):
        state = task_state(request)
        if state["goal"] == OBJECTIVES["child-a"]:
            return response("A completed.")
        if state["goal"] == OBJECTIVES["child-b"]:
            assert release_child.wait(10)
            return response("B completed.")
        if not state["history"]:
            return allocate(state, ["child-a", "child-b"])
        tools = _tool_history(state)
        if not tools:
            assert [row["candidate_ref"] for row in state["history"] if row["kind"] == "child"] == ["child-a"]
            return _coordinate("list")
        if len(tools) == 1:
            return _coordinate("wait", after_sequence=tools[-1]["result"]["sequence"], timeout_ms=timeout_ms)
        if len(tools) == 2:
            assert {row["candidate_ref"] for row in state["history"] if row["kind"] == "child"} == {"child-a", "child-b"}
            return _coordinate("list")
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        enable_children(f)
        coordinator = f.kernel.coordinator
        _observe_condition_wait(monkeypatch, coordinator, entered)
        try:
            assert submit(f.task).admitted
            parent = coordinator.sessions()[0]
            assert entered.wait(10), "The self wait did not park before B's result."
            release_child.set()
            _complete(parent)
        finally:
            release_child.set()
        listed, changed, after_drain = [row["payload"] for row in _tool_results(f, parent)]
        child_b = next(item for item in parent.children.values() if item.candidate_ref == "child-b")
        previous = next(row for row in listed["assignments"] if row["assignment_id"] == child_b.execution_id)
        current = next(row for row in changed["assignments"] if row["assignment_id"] == child_b.execution_id)
        assert previous["work_disposition"] == "running" and previous["delivery_state"] == "pending"
        assert current["work_disposition"] == "completed" and current["delivery_state"] == "delivered"
        assert current["result_available"] and current["resource_state"] == "released"
        assert not changed["timed_out"] and changed["sequence"] > listed["sequence"]
        assert after_drain["sequence"] == changed["sequence"]
        assert child_b.parent_delivery_complete and len(f.calls) == 7


def test_child_snapshot_does_not_wait_for_the_child_driver_lock(tmp_path, monkeypatch):
    entered, release_child = Event(), Event()

    def respond(request):
        state = task_state(request)
        if state["goal"] == OBJECTIVES["child-a"]:
            return response("A completed.")
        if state["goal"] == OBJECTIVES["child-b"]:
            return response("B completed.")
        if not state["history"]:
            return allocate(state, ["child-a", "child-b"])
        return _coordinate("list") if not _tool_history(state) else response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        coordinator = f.kernel.coordinator
        finish = coordinator._finish
        result = Event()
        execute = ChildCoordinationToolBackend.execute

        def hold_child_lock(child, *args):
            if child.candidate_ref == "child-b":
                with child.changed:
                    entered.set()
                    assert release_child.wait(10)
            return finish(child, *args)

        def observe(backend, request, *, context):
            assert entered.wait(10)
            outcome = execute(backend, request, context=context)
            result.set()
            return outcome

        monkeypatch.setattr(coordinator, "_finish", hold_child_lock)
        monkeypatch.setattr(ChildCoordinationToolBackend, "execute", observe)
        enable_children(f)
        try:
            assert submit(f.task).admitted
            parent = coordinator.sessions()[0]
            assert result.wait(5), "Parent list waited on the child driver's lock."
        finally:
            release_child.set()
        _complete(parent)
        listed, = _tool_results(f, parent)
        assert {row["work_disposition"] for row in listed["payload"]["assignments"]} == {"running", "completed"}


def _submit_target(port, goal):
    return port.call({"schema_version": "2.0", "operation": "llm.task.submit",
        "caller_idempotency_key": "retained-target", "task_port_ref": "port:current-kernel-fixture",
        "goal": goal, "acceptance_contract": {"summary": "Finish once", "criteria": ["Finish once"]}})


@pytest.mark.parametrize("explicit_target", [False, True], ids=["self", "cross-task"])
def test_cancel_child_wait_settles_known_no_effect_without_successor(tmp_path, monkeypatch, explicit_target):
    entered = Event()
    target_id = None

    def respond(request):
        state = task_state(request)
        if state["goal"] == "Finish a retained target.":
            return response()
        assert not state["history"], "Cancellation allowed a successor model call."
        target = {"task_execution_id": target_id} if explicit_target else {}
        return _coordinate("wait", timeout_ms=5_000, **target)

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        coordinator = f.kernel.coordinator
        if explicit_target:
            assert _submit_target(f.task, "Finish a retained target.").admitted
            target, = coordinator.sessions()
            _complete(target)
            target_id = target.execution_id

        _observe_condition_wait(monkeypatch, coordinator, entered)
        admitted = submit(f.task)
        assert admitted.admitted
        session = coordinator.sessions()[-1]
        assert entered.wait(10), "The wait did not park before cancellation."
        cancelled = f.task.call({"schema_version": "2.0", "operation": "llm.task.cancel",
            "execution_ref": admitted.execution_ref, "caller_idempotency_key": "cancel-wait",
            "reason": "Cancel a parked child wait"})
        assert cancelled.error is None
        _complete(session, "cancelled")
        outcome, = _tool_results(f, session)
        assert outcome["state"] == "cancelled" and outcome["outcome_known"]
        assert outcome["disposition"] == "executed_no_effect" and not outcome["effect"]
        assert outcome["responsibility_receipt_ref"] is None
        assert outcome["cumulative_usage"]["wall_time_ms"]["value"] < 5_000
        assert not session.owner.snapshot().open_attempt_count
        assert session.owner.snapshot().status.value == "retired"
        assert len(f.calls) == 1 + explicit_target


def test_wait_on_pruned_target_is_a_known_error_and_does_not_revive_it(tmp_path, monkeypatch):
    entered = Event()
    target_goal = "Finish the expiring target."
    target_id = None

    def respond(request):
        state = task_state(request)
        if state["goal"] == target_goal or state["history"]:
            return response()
        return _coordinate("wait", task_execution_id=target_id, timeout_ms=3_000)

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        coordinator = f.kernel.coordinator
        assert _submit_target(f.task, target_goal).admitted
        target, = coordinator.sessions()
        _complete(target)
        target_id = target.execution_id
        _observe_condition_wait(monkeypatch, coordinator, entered)
        assert submit(f.task).admitted
        observer = coordinator.sessions()[-1]
        assert entered.wait(10)
        coordinator.prune_expired(target.finalized_at + timedelta(days=8))
        _complete(observer)
        outcome, = _tool_results(f, observer)
        assert outcome["error"]["code"].endswith(".task_not_found")
        assert outcome["state"] == "failed" and outcome["outcome_known"] and not outcome["retryable"]
        assert outcome["cumulative_usage"]["wall_time_ms"]["value"] < 3_000
        assert coordinator.sessions() == (observer,)
        assert len(f.calls) == 3


def test_restart_does_not_reopen_a_previous_child_wait_target(tmp_path, monkeypatch):
    old_id = None

    def respond(request):
        if not task_state(request)["history"]:
            return _coordinate("wait", task_execution_id=old_id, after_sequence=0, timeout_ms=1_000)
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, lambda request: response()) as f:
        admitted = _submit_target(f.task, "Finish before restart.")
        assert admitted.admitted
        old, = f.kernel.coordinator.sessions()
        _complete(old)
        old_id = old.execution_id

    # Reuse the real journal and configuration. Only the physical HTTP transport is replaced.
    activated = []
    activate = CurrentTaskProductionKernel._activate

    def capture(kernel):
        activate(kernel)
        activated.append(kernel)

    def provider(host, channel, runtime):
        return ProviderClient(channel, runtime, transport=httpx.MockTransport(respond), asset_manager=host._asset_manager)

    monkeypatch.setattr(ProviderRuntimeHost, "_create_provider", provider)
    monkeypatch.setattr(CurrentTaskProductionKernel, "_activate", capture)
    host = prepare_workbench_v2_production_host(
        roots=configured_fixture_roots(f.data_root, f.resources), task_callers={"task": f.task_grant},
        control_callers={"control": f.control_grant}, expose_managed_web_tools=False,
    )
    try:
        task = host.start().task_port("task")
        kernel, = activated
        assert not kernel.coordinator.sessions()
        assert kernel.journal.read(old_id).events
        assert submit(task).admitted
        observer, = kernel.coordinator.sessions()
        _complete(observer)
        outcome, = (event.payload for event in kernel.journal.read(observer.execution_id).events
                    if event.location.kind == "tool_result")
        assert outcome["state"] == "failed" and outcome["outcome_known"]
        assert outcome["error"]["code"].endswith(".task_not_found")
        assert kernel.coordinator.sessions() == (observer,)
    finally:
        host.stop()
        host.retire()


def test_cross_task_wait_observes_late_child_resource_release_once(tmp_path, monkeypatch):
    entered, release_result = Event(), Event()
    target_goal = "Run a child with a delayed tool receipt."
    target_id = None
    known = {}
    execute = ChildCoordinationToolBackend.execute

    def delay_child_receipt(backend, request, *, context):
        outcome = execute(backend, request, context=context)
        if request.execution_id.startswith("child-"):
            known[request.attempt_ref] = outcome
            return current_tool_failure(request, code="test_delayed_child_receipt", unknown=True)
        return outcome

    def reconcile(backend, request, *, context):
        context.assert_request(request)
        context.raise_if_cancelled()
        return known[request.attempt_ref] if release_result.is_set() else None

    def respond(request):
        state = task_state(request)
        tools = _tool_history(state)
        if state["goal"] == OBJECTIVES["child-a"]:
            return _coordinate("list") if not tools else response("A completed.")
        if state["goal"] == target_goal:
            if state["history"]:
                return response()
            guidance = state["child_guidance"]
            return proposal_response({"kind": "progress", "proposal": {
                "summary": "Delegate an independent local observation.",
                "child_allocations": [{"candidate_ref": "child-a", "objective": OBJECTIVES["child-a"],
                    "completion_contract": {"summary": "Observe local work", "criteria": ["Observe once"]},
                    "proposed_model_option_ref": guidance["model_options"][0],
                    "selection_reason": "Independent bounded observation.",
                    "capability_subset": guidance["capability_options"]}],
            }})
        if not tools:
            return _coordinate("list", task_execution_id=target_id)
        if len(tools) == 1:
            return _coordinate("wait", task_execution_id=target_id, timeout_ms=4_000,
                               after_sequence=tools[0]["result"]["sequence"])
        if len(tools) == 2:
            return _coordinate("list", task_execution_id=target_id)
        return response()

    monkeypatch.setattr(ChildCoordinationToolBackend, "execute", delay_child_receipt)
    monkeypatch.setattr(ChildCoordinationToolBackend, "reconcile", reconcile)
    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        coordinator = f.kernel.coordinator
        enable_children(f, 1)
        _observe_condition_wait(monkeypatch, coordinator, entered)
        try:
            assert _submit_target(f.task, target_goal).admitted
            target = coordinator.sessions()[0]
            target.future.result(timeout=20)
            target_id = target.execution_id
            child, = target.children.values()
            assert child.done.is_set() and child.owner.snapshot().open_attempt_count == 1, (child.summary, child.errors)
            assert submit(f.task).admitted
            observer = coordinator.sessions()[-1]
            assert entered.wait(10)
            release_result.set()
            _complete(observer)
        finally:
            release_result.set()
        listed, released, after_release = [row["payload"] for row in _tool_results(f, observer)]
        previous, = listed["assignments"]
        current, = released["assignments"]
        assert previous["delivery_state"] == "delivered" and previous["resource_state"] == "held"
        assert current == {**previous, "resource_state": "released"}
        assert not released["timed_out"] and released["sequence"] > listed["sequence"]
        assert after_release["sequence"] == released["sequence"]
        assert len(known) == 1
