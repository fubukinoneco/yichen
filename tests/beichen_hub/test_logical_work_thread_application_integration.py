from __future__ import annotations

from pathlib import Path

import pytest

from core.beichen_hub import (
    BeichenApplication,
    HubRuntimeError,
    HubResponse,
    HubResponseKind,
    HubRunStatus,
    LLMCoreMaintenanceConfig,
    LogicalWorkThreadStatus,
    ResponseTextItem,
    ReplyTarget,
    SourceContext,
    ResponseDeliveryStatus,
    SameActorConfirmationPolicy,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import (
    InteractionKind,
    OutboundIntentStatus,
    OutboundRouteProjection,
    OutboundSendRequest,
    PendingInteraction,
    canonical_json_hash,
    new_invocation_id,
    new_tool_call_id,
    response_id_for_emission,
    utc_now,
)
from core.beichen_hub.xingshi_graph.notebook_v3 import ThreadLedgerRef

from .runtime_factories import message_event


def _start_composed_stores(app: BeichenApplication) -> None:
    """Start the real application stores without a live model worker race."""

    app.runtime_evidence.start()
    app.xingshi_graph.start()
    app.runtime_state.start()


def _stop_composed_stores(app: BeichenApplication) -> None:
    try:
        app.runtime_state.stop()
    finally:
        try:
            app.xingshi_graph.stop()
        finally:
            app.runtime_evidence.stop()


def _register_run(
    app: BeichenApplication,
    key: str,
) -> tuple[object, str]:
    event = message_event(key, session_id=f"lwt-app:{key}")
    result = app.runtime_state.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    assert result.scheduled is True
    app.runtime_state.logical_work_threads.bind_run(result.run_id)
    gate = app.runtime_state.logical_work_threads.prepare_for_model(result.run_id)
    assert gate.ready is True
    return event, str(result.run_id)


def _complete_run(app: BeichenApplication, run_id: str) -> None:
    lease_id = f"application-integration:{run_id}"
    claimed = app.runtime_state.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=lease_id,
    )
    app.runtime_state.run_repository.replace_state(
        run_id,
        expected_revision=claimed.state.revision,
        state=claimed.state.transition(HubRunStatus.COMPLETED),
        generation=1,
        lease_id=lease_id,
    )
    parked = app.runtime_state.logical_work_threads.park_after_terminal_run(run_id)
    assert parked is not None
    assert parked.status == LogicalWorkThreadStatus.PARKED


def _ledger_ref(app: BeichenApplication, run_id: str) -> ThreadLedgerRef:
    ref = app.runtime_state.logical_work_threads.thread_for_run(run_id).ref
    return ThreadLedgerRef(
        logical_work_thread_id=ref.thread_id,
        thread_work_generation=ref.generation,
    )


@pytest.fixture
def composed_app(tmp_path: Path, config_dir: Path):
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    _start_composed_stores(app)
    try:
        yield app
    finally:
        _stop_composed_stores(app)


def test_application_host_control_derives_normal_cancel_and_handoff_proofs(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app

    _, completed_run_id = _register_run(app, "lwt-host-normal")
    _complete_run(app, completed_run_id)
    normal = app.work_thread_host_control.request_goal_completion_release(
        completed_run_id
    )
    assert normal.status == LogicalWorkThreadStatus.RELEASED
    assert normal.release_reason == "goal_completed_ledger_destroyed"

    _, cancelled_run_id = _register_run(app, "lwt-host-cancel")
    cancelled = app.runtime.cancel_run(
        cancelled_run_id,
        reason="application integration cancellation",
    )
    assert cancelled.status == HubRunStatus.CANCELLED
    cancellation = app.work_thread_host_control.request_authorized_cancellation_release(
        cancelled_run_id
    )
    assert cancellation.status == LogicalWorkThreadStatus.RELEASED
    assert cancellation.release_reason == "authorized_cancellation_ledger_destroyed"

    _, source_run_id = _register_run(app, "lwt-host-handoff-source")
    _, target_run_id = _register_run(app, "lwt-host-handoff-target")
    _complete_run(app, source_run_id)
    handoff = app.work_thread_host_control.request_handoff_completed_release(
        source_run_id=source_run_id,
        target_run_id=target_run_id,
    )
    assert handoff.status == LogicalWorkThreadStatus.RELEASED
    assert handoff.release_reason == "handoff_completed_ledger_destroyed"
    assert not hasattr(
        app.work_thread_child_work_registry,
        "issue_goal_completion_proof",
    )


@pytest.mark.parametrize("has_child", [False, True])
def test_native_response_closure_retries_existing_cancel_release_without_cancelling_child(
    composed_app: BeichenApplication, has_child: bool
) -> None:
    app = composed_app
    event = message_event("native-release", actor_id="person-01")
    event = event.model_copy(
        update={
            "source": SourceContext(adapter="native_frontend", instance_id="native-default"),
            "reply_target": ReplyTarget(
                adapter="native_frontend", instance_id="native-default",
                address={"session_id": "session-1"},
            ),
        }
    )
    submitted = app.runtime_state.run_repository.register_event(
        event, scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    run_id = submitted.run_id
    ref = app.runtime_state.logical_work_threads.bind_run(run_id)
    assert app.runtime_state.logical_work_threads.prepare_for_model(run_id).ready
    if has_child:
        app.work_thread_host_control.register_workbench_callback(
            owner_run_id=run_id, callback_id="independent-child"
        )
    response = HubResponse(
        response_id=response_id_for_emission(run_id, "native-unsent"),
        run_id=run_id, inbound_event_id=event.event_id, sequence=1,
        kind=HubResponseKind.PROGRESS, reply_target=event.reply_target,
        items=[ResponseTextItem(text="Unsent progress.")],
    )
    app.runtime_state.response_outbox.enqueue(response, emission_key="native-unsent")
    app.runtime_state.run_repository.cancel_if_active(run_id, "user_cancelled")
    app.runtime_state.logical_work_threads.park_after_terminal_run(run_id)
    proof = app.work_thread_host_control.issue_authorized_cancellation_proof(run_id)
    with pytest.raises(HubRuntimeError) as blocked:
        app.runtime_state.logical_work_threads.request_release(terminal_proof_id=proof.proof_id)
    assert f"pending_response:{response.response_id}" in blocked.value.details["blockers"]
    staged = app.runtime_state.logical_work_thread_repository.pending_release_proof_for_run(run_id)
    assert staged is not None and staged.proof_id == proof.proof_id

    app.runtime.close_native_conversation(run_id, reason_code="native_conversation_cancelled")
    closed = app.runtime.inspect_response(response.response_id)
    assert closed.status == ResponseDeliveryStatus.DEAD_LETTER
    assert closed.sent_at is None
    thread = app.runtime_state.logical_work_threads.thread_for_run(run_id)
    if has_child:
        assert thread.status == LogicalWorkThreadStatus.PARKED
        children = app.runtime_state.logical_work_thread_repository.list_child_work(ref)
        assert len(children) == 1
        assert children[0].child_key == "independent-child"
        assert children[0].status.value == "registered"
    else:
        assert thread.status == LogicalWorkThreadStatus.RELEASED
        assert thread.release_reason == "authorized_cancellation_ledger_destroyed"


def test_blocked_cancel_and_handoff_keep_exact_release_intent_until_response_ack(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app

    _, cancelled_run_id = _register_run(app, "lwt-cancel-deferred")
    cancellation_callback_id = "cancel-deferred-callback"
    app.work_thread_host_control.register_workbench_callback(
        owner_run_id=cancelled_run_id,
        callback_id=cancellation_callback_id,
    )
    app.runtime.cancel_run(cancelled_run_id, reason="deferred cancellation")
    with pytest.raises(HubRuntimeError) as cancelled_blocked:
        app.work_thread_host_control.request_authorized_cancellation_release(
            cancelled_run_id
        )
    assert cancelled_blocked.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
    cancel_thread = app.runtime_state.logical_work_threads.thread_for_run(
        cancelled_run_id
    )
    assert cancel_thread.status == LogicalWorkThreadStatus.PARKED
    assert cancel_thread.release_requested is False
    cancellation_intent = (
        app.runtime_state.logical_work_thread_repository.pending_release_proof_for_run(
            cancelled_run_id
        )
    )
    assert cancellation_intent is not None
    assert cancellation_intent.terminal_kind.value == "authorized_cancellation"

    app.work_thread_host_control.settle_workbench_callback(
        owner_run_id=cancelled_run_id,
        callback_id=cancellation_callback_id,
    )
    terminal_observer = app.runtime._terminal_run_observer  # noqa: SLF001
    assert terminal_observer is not None
    terminal_observer(cancelled_run_id)
    cancelled_released = app.runtime_state.logical_work_threads.thread_for_run(
        cancelled_run_id
    )
    assert cancelled_released.status == LogicalWorkThreadStatus.RELEASED
    assert (
        cancelled_released.release_reason
        == "authorized_cancellation_ledger_destroyed"
    )

    source_event, source_run_id = _register_run(app, "lwt-handoff-deferred")
    _, target_run_id = _register_run(app, "lwt-handoff-deferred-target")
    _complete_run(app, source_run_id)
    handoff_response = HubResponse(
        response_id=response_id_for_emission(source_run_id, "handoff-deferred"),
        run_id=source_run_id,
        inbound_event_id=source_event.event_id,
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=source_event.reply_target,
        items=[ResponseTextItem(text="handoff response")],
    )
    app.runtime_state.response_outbox.enqueue(
        handoff_response,
        emission_key="handoff-deferred",
    )
    with pytest.raises(HubRuntimeError) as handoff_blocked:
        app.work_thread_host_control.request_handoff_completed_release(
            source_run_id=source_run_id,
            target_run_id=target_run_id,
        )
    assert handoff_blocked.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
    handoff_thread = app.runtime_state.logical_work_threads.thread_for_run(
        source_run_id
    )
    assert handoff_thread.status == LogicalWorkThreadStatus.PARKED
    assert handoff_thread.release_requested is False
    handoff_intent = (
        app.runtime_state.logical_work_thread_repository.pending_release_proof_for_run(
            source_run_id
        )
    )
    assert handoff_intent is not None
    assert handoff_intent.terminal_kind.value == "handoff_completed"
    assert handoff_intent.handoff_target_ref == (
        app.runtime_state.logical_work_threads.thread_for_run(target_run_id).ref
    )

    handoff_delivery = app.runtime.claim_responses(
        adapter="test",
        instance_id="instance-1",
        consumer_id="deferred-release",
        run_id=source_run_id,
    )[0]
    app.runtime.ack_response(
        handoff_response.response_id,
        consumer_id=handoff_delivery.consumer_id,
        lease_id=handoff_delivery.lease_id,
    )
    handoff_released = app.runtime_state.logical_work_threads.thread_for_run(
        source_run_id
    )
    assert handoff_released.status == LogicalWorkThreadStatus.RELEASED
    assert handoff_released.release_reason == "handoff_completed_ledger_destroyed"


def test_terminal_observer_autonomously_releases_completed_empty_ledger(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app
    _, run_id = _register_run(app, "lwt-autonomous-goal-release")
    _complete_run(app, run_id)

    observer = app.runtime._terminal_run_observer  # noqa: SLF001
    assert observer is not None
    observer(run_id)

    released = app.runtime_state.logical_work_threads.thread_for_run(run_id)
    assert released.status == LogicalWorkThreadStatus.RELEASED
    assert released.release_reason == "goal_completed_ledger_destroyed"

    # Terminal delivery/cleanup hooks may replay the same observation.
    observer(run_id)
    assert (
        app.runtime_state.logical_work_threads.thread_for_run(run_id).status
        == LogicalWorkThreadStatus.RELEASED
    )


def test_terminal_observer_does_not_fence_a_nonempty_long_task_ledger(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app
    _, run_id = _register_run(app, "lwt-autonomous-release-nonempty")
    app.xingshi_graph.notebook_v3_repository.create_task(
        _ledger_ref(app, run_id),
        goal="Continue this logical task after the current Run",
    )
    _complete_run(app, run_id)

    observer = app.runtime._terminal_run_observer  # noqa: SLF001
    assert observer is not None
    observer(run_id)

    retained = app.runtime_state.logical_work_threads.thread_for_run(run_id)
    assert retained.status == LogicalWorkThreadStatus.PARKED
    assert retained.release_requested is False


def test_clear_current_ledger_preserves_notes_and_other_threads_until_normal_retirement(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app
    _, run_id = _register_run(app, "lwt-clear-current")
    _, other_run_id = _register_run(app, "lwt-clear-other")
    repository = app.xingshi_graph.notebook_v3_repository
    current_ref = _ledger_ref(app, run_id)
    other_ref = _ledger_ref(app, other_run_id)
    first = repository.write_task_current(current_ref, goal="Finish the current request")
    repository.create_task(current_ref, goal="Preserve a second historical ledger item")
    other = repository.write_task_current(other_ref, goal="Unrelated queued work")
    repository.set_active_note(
        "temporary_memo",
        content="A shared note must survive task completion.",
        expected_revision=0,
        modified_by="beichen",
    )
    repository.write_task_current(
        current_ref,
        ledger_task_id=first.ledger_task_id,
        current_activity_and_progress="Complete",
    )
    assert repository.release_ready_revision(current_ref) is None

    assert repository.clear_tasks_current(current_ref) == 2
    assert repository.list_tasks(current_ref) == ()
    empty_revision = repository.release_ready_revision(current_ref)
    assert empty_revision is not None
    assert repository.clear_tasks_current(current_ref) == 0
    assert repository.release_ready_revision(current_ref) == empty_revision
    assert repository.list_tasks(other_ref)[0].ledger_task_id == other.ledger_task_id
    assert (
        app.runtime_state.logical_work_threads.thread_for_run(run_id).status
        != LogicalWorkThreadStatus.RELEASED
    )

    _complete_run(app, run_id)
    observer = app.runtime._terminal_run_observer  # noqa: SLF001
    assert observer is not None
    observer(run_id)
    assert (
        app.runtime_state.logical_work_threads.thread_for_run(run_id).status
        == LogicalWorkThreadStatus.RELEASED
    )
    assert repository.list_tasks(other_ref)[0].ledger_task_id == other.ledger_task_id
    memo = next(
        note
        for note in repository.read_active_notes()
        if note.field_key == "temporary_memo"
    )
    assert memo.content == "A shared note must survive task completion."


def test_application_release_waits_for_durable_callback_and_pending_response(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app
    event, run_id = _register_run(app, "lwt-child-and-response")
    callback_id = "bscb_" + "a" * 32
    app.work_thread_child_work_registry.register_workbench_callback(
        owner_run_id=run_id,
        callback_id=callback_id,
    )
    ref = app.runtime_state.logical_work_threads.thread_for_run(run_id).ref
    ledger_ref = _ledger_ref(app, run_id)
    first_task = app.xingshi_graph.notebook_v3_repository.create_task(
        ledger_ref,
        goal="Complete the durable callback handoff",
    )
    second_task = app.xingshi_graph.notebook_v3_repository.create_task(
        ledger_ref,
        goal="Deliver the final response",
    )
    persisted_child = app.runtime_state.logical_work_thread_repository.list_child_work(
        ref
    )
    assert len(persisted_child) == 1
    assert persisted_child[0].child_key == callback_id
    assert persisted_child[0].status.value == "registered"
    _complete_run(app, run_id)
    response = HubResponse(
        response_id=response_id_for_emission(run_id, "lwt-child-response"),
        run_id=run_id,
        inbound_event_id=event.event_id,
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=event.reply_target,
        items=[ResponseTextItem(text="pending application response")],
    )
    app.runtime_state.response_outbox.enqueue(
        response,
        emission_key="lwt-child-response",
    )
    proof = app.work_thread_host_control.issue_goal_completion_proof(run_id)
    with pytest.raises(HubRuntimeError) as blocked:
        app.runtime_state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id
        )
    blockers = blocked.value.details["blockers"]
    assert f"pending_response:{response.response_id}" in blockers
    assert f"workbench_callback:{callback_id}:registered" in blockers

    owner_run_ids = app.work_thread_child_work_registry.settle_workbench_callback(
        owner_run_id=run_id,
        callback_id=callback_id,
    )
    assert owner_run_ids == (run_id,)
    parked = app.work_thread_host_control.request_goal_completion_release_if_ready(
        run_id
    )
    assert parked is not None
    assert parked.status == LogicalWorkThreadStatus.PARKED

    delivery = app.runtime.claim_responses(
        adapter="test",
        instance_id="instance-1",
        consumer_id="application-integration",
        run_id=run_id,
    )[0]
    app.runtime.ack_response(
        response.response_id,
        consumer_id=delivery.consumer_id,
        lease_id=delivery.lease_id,
    )
    assert (
        app.runtime_state.logical_work_threads.thread_for_run(run_id).status
        == LogicalWorkThreadStatus.PARKED
    )
    # A finished response and callback still cannot make two unresolved ledger
    # tasks look like a completed logical work thread.
    app.xingshi_graph.notebook_v3_repository.finish_task(
        ledger_ref,
        first_task.ledger_task_id,
        expected_revision=first_task.revision,
    )
    assert (
        app.work_thread_host_control.request_goal_completion_release_if_ready(
            run_id
        ).status
        == LogicalWorkThreadStatus.PARKED
    )
    app.xingshi_graph.notebook_v3_repository.finish_task(
        ledger_ref,
        second_task.ledger_task_id,
        expected_revision=second_task.revision,
    )
    assert (
        app.work_thread_host_control.request_goal_completion_release_if_ready(
            run_id
        ).status
        == LogicalWorkThreadStatus.RELEASED
    )


def test_application_waiting_run_cannot_issue_goal_completion_proof(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app
    _, run_id = _register_run(app, "lwt-waiting-proof")
    lease_id = f"application-integration-wait:{run_id}"
    claimed = app.runtime_state.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=lease_id,
    )
    pending = PendingInteraction(
        kind=InteractionKind.INPUT,
        requested_by_invocation_id=new_invocation_id(),
        prompt="Wait for the user before closing.",
    )
    app.runtime_state.run_repository.replace_state(
        run_id,
        expected_revision=claimed.state.revision,
        state=claimed.state.transition(
            HubRunStatus.WAITING_FOR_INPUT,
            pending_interaction=pending,
        ),
        generation=1,
        lease_id=lease_id,
    )

    with pytest.raises(HubRuntimeError) as denied:
        app.work_thread_host_control.issue_goal_completion_proof(run_id)
    assert denied.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
    assert denied.value.details["source_status"] == "waiting_for_input"


def test_application_release_waits_for_durable_effects_and_outbound_intent(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app
    _, run_id = _register_run(app, "lwt-application-effects")
    _complete_run(app, run_id)
    outbound = app.runtime_state.outbound_intents.prepare(
        route=OutboundRouteProjection(
            route_id="route_" + "c" * 32,
            owner_id="person-release",
            principal_id="principal-release",
            connector_id="test.release",
            connector_instance="instance-release",
            display_label="Release test",
            channel_kind="test",
            route_revision=1,
            route_fingerprint="b" * 64,
            physical_target={"target": "application-release-test"},
        ),
        request=OutboundSendRequest(
            route_id="route_" + "c" * 32,
            expected_route_revision=1,
            text="outbound effect must settle",
            idempotency_key="application-release-outbound-effect",
            reason="application release readiness test",
        ),
        owner_id="person-release",
        principal_id="principal-release",
        origin_run_id=run_id,
    )
    request = ToolExecutionRequest(
        run_id=run_id,
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        item_index=0,
        capability_id="test.application-release-effect",
        llm_name="test_application_release_effect",
        arguments={"release": True},
        arguments_hash=canonical_json_hash({"release": True}),
        catalog_generation=1,
        catalog_hash="a" * 64,
        runtime_generation=1,
    )
    app.runtime_state.tool_executions.reserve(request)

    proof = app.work_thread_host_control.issue_goal_completion_proof(run_id)
    with pytest.raises(HubRuntimeError) as blocked:
        app.runtime_state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id
        )
    assert set(blocked.value.details["blockers"]) >= {
        f"prepared_outbound_intent:{outbound.intent_id}",
        f"reserved_tool_execution:{run_id}:{request.tool_call_id}",
    }

    now = utc_now()
    app.runtime_state.tool_executions.complete(
        request,
        ToolExecutionResult(
            execution_id=request.execution_id,
            run_id=request.run_id,
            invocation_id=request.invocation_id,
            tool_call_id=request.tool_call_id,
            provider_call_id=request.provider_call_id,
            item_index=request.item_index,
            capability_id=request.capability_id,
            llm_name=request.llm_name,
            status=ToolExecutionStatus.SUCCEEDED,
            output={"ok": True},
            catalog_generation=request.catalog_generation,
            catalog_hash=request.catalog_hash,
            started_at=now,
            finished_at=now,
        ),
    )
    assert (
        app.runtime_state.logical_work_threads.thread_for_run(run_id).status
        == LogicalWorkThreadStatus.PARKED
    )
    app.runtime_state.outbound_intents.transition(
        outbound,
        expected_status=OutboundIntentStatus.PREPARED,
        next_status=OutboundIntentStatus.CANCELLED,
    )

    def accept_feedback(_event, **_scope):
        return type("Receipt", (), {"accepted": True, "duplicate": False})()

    recovery = app.agent_task_maintenance.run_once(
        submit_event=accept_feedback,
    )
    assert recovery["post_ack_release_released"] == 1
    assert (
        app.runtime_state.logical_work_threads.thread_for_run(run_id).status
        == LogicalWorkThreadStatus.RELEASED
    )


def test_application_terminal_observer_settles_durable_managed_child(
    composed_app: BeichenApplication,
) -> None:
    app = composed_app
    _, parent_run_id = _register_run(app, "lwt-managed-child-parent")
    _, child_run_id = _register_run(app, "lwt-managed-child-child")
    app.work_thread_child_work_registry.register_managed_child_run(
        owner_run_id=parent_run_id,
        child_run_id=child_run_id,
    )
    _complete_run(app, parent_run_id)
    proof = app.work_thread_host_control.issue_goal_completion_proof(parent_run_id)
    with pytest.raises(HubRuntimeError) as blocked:
        app.runtime_state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id
        )
    assert any(
        blocker.startswith(f"managed_child_run:{child_run_id}:")
        for blocker in blocked.value.details["blockers"]
    )

    child = app.runtime.cancel_run(
        child_run_id,
        reason="application integration child cancellation",
    )
    assert child.status == HubRunStatus.CANCELLED
    assert (
        app.runtime_state.logical_work_threads.thread_for_run(parent_run_id).status
        == LogicalWorkThreadStatus.RELEASED
    )


def test_application_restart_preserves_multiple_ledger_tasks_until_closed(
    tmp_path: Path,
    config_dir: Path,
) -> None:
    """A physical restart parks one thread and retains every open ledger task."""

    first = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    _start_composed_stores(first)
    try:
        _, run_id = _register_run(first, "lwt-multi-task-restart")
        first_ledger_ref = _ledger_ref(first, run_id)
        first_task = first.xingshi_graph.notebook_v3_repository.create_task(
            first_ledger_ref,
            goal="Preserve first unfinished task",
        )
        second_task = first.xingshi_graph.notebook_v3_repository.create_task(
            first_ledger_ref,
            goal="Preserve second unfinished task",
        )
        _complete_run(first, run_id)
        assert [
            item.ledger_task_id
            for item in first.xingshi_graph.notebook_v3_repository.list_tasks(
                first_ledger_ref
            )
        ] == [first_task.ledger_task_id, second_task.ledger_task_id]
    finally:
        _stop_composed_stores(first)

    restarted = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    restarted.start()
    try:
        restored_thread = restarted.runtime_state.logical_work_threads.thread_for_run(
            run_id
        )
        assert restored_thread.status == LogicalWorkThreadStatus.PARKED
        restored_ledger_ref = _ledger_ref(restarted, run_id)
        assert restored_ledger_ref == first_ledger_ref
        restored_tasks = restarted.xingshi_graph.notebook_v3_repository.list_tasks(
            restored_ledger_ref
        )
        assert [item.ledger_task_id for item in restored_tasks] == [
            first_task.ledger_task_id,
            second_task.ledger_task_id,
        ]

        proof = restarted.work_thread_host_control.issue_goal_completion_proof(run_id)
        with pytest.raises(HubRuntimeError) as blocked:
            restarted.runtime_state.logical_work_threads.request_release(
                terminal_proof_id=proof.proof_id
            )
        assert blocked.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
        assert (
            restarted.runtime_state.logical_work_threads.thread_for_run(run_id).status
            == LogicalWorkThreadStatus.PARKED
        )

        for task in restored_tasks:
            restarted.xingshi_graph.notebook_v3_repository.finish_task(
                restored_ledger_ref,
                task.ledger_task_id,
                expected_revision=task.revision,
            )
        assert (
            restarted.work_thread_host_control.request_goal_completion_release_if_ready(
                run_id
            ).status
            == LogicalWorkThreadStatus.RELEASED
        )
    finally:
        restarted.stop()


def test_application_replays_closing_tombstone_after_restart(
    tmp_path: Path,
    config_dir: Path,
) -> None:
    first = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    _start_composed_stores(first)
    try:
        _, run_id = _register_run(first, "lwt-closing-restart")
        _complete_run(first, run_id)
        ref = first.runtime_state.logical_work_threads.thread_for_run(run_id).ref
        proof = first.work_thread_host_control.issue_goal_completion_proof(run_id)
        first.runtime_state.logical_work_thread_repository.stage_release_request(
            proof.proof_id
        )
        revision = first.thread_ledger_adapter.release_ready_revision(ref)
        assert revision is not None
        first.runtime_state.logical_work_thread_repository.begin_closing(
            ref,
            expected_ledger_revision=revision,
            terminal_proof_id=proof.proof_id,
            release_blocker_checker=lambda _connection, _ref, _runs: (),
        )
        assert (
            first.runtime_state.logical_work_threads.thread_for_run(run_id).status
            == LogicalWorkThreadStatus.CLOSING
        )
    finally:
        _stop_composed_stores(first)

    restarted = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    restarted.start()
    try:
        assert (
            restarted.runtime_state.logical_work_threads.thread_for_run(run_id).status
            == LogicalWorkThreadStatus.RELEASED
        )
    finally:
        restarted.stop()


def test_application_restart_resumes_unfenced_cancellation_release_intent(
    tmp_path: Path,
    config_dir: Path,
) -> None:
    first = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    _start_composed_stores(first)
    try:
        _, run_id = _register_run(first, "lwt-deferred-cancel-restart")
        callback_id = "deferred-cancel-restart-callback"
        first.work_thread_host_control.register_workbench_callback(
            owner_run_id=run_id,
            callback_id=callback_id,
        )
        first.runtime.cancel_run(run_id, reason="restart recovery")
        with pytest.raises(HubRuntimeError) as blocked:
            first.work_thread_host_control.request_authorized_cancellation_release(
                run_id
            )
        assert blocked.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
        retained = first.runtime_state.logical_work_threads.thread_for_run(run_id)
        assert retained.status == LogicalWorkThreadStatus.PARKED
        assert retained.release_requested is False
        first.work_thread_host_control.settle_workbench_callback(
            owner_run_id=run_id,
            callback_id=callback_id,
        )
    finally:
        _stop_composed_stores(first)

    restarted = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    _start_composed_stores(restarted)
    try:
        released = restarted.runtime_state.logical_work_threads.thread_for_run(run_id)
        assert released.status == LogicalWorkThreadStatus.RELEASED
        assert released.release_reason == "authorized_cancellation_ledger_destroyed"
    finally:
        _stop_composed_stores(restarted)
