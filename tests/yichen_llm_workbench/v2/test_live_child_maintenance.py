from contextlib import nullcontext
from types import SimpleNamespace as NS
from unittest.mock import Mock

import pytest

import core.yichen_llm_workbench.v2.delegation as delegation
from core.yichen_llm_workbench.v2.contracts import ChildDeliveryState, ChildResourceState, ChildWorkDisposition
from core.yichen_llm_workbench.v2.children import ChildRuntimeObservationState
from core.yichen_llm_workbench.v2.identity_contracts import NameLeaseState


def controller(monkeypatch, assignments=(), results=()):
    owner = object.__new__(delegation.ChildDelegationController)
    owner._settled_child_results = {}
    owner._lock_path = lambda _: None
    owner.lifecycle = NS(read_lifecycle_view=Mock(return_value=NS(child_assignments=assignments, child_results=results)))
    monkeypatch.setattr(delegation, "_CrossProcessFileLock", lambda _: nullcontext())
    return owner


def no_history(*_args, **_kwargs):
    pytest.fail("live child maintenance reopened settled history")


def test_no_child_uses_one_view_and_no_history(monkeypatch):
    owner = controller(monkeypatch)
    owner._records = no_history
    assert owner.maintain_live_children("task") is False
    assert owner.lifecycle.read_lifecycle_view.call_count == 1


@pytest.mark.parametrize("name_pending,budget_pending", [(False, False), (True, False), (False, True), (True, True)])
def test_only_unfinished_postcommit_responsibilities_are_repaired(monkeypatch, name_pending, budget_pending):
    result = NS(assignment_id="child", child_result_record_id="result", task_execution_id="task")
    assignment = NS(
        assignment_id="child", child_result_record_id="result",
        child_name_lease=NS(state=NameLeaseState.RESERVED if name_pending else NameLeaseState.RELEASED),
        delivery_state=ChildDeliveryState.COMMITTED,
    )
    owner = controller(monkeypatch, (assignment,), (result,))
    if not budget_pending:
        owner._mark_result_budget_closed(result)
    report = NS(assignment_id="child")
    owner._latest_by_assignment = Mock(return_value={}) if budget_pending else no_history
    owner._records = Mock(return_value=(NS(report=report),)) if budget_pending else no_history

    def release(_result):
        assignment.child_name_lease.state = NameLeaseState.RELEASED

    owner._ensure_name_released = Mock(side_effect=release)
    owner._ensure_budget_closed = Mock(side_effect=lambda _report, accepted: owner._mark_result_budget_closed(accepted))
    assert owner.maintain_live_children("task") is True
    assert owner._ensure_name_released.call_count == int(name_pending)
    assert owner._ensure_budget_closed.call_count == int(budget_pending)
    owner._records = owner._latest_by_assignment = no_history
    owner._ensure_name_released = owner._ensure_budget_closed = no_history
    assert owner.maintain_live_children("task") is True


def test_running_child_observes_runtime_without_reading_result_intents(monkeypatch):
    assignment = NS(
        assignment_id="child", child_result_record_id=None,
        work_disposition=ChildWorkDisposition.RUNNING, resource_state=ChildResourceState.LEASED,
        current_generation=1, current_session_id="session",
    )
    owner = controller(monkeypatch, (assignment,))
    owner._result_intent = no_history
    owner.runtime_port = NS(
        observe=Mock(return_value=NS(
            task_execution_id="task", assignment_id="child", generation=1,
            state=ChildRuntimeObservationState.ACTIVE, session_id="session",
        )),
        verify_observation=lambda *_args, **_kwargs: True,
    )
    assert owner.maintain_live_children("task") is False
    owner.runtime_port.observe.assert_called_once()
