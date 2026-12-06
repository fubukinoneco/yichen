import threading

import pytest

from core.yichen_llm_workbench.v2.task_runtime_responsibility import CurrentResponsibilityObserver
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeAttemptStatus, RuntimeDataRef
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionContextError
from .test_task_runtime_tools import setup, _common_descriptor, _outcome


def mark_unknown(owner, token):
    owner.accept_result(command_id="unknown", token=token, outcome=RuntimeAttemptStatus.UNKNOWN,
        result_ref=RuntimeDataRef("unknown-result"), usage_ref=RuntimeDataRef("unknown-usage"))
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("cancel-reason"))
    owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
        terminal_ref=RuntimeDataRef("original-terminal"))


def test_late_observation_after_terminal_has_fresh_query_only_scope_and_cached_evidence(monkeypatch):
    descriptor = _common_descriptor()
    clock = [0]

    class Backend:
        descriptor_ref = descriptor.descriptor_ref
        executions = queries = 0

        def execute(self, request, *, context):
            self.executions += 1
            raise OSError("original response lost")

        def reconcile(self, request, *, context):
            self.queries += 1
            context.assert_request(request)
            context.raise_if_cancelled()
            control = context.execution_control()
            control.assert_current_authority()
            with pytest.raises(ToolExecutionContextError):
                control.assert_current_authority(allow_observation=False)
            assert 0 < context.deadline_monotonic_ns - clock[0] <= 2_000_000_000
            return _outcome(attempt_ref=request.attempt_ref)

    backend = Backend()
    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, backend)
    runtime._monotonic_ns = lambda: clock[0]
    runtime.execute(**call)
    mark_unknown(owner, token)
    clock[0] = 60_000_000_000
    done = threading.Event()
    callbacks = []

    def accept(result):
        callbacks.append(result)
        if len(callbacks) == 1:
            with pytest.raises(ToolExecutionContextError):
                runtime.acknowledge_reconciliation(owner=owner, token=token)
            raise OSError("temporary accounting write failure")
        assert result is callbacks[0]
        owner.resolve_unknown(command_id="resolved", token=token, outcome=RuntimeAttemptStatus.COMPLETED,
            result_ref=RuntimeDataRef("late-result"), usage_ref=RuntimeDataRef("late-usage"))
        runtime.acknowledge_reconciliation(owner=owner, token=token)
        runtime.release_task(token.execution_id)
        assert owner.snapshot().terminal_ref == RuntimeDataRef("original-terminal")
        owner.retire(expected=owner.snapshot().version, command_id="retire")
        done.set()
        return True

    observer = CurrentResponsibilityObserver(runtime, initial_delay=0.01, maximum_delay=0.02)
    try:
        assert observer.watch(owner=owner, token=token, on_result=accept)
        assert done.wait(3), observer.last_error
        assert backend.executions == backend.queries == 1
        assert len(callbacks) == 2
        assert not runtime.owns_responsibility(owner=owner, token=token)
    finally:
        observer.stop()
        assert observer.join(3)


def test_stop_interrupts_cooperative_active_query_but_preserves_unknown(monkeypatch):
    descriptor = _common_descriptor()
    entered = threading.Event()

    class Backend:
        descriptor_ref = descriptor.descriptor_ref
        executions = queries = 0

        def execute(self, request, *, context):
            self.executions += 1
            raise OSError("unknown effect")

        def reconcile(self, request, *, context):
            self.queries += 1
            entered.set()
            context.cancellation.stop_event.wait(3)
            context.raise_if_cancelled()
            pytest.fail("shutdown must cancel only the observation")

    backend = Backend()
    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, backend)
    runtime.execute(**call)
    mark_unknown(owner, token)
    observer = CurrentResponsibilityObserver(runtime, initial_delay=0.01, maximum_delay=0.02)
    observer.watch(owner=owner, token=token, on_result=lambda result: pytest.fail("no physical result"))
    assert entered.wait(3)
    observer.stop()
    assert observer.join(3)
    assert backend.executions == backend.queries == 1
    assert owner.attempt(token).status is RuntimeAttemptStatus.UNKNOWN
    assert runtime.owns_responsibility(owner=owner, token=token)


def test_observer_never_queries_without_a_registered_unknown():
    class NoTools:
        def reconcile(self, **kwargs):
            pytest.fail("idle observer queried a backend")

    observer = CurrentResponsibilityObserver(NoTools())
    observer.stop()
    assert observer.join(3)
