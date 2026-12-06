from concurrent.futures import Future
from threading import Event, Thread

import pytest

from core.yichen_llm_workbench.v2.agents.scheduler import ReadyTurnScheduler
from core.yichen_llm_workbench.v2.agents import scheduler as scheduler_module
from core.yichen_llm_workbench.v2 import task_runtime_coordinator
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import response, submit


def test_parked_turn_releases_ready_worker_but_not_root_lease():
    scheduler = ReadyTurnScheduler(workers=1, capacity=4)
    first_ready, finished = Event(), Future()
    lane = scheduler.lane(maximum_active=1, owner_key=lambda name: name)

    def turn(name):
        first_ready.set()
        yield finished
        return name

    try:
        first = lane.submit(turn, "first")
        assert first_ready.wait(2)
        second = lane.submit(lambda name: name, "second")
        interactive = scheduler.submit(lambda: "interactive", owner_key="project", serial_key="agent")
        assert interactive.result(timeout=2) == "interactive"
        assert not first.done() and not second.done()
        assert not first.cancel()
        finished.set_result(None)
        assert first.result(timeout=2) == "first"
        assert second.result(timeout=2) == "second"
    finally:
        if not finished.done():
            finished.set_result(None)
        scheduler.shutdown()


def test_parked_agent_remains_serial_and_resumes_once():
    scheduler = ReadyTurnScheduler(workers=1, capacity=2)
    entered, finished, resumes = Event(), Future(), []

    def turn():
        entered.set()
        yield finished
        resumes.append("once")

    try:
        accepted = scheduler.submit(turn, owner_key="project", serial_key="agent")
        assert entered.wait(2)
        with pytest.raises(RuntimeError, match="already active"):
            scheduler.submit(turn, owner_key="project", serial_key="agent")
        other = scheduler.submit(turn, owner_key="other", serial_key="other-agent")
        with pytest.raises(RuntimeError, match="capacity"):
            scheduler.submit(turn, owner_key="third")
        finished.set_result(None)
        accepted.result(timeout=2)
        other.result(timeout=2)
        assert resumes == ["once", "once"]
        scheduler.submit(turn, owner_key="project", serial_key="agent").result(timeout=2)
        assert resumes == ["once", "once", "once"]
    finally:
        if not finished.done():
            finished.set_result(None)
        scheduler.shutdown()


def test_first_admission_cannot_publish_if_ready_worker_start_fails(monkeypatch):
    class RefusingThread(Thread):
        def start(self):
            if self.name == "llm-ready-1":
                raise RuntimeError("cannot start ready worker")
            super().start()

    monkeypatch.setattr(scheduler_module, "Thread", RefusingThread)
    scheduler, ran = ReadyTurnScheduler(workers=2), []
    try:
        with pytest.raises(RuntimeError, match="cannot start ready worker"):
            scheduler.submit(lambda: ran.append(1), owner_key="project", serial_key="agent")
        with pytest.raises(RuntimeError, match="not accepting"):
            scheduler.submit(lambda: ran.append(2), owner_key="project", serial_key="agent")
    finally:
        scheduler.shutdown()
    assert not ran


def test_tool_submission_lost_receipt_does_not_dispatch_queued_callback(monkeypatch):
    scheduler, effects, queued = ReadyTurnScheduler(workers=1, tool_workers=1), [], []
    submit = scheduler._tools.submit

    def lose_submit(*args, **kwargs):
        queued.append(submit(*args, **kwargs))
        raise RuntimeError("tool worker rejected submission after enqueue")

    monkeypatch.setattr(scheduler._tools, "submit", lose_submit)
    try:
        with pytest.raises(RuntimeError, match="after enqueue"):
            scheduler.run_tool(lambda: effects.append("unexpected"))
        assert queued[0].result(timeout=2) is None
    finally:
        scheduler.shutdown()
    assert effects == []


def test_real_task_parks_provider_wait_without_losing_original_attempt(tmp_path, monkeypatch):
    from .test_current_task_flow import task_state

    entered, release = Event(), Event()
    dispatch_order = []

    def respond(request):
        state = task_state(request)
        dispatch_order.append(state["goal"])
        if state["goal"] == "Wait for the first transport.":
            entered.set()
            assert release.wait(10)
        return response()

    monkeypatch.setattr(task_runtime_coordinator, "ReadyTurnScheduler", lambda: ReadyTurnScheduler(workers=1))
    with current_kernel_fixture(tmp_path, monkeypatch, respond, runtime_concurrency=2) as f:
        try:
            started = f.task.call({"schema_version": "2.0", "operation": "llm.task.submit",
                "caller_idempotency_key": "slow", "task_port_ref": "port:current-kernel-fixture",
                "goal": "Wait for the first transport.",
                "acceptance_contract": {"summary": "Return one sentence", "criteria": ["Return the requested sentence"]}})
            assert started.admitted and entered.wait(5)
            assert submit(f.task, "quick").admitted
            slow, quick = f.kernel.coordinator.sessions()
            assert quick.done.wait(5) and quick.terminal_disposition.value == "completed", quick.summary
            assert not slow.done.is_set()
            assert slow.owner.snapshot().open_attempt_count == 1
        finally:
            release.set()
        assert slow.done.wait(5) and slow.terminal_disposition.value == "completed", slow.summary
        assert slow.owner.snapshot().open_attempt_count == 0
        assert len(dispatch_order) == 2
