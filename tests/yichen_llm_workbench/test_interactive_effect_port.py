from __future__ import annotations

from concurrent.futures import Future
from contextvars import ContextVar
from threading import Event, RLock
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveToolCall
from core.yichen_llm_workbench.v2.measurements import MeasuredBudgetVector
from core.yichen_llm_workbench.v2.task_runtime_coordinator import CurrentTaskCoordinator, CurrentToolEffect
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeTaskRegistry


@pytest.fixture
def harness():
    coordinator = CurrentTaskCoordinator(kernel=None, registry=RuntimeTaskRegistry(), provider=None, tools=None,
        journal=None, spec_factory=None, child_spec_factory=None, max_active_tasks=1)
    try:
        yield coordinator, coordinator.interactive_effects()
    finally:
        coordinator.scheduler.shutdown()


def test_interactive_root_shares_the_task_lane_while_child_can_run(harness):
    coordinator, port = harness
    task_started, signal = Event(), Future()
    task = SimpleNamespace(spec=SimpleNamespace(root_execution_id="root-task"))
    main = SimpleNamespace(binding=SimpleNamespace(child=None), scheduling_owner_key=("interactive", "local"))
    child = SimpleNamespace(binding=SimpleNamespace(child=object()), scheduling_owner_key=("interactive", "parent"))

    def park_task(_):
        task_started.set()
        yield signal

    ran = []

    def run_turn(turn):
        ran.append(turn)
        yield from ()

    # Hold the existing root lease without holding a ready worker.
    running = coordinator._main_workers.submit(park_task, task)
    try:
        assert task_started.wait(5)
        first = port.submit_turn(run_turn, main)
        second = port.submit_turn(run_turn, child)
        second.result(timeout=5)
        assert ran == [child] and not first.done()
        assert port.owner_epoch == coordinator.registry.owner_epoch
    finally:
        signal.set_result(None)
    running.result(timeout=5)
    first.result(timeout=5)
    assert ran == [child, main]


def test_interactive_scope_and_observer_run_on_one_tool_worker_without_changing_task_default(harness, monkeypatch):
    coordinator, port = harness
    scoped = ContextVar("tool-scope", default=False)
    observed = []
    calls = []
    turn = object()
    call = InteractiveToolCall("fixture-tool", "fixture", {}, None)

    def verify():
        assert scoped.get() and not calls
        calls.append("authorized")
        return True

    def execute(actual, requested, *, record, authorize_dispatch=None, observe_tool=False):
        assert requested is call
        observed.append((actual, observe_tool, scoped.get(), record))
        if authorize_dispatch is not None:
            assert authorize_dispatch() is True
        calls.append("executed")
        return CurrentToolEffect("tool result")

    def dispatch_scope(effect, *args, **kwargs):
        mark = scoped.set(True)
        try:
            return effect(*args, **kwargs)
        finally:
            scoped.reset(mark)

    monkeypatch.setattr(coordinator, "_tool_effect", execute)
    record = object()
    assert port.run_tool(turn, call, record=record, authorize_dispatch=verify,
                         dispatch_scope=dispatch_scope).result(timeout=5).content == "tool result"
    assert calls == ["authorized", "executed"]
    assert not scoped.get()
    task = SimpleNamespace(execution_id="fixture-task", artifacts=(), changed=RLock(),
                           spec=SimpleNamespace(plugin_plan=None), sequence_skill=None)
    history = []
    monkeypatch.setattr(coordinator, "_add_history", lambda actual, entry: history.append((actual, entry.content)))
    coordinator._tool_body(task, SimpleNamespace(tool_call=call))
    assert history == [(task, "tool result")]
    assert observed == [(turn, True, True, record), (task, False, False, coordinator._append)]


def test_tool_reconciliation_observes_existing_responsibility_and_acks_after_accounting(harness, monkeypatch):
    coordinator, port = harness
    owner, token, record = object(), object(), object()
    turn = SimpleNamespace(owner=owner)
    trace = []
    owns = False
    coordinator.kernel = SimpleNamespace(responsibility_observer=SimpleNamespace(
        watch=lambda **values: trace.append(("watch", values))))
    coordinator.tools = SimpleNamespace(owns_responsibility=lambda **_: owns,
        acknowledge_reconciliation=lambda **values: trace.append(("ack", values)))

    def resolve(actual, attempt, reservation, usage, outcome, payload, **kwargs):
        assert (actual, attempt, reservation, kwargs["record"]) == (turn, token, 3, record)
        assert usage == MeasuredBudgetVector.known_zero() and outcome.value == "failed"
        assert payload == {"physical_outcome": "cancelled"}
        trace.append(("resolve", None))

    monkeypatch.setattr(coordinator, "_resolve_responsibility", resolve)
    callback = lambda result: port.reconcile_tool(turn, token, 3, result, record=record)
    port.watch_tool_result(turn, token, callback)
    assert not trace
    owns = True
    port.watch_tool_result(turn, token, callback)
    assert trace == [("watch", {"owner": owner, "token": token, "on_result": callback})]
    unknown = SimpleNamespace(outcome=SimpleNamespace(outcome_known=False))
    assert not callback(unknown) and len(trace) == 1
    settled = SimpleNamespace(outcome=SimpleNamespace(outcome_known=True, state="cancelled",
                                                     cumulative_usage=MeasuredBudgetVector.known_zero()))
    assert callback(settled)
    assert trace[1:] == [("resolve", None), ("ack", {"owner": owner, "token": token})]


def test_retirement_keeps_provider_inputs_tool_and_authority_order(harness):
    coordinator, port = harness
    trace = []
    owner = SimpleNamespace(snapshot=lambda: SimpleNamespace(version=1),
                            retire=lambda **values: trace.append(("owner", values)))
    turn = SimpleNamespace(owner=owner, execution_id="exact-turn", attachments=(object(),), browser_capture_staged=False)
    coordinator.provider = SimpleNamespace(release_session=lambda item: trace.append(("provider", item)))
    coordinator.tools = SimpleNamespace(release_task=lambda item: trace.append(("tool", item)))
    coordinator.kernel = SimpleNamespace(release_interactive_inputs=lambda item: trace.append(("input", item)),
        retire_current_task=lambda uid, item: trace.append(("authority", (uid, item))))
    coordinator.registry.forget_retired = lambda item: trace.append(("registry", item))

    port.retire_turn(turn)

    assert trace == [("provider", owner), ("input", turn), ("tool", "exact-turn"),
                     ("owner", {"expected": 1, "command_id": "retire"}),
                     ("authority", ("exact-turn", owner)), ("registry", owner)]
