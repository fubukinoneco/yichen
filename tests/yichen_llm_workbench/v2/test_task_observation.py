from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2.contracts import OwnerRef, TaskOriginKind
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from core.yichen_llm_workbench.v2.lifecycle import LifecycleError
from core.yichen_llm_workbench.v2.standard_control_port import ControlCommandService
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    CONTROL_TASK_OBSERVATION_READ_AUTHORITY, ControlDisclosureClass, ControlTaskScope,
    StandardControlCallerGrant, StandardPortAuthorizationError,
    StandardPortProtocolError, StandardTaskCallerGrant,
)
from core.yichen_llm_workbench.v2.standard_task_port import StandardTaskPortService
from core.yichen_llm_workbench.v2.standard_task_refs import final_public_task_ref
from core.yichen_llm_workbench.v2.store import FinalLedgerStore, TaskExecutionStore
from tests.yichen_llm_workbench.v2.test_final_records import _create_live_task
from tests.yichen_llm_workbench.v2.test_standard_port_runtime import _standard_terminal_record
from tests.yichen_llm_workbench.v2.test_terminal_reports import _acknowledge
from core.yichen_llm_workbench.v2.terminal_reports import TerminalReportAckDisposition


def _observer():
    return StandardControlCallerGrant(
        owner=OwnerRef(owner_namespace="workbench/sidecar", owner_id="observer"),
        caller_ref="caller:desktop-observer", authentication_context_ref="auth:observer",
        authenticated=True, disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
        task_scope=ControlTaskScope.WORKBENCH_MANAGEMENT,
        authority_refs=(CONTROL_TASK_OBSERVATION_READ_AUTHORITY,),
    )


def _stack(root):
    task_store, final_store = TaskExecutionStore(root), FinalLedgerStore(root)
    settings = SimpleNamespace(snapshot=lambda: SimpleNamespace(
        settings=SimpleNamespace(agent_name_display_locale=DisplayLanguage.EN)
    ))

    def unavailable_view(_execution_id):
        raise LifecycleError("private-diagnostic-detail-must-not-leak")

    dependencies = dict(
        control_settings=settings, task_store=task_store, final_store=final_store,
        lifecycle=SimpleNamespace(read_lifecycle_view=unavailable_view), clock=lambda: 100,
    )
    control = ControlCommandService(
        **dependencies, budget=object(), scheduler=object(), provider_health=lambda: {},
    )
    ordinary = StandardTaskPortService(
        **dependencies, admission=SimpleNamespace(authenticate_origin=lambda origin: origin),
    )
    return control, ordinary, task_store, final_store


def _request(operation, **fields):
    return {"schema_version": "2.0", "operation": operation, **fields}


def _current_observation_stack():
    from core.yichen_llm_workbench.v2 import standard_port_contracts as p
    from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState, TaskPhase, TerminalDisposition
    from core.yichen_llm_workbench.v2.task_runtime_ports import CurrentControlPortService

    def session(index, state):
        terminal = state is TaskLifecycleState.TERMINAL
        summary = p.StandardTaskSummary(
            execution_ref="task:" + f"{index:064x}", task_port_ref="port:test",
            lifecycle_state=state, phase=None if terminal else TaskPhase.INITIALIZING,
            terminal_disposition=TerminalDisposition.COMPLETED if terminal else None,
            display=p.StandardTaskDisplaySnapshot(display_locale=DisplayLanguage.EN,
                display_name="Task", display_title="Activity task"),
            created_at_unix_ms=index, updated_at_unix_ms=index,
            finalized_at_unix_ms=index if terminal else None,
        )
        return SimpleNamespace(lifecycle=state, terminal_disposition=summary.terminal_disposition,
            summary=summary, spec=SimpleNamespace(caller=SimpleNamespace(origin=SimpleNamespace(
                owner=_observer().owner, origin_kind=TaskOriginKind.WORKBENCH_USER))))

    live = tuple(session(index, state) for index, state in enumerate((
        TaskLifecycleState.QUEUED, TaskLifecycleState.ACTIVE,
        TaskLifecycleState.WAITING_FOR_BEICHEN, TaskLifecycleState.CANCELLING,
        TaskLifecycleState.FINALIZING,
    ), start=1))
    history = session(6, TaskLifecycleState.TERMINAL)
    reads = []

    def all_sessions():
        reads.append("history")
        return (*live, history)

    control = CurrentControlPortService(
        coordinator=SimpleNamespace(sessions=lambda: live),
        task_port=SimpleNamespace(sessions=all_sessions, summary=lambda item: item.summary),
        authenticate_caller=lambda caller: True,
    )
    return control, live, history, reads


def test_current_live_observation_skips_history_preserves_summary_and_cursor():
    control, live, history, reads = _current_observation_stack()
    states = [item.lifecycle.value for item in live]
    request = _request("llm.control.observation.task.list", lifecycle_states=states, limit=2)
    first = control.dispatch(request, caller=_observer())
    assert not reads
    second = control.dispatch({**request, "cursor": first.next_cursor}, caller=_observer())
    third = control.dispatch({**request, "cursor": second.next_cursor}, caller=_observer())
    assert not reads
    observed = (*first.tasks, *second.tasks, *third.tasks)
    assert [item.execution_ref for item in observed] == [item.summary.execution_ref for item in live]
    assert third.next_cursor is None
    assert all(item == control._summary(source) for item, source in zip(observed, live))
    with pytest.raises(StandardPortProtocolError, match="cursor"):
        control.dispatch({**request, "cursor": first.next_cursor},
            caller=_observer().model_copy(update={"caller_ref": "caller:foreign"}))

    unfiltered = control.dispatch(_request("llm.control.observation.task.list"), caller=_observer())
    assert reads == ["history"]
    assert len(unfiltered.tasks) == 6
    terminal = control.dispatch(_request("llm.control.observation.task.list",
        lifecycle_states=["active", "terminal"]), caller=_observer())
    assert reads == ["history", "history"]
    assert {item.execution_ref for item in terminal.tasks} == {live[1].summary.execution_ref, history.summary.execution_ref}


def test_current_live_observation_retains_authorization_before_reading_sources():
    control, _, _, reads = _current_observation_stack()

    def forbidden_read():
        raise AssertionError("unauthorized observation must not read task sources")

    control.coordinator.sessions = forbidden_read
    control.task_port.sessions = forbidden_read
    for changes in ({"task_scope": ControlTaskScope.OWNER}, {"authority_refs": ("workbench.control.diagnostics.read",)}):
        with pytest.raises(StandardPortAuthorizationError):
            control.dispatch(_request("llm.control.observation.task.list", lifecycle_states=["active"]),
                caller=_observer().model_copy(update=changes))
    control.authenticate_caller = lambda caller: False
    with pytest.raises(StandardPortAuthorizationError):
        control.dispatch(_request("llm.control.observation.task.list", lifecycle_states=["active"]), caller=_observer())
    assert not reads


def test_current_task_history_cannot_supply_live_or_recovered_tasks():
    from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState
    from core.yichen_llm_workbench.v2.task_runtime_ports import CurrentTaskPortService

    live = SimpleNamespace(lifecycle=TaskLifecycleState.ACTIVE, spec=SimpleNamespace(execution_id="live"))
    port = CurrentTaskPortService(coordinator=SimpleNamespace(sessions=lambda: ()),
        authenticate_origin=lambda origin: origin,
        history_port=SimpleNamespace(sessions=lambda: (live,)))
    with pytest.raises(ValueError, match="non-executable terminal"):
        port.sessions()


def test_observer_all_origins_and_final_dedup_preserve_ordinary_scope(tmp_path):
    control, ordinary, task_store, final_store = _stack(tmp_path / "person-a")
    records = []
    kinds = (TaskOriginKind.WORKBENCH_USER, TaskOriginKind.COMPONENT,
             TaskOriginKind.BEICHEN, TaskOriginKind.MODULE)
    for index, kind in enumerate(kinds):
        record = _standard_terminal_record(
            f"observation-{index}", caller_ref=f"caller:private-{index}",
            finalized_at_unix_ms=20 + index,
        ).model_copy(update={
            "origin_kind": kind,
            "owner": OwnerRef(owner_namespace="person/workbench", owner_id=f"owner-{index}"),
        })
        _create_live_task(task_store, record)
        if kind is not TaskOriginKind.MODULE:
            final_store.commit_final_record(record, task_store=task_store)
        records.append(record)
    observer = _observer()
    first = control.dispatch(_request("llm.control.observation.task.list", limit=2), caller=observer)
    second = control.dispatch(_request(
        "llm.control.observation.task.list", limit=2, cursor=first.next_cursor,
    ), caller=observer)
    tasks = (*first.tasks, *second.tasks)
    assert len(tasks) == len({task.execution_ref for task in tasks}) == 4
    assert {task.origin_kind for task in tasks} == set(kinds)
    assert second.next_cursor is None
    terminal = control.dispatch(_request(
        "llm.control.observation.task.list", terminal_dispositions=["completed"],
    ), caller=observer)
    assert len(terminal.tasks) == 3
    active = control.dispatch(_request(
        "llm.control.observation.task.list", lifecycle_states=["finalizing"],
    ), caller=observer)
    assert len(active.tasks) == 1

    component = records[1]
    projection, _ = task_store.load_projections(component.task_execution_id)
    grant = StandardTaskCallerGrant(
        origin=projection.task_execution.origin, allowed_task_port_refs=("port:test",),
    )
    scoped = ordinary.dispatch(_request("llm.task.list"), caller=grant)
    assert [task.execution_ref for task in scoped.tasks] == [final_public_task_ref(component)]
    hidden = ordinary.dispatch(_request(
        "llm.task.get", execution_ref=final_public_task_ref(records[2]),
    ), caller=grant)
    assert hidden.disposition.value == "not_found"
    assert not ordinary.dispatch(_request("llm.task.list"), caller=grant.model_copy(
        update={"allowed_task_port_refs": ("port:foreign",)},
    )).tasks

    detail = control.dispatch(_request(
        "llm.control.observation.task.get", execution_ref=final_public_task_ref(component),
    ), caller=observer)
    assert detail.disposition.value == "final"
    assert detail.observation.main_agent.display_name == detail.task.display.display_name
    assert detail.observation_error is None
    payload = detail.model_dump_json()
    for secret in (component.task_execution_id, component.caller_ref, component.owner.owner_id,
                   component.main_agent.identity.agent_id, str(tmp_path), "authentication_context_ref"):
        assert secret not in payload

    pending = control.dispatch(_request(
        "llm.control.observation.task.get", execution_ref=active.tasks[0].execution_ref,
    ), caller=observer)
    assert pending.task is not None and pending.error is None
    assert pending.observation is None
    assert pending.observation_error.code == "control_observation_unavailable"
    assert "private-diagnostic-detail" not in pending.model_dump_json()

    other_control, _, _, _ = _stack(tmp_path / "person-b")
    assert not other_control.dispatch(_request("llm.control.observation.task.list"), caller=observer).tasks
    assert other_control.dispatch(_request(
        "llm.control.observation.task.get", execution_ref=final_public_task_ref(component),
    ), caller=observer).disposition.value == "not_found"
    with pytest.raises(StandardPortProtocolError, match="cursor"):
        control.dispatch(_request(
            "llm.control.observation.task.list", cursor=first.next_cursor,
        ), caller=observer.model_copy(update={"caller_ref": "caller:another-observer"}))


@pytest.mark.parametrize("operation", (
    "llm.control.apply", "llm.control.task.cancel", "llm.control.task.fuse",
    "llm.control.managed-catalog.reconfigure",
))
def test_observer_cannot_use_control_mutations(tmp_path, operation):
    control, _, _, _ = _stack(tmp_path)
    with pytest.raises(StandardPortAuthorizationError):
        control.dispatch(_request(operation), caller=_observer())


def test_observation_requires_private_authority_and_management_scope(tmp_path):
    control, _, _, _ = _stack(tmp_path)
    for changes in (
        {"task_scope": ControlTaskScope.OWNER},
        {"authority_refs": ("workbench.control.diagnostics.read",)},
    ):
        with pytest.raises(StandardPortAuthorizationError):
            control.dispatch(_request("llm.control.observation.task.list"), caller=_observer().model_copy(update=changes))
    with pytest.raises(StandardPortProtocolError):
        control.dispatch(_request("llm.control.observation.task.list", caller_scope={}), caller=_observer())


@pytest.mark.parametrize("state", ("pending", "accepted", "dropped"))
def test_observation_reports_receipt_without_ack_or_business_success(tmp_path, state):
    control, _, task_store, final_store = _stack(tmp_path)
    record = _standard_terminal_record(
        "delivery-observation", caller_ref="caller:delivery-test", finalized_at_unix_ms=20,
    ).model_copy(update={
        "terminal_reason": "Authorization: Bearer private_access_123456\n" + ("result " * 900).rstrip(),
    })
    _create_live_task(task_store, record)
    final_store.commit_final_record(record, task_store=task_store)
    if state != "pending":
        _acknowledge(
            final_store, record,
            disposition=TerminalReportAckDisposition(state),
            reason="Receiver rejected the requested format." if state == "dropped" else None,
        )
    detail = control.dispatch(_request(
        "llm.control.observation.task.get", execution_ref=final_public_task_ref(record),
    ), caller=_observer())
    assert detail.delivery.state == state
    assert detail.delivery_error is None
    assert len(detail.delivery.result_summary) == 4096
    assert detail.delivery.result_summary_truncated
    assert "private_access_123456" not in detail.model_dump_json()
    assert detail.task.terminal_disposition.value == "completed"
    receipt = final_store.terminal_reports.receipt_for(record)
    if state == "pending":
        assert receipt is None
        assert detail.delivery.acknowledged_at_unix_ms is None
    else:
        assert receipt.disposition.value == state
        assert detail.delivery.acknowledged_at_unix_ms == receipt.acknowledged_at_unix_ms


def test_delivery_observation_failure_does_not_hide_task_outcome(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.store import StoreUnavailableError
    control, _, task_store, final_store = _stack(tmp_path)
    record = _standard_terminal_record(
        "delivery-observation-unavailable", caller_ref="caller:delivery-test", finalized_at_unix_ms=20,
    )
    _create_live_task(task_store, record)
    final_store.commit_final_record(record, task_store=task_store)

    def fail(*args):
        raise StoreUnavailableError("private-store-location")

    monkeypatch.setattr(type(final_store.terminal_reports), "receipt_for", fail)
    detail = control.dispatch(_request(
        "llm.control.observation.task.get", execution_ref=final_public_task_ref(record),
    ), caller=_observer())
    assert detail.task.terminal_disposition.value == "completed"
    assert detail.delivery is None
    assert detail.delivery_error.code == "control_delivery_observation_unavailable"
    assert "private-store-location" not in detail.model_dump_json()
