"""Completed delivery handles retain identity, not executable input graphs."""
import gc
import weakref
from dataclasses import replace
from datetime import datetime, timezone
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2.business_journal import BusinessJournal
from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState, TerminalDisposition
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from core.yichen_llm_workbench.v2.managed_provider_wire import build_current_task_wire
from core.yichen_llm_workbench.v2.provider_media import MaterializedProviderInputs, ManagedProviderTextInput
from core.yichen_llm_workbench.v2 import standard_port_contracts as p
from core.yichen_llm_workbench.v2.task_runtime_coordinator import CurrentTaskCoordinator, CurrentTaskSpec, CurrentTerminalTaskSpec
from core.yichen_llm_workbench.v2.task_runtime_ports import CurrentTaskPortService, CurrentControlPortService
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeTaskRegistry, RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeDataRef
from .test_task_runtime_protocol import state
from .test_task_runtime_budget import _policy
from tests.yichen_llm_workbench.v2.test_standard_port_runtime import _origin
from tests.yichen_llm_workbench.v2.test_standard_port_contracts import _submit_payload
from tests.yichen_llm_workbench.v2.test_unified_tools import _registry_context, _common_descriptor, _owner


@pytest.fixture
def environment(tmp_path):
    registry = RuntimeTaskRegistry()
    journal = BusinessJournal(tmp_path / "journal")
    references, released = {}, []
    caller = p.StandardTaskCallerGrant(origin=_origin("retention-test"), allowed_task_port_refs=("port:test",))
    request = p.StandardTaskSubmitRequest.model_validate(_submit_payload(), strict=False)

    def build(caller, request, execution_id):
        initial = state()
        build_current_task_wire(initial)
        text = ManagedProviderTextInput(source_scope="task-file", public_ref="file:input",
            media_type="text/plain", content="Retained only while executable. " * 1000)
        inputs = MaterializedProviderInputs(model_safe_text_inputs=(text,))
        references[execution_id] = (weakref.ref(initial), weakref.ref(inputs), weakref.ref(text))
        _, envelope, _ = _registry_context(_common_descriptor(), execution_id=execution_id)
        return CurrentTaskSpec(execution_id=execution_id, root_execution_id=execution_id, parent_execution_id=None,
            caller=caller, request=request,
            display=p.StandardTaskDisplaySnapshot(display_locale=DisplayLanguage.EN, display_name="Orion", display_title="Analyst"),
            state=initial, route={"route": "model"}, parameters={}, budget_policy=_policy(),
            envelope=envelope, agent_owner=_owner(execution_id), context_limit_tokens=10000, materialized_inputs=inputs)

    kernel = SimpleNamespace(retire_current_task=lambda *_args: None,
        release_retired_root_inputs=lambda session: released.append(session.execution_id),
        release_acknowledged_inputs=lambda session: None)
    coordinator = CurrentTaskCoordinator(kernel=kernel, registry=registry,
        provider=SimpleNamespace(release_session=lambda owner: None),
        tools=SimpleNamespace(bind_task=lambda **kwargs: None, release_task=lambda execution_id: None),
        journal=journal, spec_factory=build, child_spec_factory=None,
        clock=lambda: datetime(2026, 9, 25, tzinfo=timezone.utc))
    coordinator._run = lambda session: None
    port = CurrentTaskPortService(coordinator=coordinator, authenticate_origin=lambda origin: origin)
    yield SimpleNamespace(coordinator=coordinator, port=port, caller=caller, request=request,
        references=references, released=released, journal=journal)
    coordinator.join()
    journal.close()


def finish(env, session):
    session.future.result()
    env.coordinator._finish(session, TerminalDisposition.FAILED, "Task failed without a provider result.", None)


def test_completed_payloads_collect_without_changing_public_delivery(environment):
    env = environment
    current = env.coordinator.admit(env.caller, env.request)
    before = env.port.execution_ref(current)
    initial_ref, inputs_ref, text_ref = env.references[current.execution_id]
    assert initial_ref().__dict__["_managed_task_state_utf8"]
    finish(env, current)
    gc.collect()
    assert initial_ref() is inputs_ref() is text_ref() is None
    assert type(current.spec) is CurrentTerminalTaskSpec
    assert current.spec.request.goal == env.request.goal
    assert env.released == [current.execution_id]
    assert env.coordinator.admit(env.caller, env.request) is current
    assert env.port.execution_ref(current) == before
    response = env.port.dispatch({"schema_version": "2.0", "operation": "llm.task.get", "execution_ref": before}, caller=env.caller)
    assert response.task.lifecycle_state is TaskLifecycleState.TERMINAL
    listed = env.port.dispatch({"schema_version": "2.0", "operation": "llm.task.list", "limit": 10}, caller=env.caller)
    assert tuple(item.execution_ref for item in listed.tasks) == (before,)
    reports = env.port.dispatch({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull", "limit": 1}, caller=env.caller).reports
    report, = reports
    ack = {"schema_version": "2.0", "operation": "llm.task.terminal-report.ack", "caller_idempotency_key": "ack-once",
        "report_ref": report.report_ref, "disposition": "accepted", "reason": None}
    first = env.port.dispatch(ack, caller=env.caller)
    assert env.port.dispatch(ack, caller=env.caller) == first
    changed = env.request.model_dump(mode="json")
    changed["goal"] = "A different task with the same idempotency key."
    with pytest.raises(p.StandardPortProtocolError) as caught:
        env.port.dispatch(changed, caller=env.caller)
    assert caught.value.error.code == "task_idempotency_conflict"


def test_active_and_unknown_payloads_are_not_compacted(environment):
    env = environment
    current = env.coordinator.admit(env.caller, env.request)
    original = current.spec
    assert env.coordinator.compact_retired_session(current) is False
    token = current.owner.claim_attempt(expected=current.owner.snapshot().version, command_id="claim",
        attempt_id="uncertain", kind=RuntimeAttemptKind.TOOL, request_ref=RuntimeDataRef("request")).attempt
    current.owner.mark_dispatched(expected=current.owner.snapshot().version, command_id="dispatch", token=token)
    current.owner.accept_result(command_id="unknown", token=token, outcome=RuntimeAttemptStatus.UNKNOWN,
        result_ref=RuntimeDataRef("unknown-result"), usage_ref=RuntimeDataRef("unknown-usage"))
    finish(env, current)
    assert env.coordinator.compact_retired_session(current) is False
    assert current.spec is original and env.released == []
    assert all(ref() is not None for ref in env.references[current.execution_id])


def test_child_waits_for_parent_delivery_before_compacting(environment):
    env = environment
    child = env.coordinator.admit(env.caller, env.request)
    child.spec = replace(child.spec, parent_execution_id="parent")
    finish(env, child)
    assert type(child.spec) is CurrentTaskSpec
    assert env.coordinator.compact_retired_session(child) is False
    child.parent_delivery_complete = True
    assert env.coordinator.compact_retired_session(child) is True
    gc.collect()
    assert all(ref() is None for ref in env.references[child.execution_id])
    assert env.released == []


@pytest.mark.parametrize("action", ("list", "status", "read"))
def test_child_coordination_projects_completed_compacted_child(environment, action):
    from core.yichen_llm_workbench.v2.tools.child_coordination import create_child_coordination_tool_components
    env = environment
    parent = env.coordinator.admit(env.caller, env.request)
    child = env.coordinator.admit(env.caller, env.request.model_copy(update={"caller_idempotency_key": "child-request"}))
    child.spec = replace(child.spec, parent_execution_id=parent.execution_id)
    parent.children[child.execution_id] = child
    finish(env, child)
    child.parent_delivery_complete = True
    assert env.coordinator.compact_retired_session(child)
    backend = create_child_coordination_tool_components(checked_at_unix_ms=1).backend
    backend.bind_current(env.coordinator)
    arguments = {"action": action}
    if action != "list":
        arguments["assignment_id"] = child.execution_id
    # Exercise the real business projection; dispatch authority has separate tests.
    payload = backend._read_payload(SimpleNamespace(execution_id=parent.execution_id, arguments=arguments),
        context=None, allow_wait=False)
    row, = payload["assignments"]
    assert row["assignment_id"] == child.execution_id
    assert row["result_available"] and row["resource_state"] == "released"
    if action != "list":
        assert row["delegated_objective"] == env.request.goal


@pytest.mark.parametrize("action", ("cancel", "fuse"))
def test_control_command_and_receipt_hold_terminal_condition(environment, monkeypatch, action):
    from core.yichen_llm_workbench.v2.sidecar_runtime import _sidecar_grants
    env = environment
    current = env.coordinator.admit(env.caller, env.request)
    current.future.result()
    control = CurrentControlPortService(coordinator=env.coordinator, task_port=env.port,
        authenticate_caller=lambda caller: True)
    caller = _sidecar_grants("retention-control-test")[1].model_copy(update={"owner": env.caller.origin.owner})
    original = getattr(env.coordinator, action)

    def checked(session, *args, **kwargs):
        assert session.changed._is_owned()
        return original(session, *args, **kwargs)

    monkeypatch.setattr(env.coordinator, action, checked)
    request = {"schema_version": "2.0", "operation": "llm.control.task." + action,
        "caller_idempotency_key": "control-once", "execution_ref": env.port.execution_ref(current),
        "reason": "Requested by management"}
    response = control.dispatch(request, caller=caller)
    assert response.receipt.resulting_generation == 1
    finish(env, current)
    assert type(current.spec) is CurrentTerminalTaskSpec
    replay = control.dispatch(request, caller=caller)
    assert replay.receipt.replayed
    terminal = control.dispatch({**request, "caller_idempotency_key": "after-terminal"}, caller=caller)
    expected = p.ControlTaskCancelDisposition.ALREADY_TERMINAL if action == "cancel" else p.ControlTaskFuseDisposition.ALREADY_TERMINAL
    assert terminal.disposition is expected


def test_control_observation_snapshot_holds_terminal_condition(environment, monkeypatch):
    env = environment
    current = env.coordinator.admit(env.caller, env.request)
    current.future.result()
    control = CurrentControlPortService(coordinator=env.coordinator, task_port=env.port)
    snapshot = current.owner.snapshot

    def checked():
        assert current.changed._is_owned()
        return snapshot()

    monkeypatch.setattr(current.owner, "snapshot", checked)
    assert control._state(current).generation == 1
