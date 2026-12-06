from __future__ import annotations

import sqlite3

import pytest

from core.beichen_hub import (
    AgentPendingInput,
    AgentPendingToolBatch,
    BeichenHubRuntime,
    CapabilityCatalogSnapshot,
    ControlMode,
    HubRunStatus,
    HubResponse,
    HubResponseKind,
    HubRuntimeConfig,
    HubRuntimeError,
    InteractionKind,
    PendingInteraction,
    ResponseErrorItem,
    ResponseTextItem,
    ResponseDeliveryStatus,
    ReplyTarget,
    SourceContext,
    ResolvedWorkMode,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
    ToolCallItem,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    WorkModeDefinition,
    WorkModeSelectionSource,
)
from core.beichen_hub.contracts import (
    ModelInvocationBinding,
    canonical_json_hash,
    new_execution_id,
    new_invocation_id,
    new_run_id,
    new_tool_call_id,
    response_id_for_emission,
    utc_now,
)
from core.beichen_hub.errors import (
    HUB_AGENT_CONFIRMATION_EXPIRED,
    HUB_AGENT_CONFIRMATION_REJECTED,
    HUB_CAPABILITY_CONFIRMATION_REQUIRED,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.run_repository import TerminalResponseIntent, is_native_default_run
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.llm_core import ChatMessage, ContentPart

from .runtime_factories import interaction_event, message_event


class _UnusedProcessor:
    def process(self, context):
        del context
        raise AssertionError("waiting run must not be dispatched")


def state_service(tmp_path) -> RuntimeStateService:
    return RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )


def test_session_save_uses_lease_metadata_without_decoding_previous_history(
    tmp_path, monkeypatch
) -> None:
    service = state_service(tmp_path)
    service.start()
    try:
        event, created = register(service, "session:hot-path")
        repository = service.agent_sessions
        old = repository.acquire(
            run_id=created.run_id, root_event_id=event.event_id, generation=1
        )
        repository.release(old)
        lease = repository.acquire(
            run_id=created.run_id, root_event_id=event.event_id, generation=2
        )
        with monkeypatch.context() as scoped:
            def unexpected_decode(_row):
                raise AssertionError("saving live state must not decode old history")

            scoped.setattr(repository, "_decode", unexpected_decode)
            saved = repository.save(
                lease, lease.session.model_copy(update={"tool_call_count": 1})
            )
            assert saved.tool_call_count == 1
            with pytest.raises(HubRuntimeError) as captured:
                repository.save(old, old.session)
            assert captured.value.code == "HUB-AGENT-SESSION-CONFLICT"
        repository.release(lease)
    finally:
        service.stop()

    reopened = state_service(tmp_path)
    reopened.start()
    try:
        assert reopened.agent_sessions.get(created.run_id).tool_call_count == 1
    finally:
        reopened.stop()


def register(service: RuntimeStateService, key: str):
    event = message_event(key)
    result = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    return event, result


def _reload_native_event(key: str, *, owner_id: str = "person-01"):
    connector = NativeInteractionConnector()
    scope = {
        "owner_id": owner_id,
        "principal_id": f"device-principal:{owner_id}",
        "workspace_id": "workspace-01",
        "desktop_session_id": key,
        "desktop_worker_generation": 1,
    }
    information = connector.text_information(
        text="Reload fixture", channel_id="channel", model_id="model",
        actor_id=owner_id, session_id=key, workspace_id="workspace-01",
        external_event_id=key, trusted_host_scope=scope,
    )
    event = connector.bridge.to_inbound_event(information)
    return event.model_copy(update={"source": event.source.model_copy(update={
        "metadata": {**event.source.metadata, "beichen_trusted_host_scope": scope},
    })})


def _seed_reload_response(service, event, *, failed: bool = False, enqueue: bool = True):
    submitted = service.run_repository.register_event(
        event, scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    claimed = service.run_repository.claim_for_execution(
        submitted.run_id, generation=1, lease_id=event.deduplication_key
    )
    intent = TerminalResponseIntent(
        kind=HubResponseKind.ERROR,
        items=[ResponseErrorItem(code="TEST-FAILED", message="Failed.")],
        emission_key="old-terminal",
    )
    if failed:
        service.run_repository.replace_state_with_terminal_intent(
            submitted.run_id,
            expected_revision=claimed.state.revision,
            state=claimed.state.transition(
                HubRunStatus.FAILED, failure_code="TEST-FAILED", failure_message="Failed."
            ),
            terminal_response_intent=intent, generation=1, lease_id=event.deduplication_key,
        )
    else:
        service.run_repository.replace_state(
            submitted.run_id, expected_revision=claimed.state.revision,
            state=claimed.state.transition(HubRunStatus.COMPLETED),
            generation=1, lease_id=event.deduplication_key,
        )
    response = HubResponse(
        response_id=response_id_for_emission(submitted.run_id, "old-terminal"),
        run_id=submitted.run_id, inbound_event_id=event.event_id,
        sequence=service.run_repository.allocate_response_sequence(submitted.run_id),
        kind=HubResponseKind.ERROR if failed else HubResponseKind.FINAL,
        reply_target=event.reply_target,
        items=intent.items if failed else [ResponseTextItem(text="old reply")],
    )
    if enqueue:
        service.response_outbox.enqueue(response, emission_key="old-terminal")
    return submitted.run_id, response


@pytest.mark.parametrize("field,value", [
    ("owner_id", "person-02"),
    ("principal_id", "other-device"),
    ("workspace_id", "other-workspace"),
    ("desktop_session_id", "other-session"),
    ("desktop_worker_generation", True),
    ("desktop_worker_generation", 0),
    ("extra", "untrusted"),
])
def test_native_reload_scope_rejects_inconsistent_host_claims(tmp_path, field, value):
    service = state_service(tmp_path)
    service.start()
    try:
        event = _reload_native_event("scope-check")
        metadata = dict(event.source.metadata)
        metadata["beichen_trusted_host_scope"] = {
            **metadata["beichen_trusted_host_scope"], field: value,
        }
        event = event.model_copy(update={
            "source": event.source.model_copy(update={"metadata": metadata}),
        })
        submitted = service.run_repository.register_event(
            event, scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        assert not is_native_default_run(
            service.run_repository.get(submitted.run_id), owner_id="person-01",
        )
    finally:
        service.stop()


@pytest.mark.parametrize("reload", [False, True], ids=["cold-start", "hot-reload"])
def test_native_startup_closes_only_owner_local_unsent_responsibilities(tmp_path, reload) -> None:
    reason = (
        "native_conversation_reloaded" if reload else "native_conversation_interrupted_by_restart"
    )
    first = state_service(tmp_path)
    first.start()
    try:
        failed_id, failed_response = _seed_reload_response(
            first, _reload_native_event("failed"), failed=True
        )
        unpublished_id, _ = _seed_reload_response(
            first, _reload_native_event("unpublished-failure"), failed=True, enqueue=False
        )
        completed_id, completed_response = _seed_reload_response(first, _reload_native_event("completed"))
        leased_id, leased_response = _seed_reload_response(first, _reload_native_event("leased"))
        first.response_outbox.claim(
            consumer_id="old-native-consumer", lease_seconds=30, run_id=leased_id
        )
        started_id, started_response = _seed_reload_response(first, _reload_native_event("started"))
        publication = first.response_outbox.claim(
            consumer_id="old-publisher", lease_seconds=30, run_id=started_id
        )[0]
        first.response_outbox.mark_publication_started(
            started_response.response_id,
            consumer_id=publication.consumer_id, lease_id=publication.lease_id,
        )
        other_id, other_response = _seed_reload_response(
            first, _reload_native_event("other-owner", owner_id="person-02"), failed=True
        )
        external_id, external_response = _seed_reload_response(
            first, message_event("external", session_id="external"), failed=True
        )
        queued = _reload_native_event("queued")
        queued_submission = first.run_repository.register_event(
            queued, scheduling_key=scheduling_key_for_event(queued),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        child_task = first.agent_tasks.create_waiting_task(
            owner_run_id=queued_submission.run_id,
            task_name="Workbench", task_summary="Independent workbench task",
            feedback_correlation="preserved-workbench-task", task_kind="workbench_task",
            wait_seconds=None,
        )
    finally:
        first.stop()

    second = state_service(tmp_path)
    second.bind_native_conversation_startup_owner("person-01", reload=reload)
    second.start()
    try:
        for run_id in (failed_id, unpublished_id, completed_id, leased_id, started_id, queued_submission.run_id):
            record = second.run_repository.get(run_id)
            assert record.native_response_closed_reason == reason
            assert record.terminal_response_intent is None
        assert second.run_repository.get(failed_id).state.status == HubRunStatus.FAILED
        assert second.run_repository.get(completed_id).state.status == HubRunStatus.COMPLETED
        assert second.run_repository.get(queued_submission.run_id).state.status == HubRunStatus.CANCELLED
        assert second.response_outbox.inspect_run(unpublished_id) == ()
        for response in (failed_response, completed_response, leased_response):
            result = second.response_outbox.inspect(response.response_id)
            assert result.status == ResponseDeliveryStatus.DEAD_LETTER
            assert result.error_code == reason
            assert result.sent_at is None
            assert result.response == response
        uncertain = second.response_outbox.inspect(started_response.response_id)
        assert uncertain.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
        assert uncertain.sent_at is None
        for run_id, response in ((other_id, other_response), (external_id, external_response)):
            assert second.run_repository.get(run_id).terminal_response_intent is not None
            assert second.run_repository.get(run_id).native_response_closed_reason is None
            assert second.response_outbox.inspect(response.response_id).status == ResponseDeliveryStatus.PENDING
        assert second.agent_tasks.get_task(child_task.task_id) == child_task
        assert second.run_repository.recover_runnable() == []

        runtime = BeichenHubRuntime(
            processor=_UnusedProcessor(), repository=second.run_repository,
        )
        assert runtime._publish_response(
            failed_id, second.run_repository.get(failed_id).trigger_event,
            HubResponseKind.ERROR, [ResponseErrorItem(code="TEST-LATE", message="Late.")],
            {}, "late-error-after-reset",
        ) is None
        assert len(second.response_outbox.inspect_run(failed_id)) == 1
    finally:
        second.stop()


def test_native_cold_start_preserves_acknowledged_frames_and_background_feedback(tmp_path) -> None:
    from core.beichen_hub.agent_tasks.event_factory import (
        AgentTaskFeedback,
        AgentTaskFeedbackStatus,
        build_agent_task_feedback_event,
    )
    from core.beichen_hub.contracts import ResponseInputRequestItem

    first = state_service(tmp_path)
    first.start()
    try:
        native = _reload_native_event("delivered-input")
        result = first.run_repository.register_event(
            native, scheduling_key=scheduling_key_for_event(native),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        claimed = first.run_repository.claim_for_execution(
            result.run_id, generation=1, lease_id="native-wait"
        )
        pending = PendingInteraction(
            kind=InteractionKind.INPUT,
            requested_by_invocation_id=new_invocation_id(),
            prompt="Continue?",
        )
        first.run_repository.replace_state(
            result.run_id,
            expected_revision=claimed.state.revision,
            state=claimed.state.transition(HubRunStatus.WAITING_FOR_INPUT, pending_interaction=pending),
            generation=1, lease_id="native-wait",
        )
        interaction = HubResponse(
            run_id=result.run_id, inbound_event_id=native.event_id,
            sequence=first.run_repository.allocate_response_sequence(result.run_id),
            kind=HubResponseKind.INTERACTION, reply_target=native.reply_target,
            items=[ResponseInputRequestItem(interaction_id=pending.interaction_id, prompt=pending.prompt)],
        )
        first.response_outbox.enqueue(interaction, emission_key=f"interaction:{pending.interaction_id}")
        failed_id, failed = _seed_reload_response(first, _reload_native_event("delivered-failure"), failed=True)
        for response in (interaction, failed):
            delivery, = first.response_outbox.claim(
                consumer_id="native-consumer", lease_seconds=30, run_id=response.run_id
            )
            first.response_outbox.ack(
                response.response_id, consumer_id=delivery.consumer_id, lease_id=delivery.lease_id
            )
        sent = {response.response_id: first.response_outbox.inspect(response.response_id)
                for response in (interaction, failed)}
        failed_record = first.run_repository.get(failed_id)
        feedback = build_agent_task_feedback_event(
            AgentTaskFeedback(
                task_id="background-task", task_name="Workbench", task_summary="Independent task",
                status=AgentTaskFeedbackStatus.COMPLETED, result_summary="Done.",
            ),
            context_event=native,
        )
        assert feedback.source == native.source and feedback.reply_target is None
        background = first.run_repository.register_event(
            feedback, scheduling_key=scheduling_key_for_event(feedback),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
    finally:
        first.stop()

    second = state_service(tmp_path)
    second.bind_native_conversation_startup_owner("person-01")
    second.start()
    try:
        closed = second.run_repository.get(result.run_id)
        assert closed.state.status == HubRunStatus.CANCELLED
        assert closed.state.pending_interaction is None
        assert closed.native_response_closed_reason == "native_conversation_interrupted_by_restart"
        assert second.run_repository.get(failed_id) == failed_record
        assert all(second.response_outbox.inspect(key) == original for key, original in sent.items())
        runnable, = second.run_repository.recover_runnable()
        assert runnable.state.run_id == background.run_id
        assert runnable.native_response_closed_reason is None
    finally:
        second.stop()


@pytest.mark.parametrize("reload", [False, True], ids=["cold-start", "hot-reload"])
def test_native_startup_closure_failure_rolls_back_and_never_starts_recovery(tmp_path, monkeypatch, reload) -> None:
    first = state_service(tmp_path)
    first.start()
    run_id, response = _seed_reload_response(first, _reload_native_event("rollback"), failed=True)
    first.stop()
    second = state_service(tmp_path)
    second.bind_native_conversation_startup_owner("person-01", reload=reload)

    def reject_close(*_args, **_kwargs):
        raise OSError("simulated reset write failure")

    monkeypatch.setattr(second.response_outbox, "close_native_run_in_transaction", reject_close)
    with pytest.raises(OSError):
        second.start()
    assert second._started is False
    third = state_service(tmp_path)
    third.start()
    try:
        record = third.run_repository.get(run_id)
        assert record.state.status == HubRunStatus.FAILED
        assert record.terminal_response_intent is not None
        assert record.native_response_closed_reason is None
        assert third.response_outbox.inspect(response.response_id).status == ResponseDeliveryStatus.PENDING
    finally:
        third.stop()


def persist_waiting_input_with_session(
    service: RuntimeStateService,
    key: str,
):
    event, created = register(service, key)
    claimed = service.run_repository.claim_for_execution(
        created.run_id,
        generation=1,
        lease_id=f"{key}:run-lease",
    )
    pending = PendingInteraction(
        kind=InteractionKind.INPUT,
        requested_by_invocation_id=new_invocation_id(),
        prompt="Continue?",
    )
    service.run_repository.replace_state(
        created.run_id,
        expected_revision=claimed.state.revision,
        state=claimed.state.transition(
            HubRunStatus.WAITING_FOR_INPUT,
            pending_interaction=pending,
        ),
        generation=1,
        lease_id=f"{key}:run-lease",
    )
    session_lease = service.agent_sessions.acquire(
        run_id=created.run_id,
        root_event_id=event.event_id,
        generation=1,
    )
    service.agent_sessions.save(
        session_lease,
        session_lease.session.model_copy(
            update={
                "pending": AgentPendingInput(
                    interaction=pending,
                    invocation_id=pending.requested_by_invocation_id,
                )
            }
        ),
    )
    service.agent_sessions.release(session_lease)
    return event, created, pending


def test_schema_health_and_inbound_idempotency_survive_restart(
    tmp_path,
) -> None:
    first = state_service(tmp_path)
    first.start()
    event, created = register(first, "state:duplicate")
    assert first.run_repository.allocate_response_sequence(created.run_id) == 1
    health = first.health()
    assert health["quick_check"] == "ok"
    assert health["connection_settings"]["journal_mode"] == "wal"
    assert health["connection_settings"]["synchronous"] == 2
    assert health["connection_settings"]["foreign_keys"] is True
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        duplicate = second.run_repository.register_event(
            event.model_copy(),
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        assert duplicate.duplicate is True
        assert duplicate.run_id == created.run_id
        assert (
            second.run_repository.allocate_response_sequence(created.run_id)
            == 2
        )
    finally:
        second.stop()


def test_newer_schema_version_is_rejected(tmp_path) -> None:
    database_path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(database_path)
    connection.execute(
        "CREATE TABLE schema_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    )
    connection.execute(
        "INSERT INTO schema_meta(key, value) VALUES('schema_version', '999')"
    )
    connection.commit()
    connection.close()

    service = state_service(tmp_path)
    with pytest.raises(HubRuntimeError) as captured:
        service.start()
    assert captured.value.code == "HUB-STATE-SCHEMA-UNSUPPORTED"


def test_run_recovery_preserves_waiting_and_terminal_states(tmp_path) -> None:
    first = state_service(tmp_path)
    first.start()
    _, queued = register(first, "state:queued")
    _, waiting = register(first, "state:waiting")
    _, terminal = register(first, "state:terminal")
    _, running = register(first, "state:running")

    waiting_record = first.run_repository.claim_for_execution(
        waiting.run_id,
        generation=1,
        lease_id="waiting-lease",
    )
    pending = PendingInteraction(
        kind=InteractionKind.INPUT,
        requested_by_invocation_id=new_invocation_id(),
        prompt="Continue?",
    )
    first.run_repository.replace_state(
        waiting.run_id,
        expected_revision=waiting_record.state.revision,
        state=waiting_record.state.transition(
            HubRunStatus.WAITING_FOR_INPUT,
            pending_interaction=pending,
        ),
        generation=1,
        lease_id="waiting-lease",
    )

    terminal_record = first.run_repository.claim_for_execution(
        terminal.run_id,
        generation=1,
        lease_id="terminal-lease",
    )
    first.run_repository.replace_state(
        terminal.run_id,
        expected_revision=terminal_record.state.revision,
        state=terminal_record.state.transition(HubRunStatus.COMPLETED),
        generation=1,
        lease_id="terminal-lease",
    )
    running_record = first.run_repository.claim_for_execution(
        running.run_id,
        generation=1,
        lease_id="running-lease",
    )
    running_revision = running_record.state.revision
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        recovered = second.run_repository.recover_runnable()
        recovered_by_id = {
            item.state.run_id: item for item in recovered
        }
        assert set(recovered_by_id) == {queued.run_id, running.run_id}
        recovered_running = recovered_by_id[running.run_id]
        assert recovered_running.state.status == HubRunStatus.QUEUED
        assert recovered_running.state.revision == running_revision + 1
        assert recovered_running.recovered_from_crash is True
        assert (
            second.run_repository.get(waiting.run_id).state.status
            == HubRunStatus.WAITING_FOR_INPUT
        )
        assert (
            second.run_repository.get(terminal.run_id).state.status
            == HubRunStatus.COMPLETED
        )
    finally:
        second.stop()


@pytest.mark.parametrize(
    "terminal_status",
    [HubRunStatus.FAILED, HubRunStatus.TIMED_OUT],
)
def test_terminal_state_and_error_intent_survive_same_sqlite_commit(
    tmp_path,
    terminal_status: HubRunStatus,
) -> None:
    first = state_service(tmp_path)
    first.start()
    event, created = register(
        first, f"state:terminal-intent:{terminal_status.value}"
    )
    claimed = first.run_repository.claim_for_execution(
        created.run_id,
        generation=1,
        lease_id="terminal-intent-lease",
    )
    intent = TerminalResponseIntent(
        kind=HubResponseKind.ERROR,
        items=[
            ResponseErrorItem(
                code="TEST-TERMINAL-INTENT",
                message="Terminal response.",
                retryable=terminal_status == HubRunStatus.TIMED_OUT,
            )
        ],
        metadata={"model_failure_diagnostic": {"error_code": "REMOTE-004"}},
        emission_key=f"terminal-intent:{created.run_id}",
    )
    transition = (
        claimed.state.transition(
            HubRunStatus.FAILED,
            failure_code="TEST-TERMINAL-INTENT",
            failure_message="internal terminal diagnostic",
        )
        if terminal_status == HubRunStatus.FAILED
        else claimed.state.transition(HubRunStatus.TIMED_OUT)
    )
    stored = first.run_repository.replace_state_with_terminal_intent(
        created.run_id,
        expected_revision=claimed.state.revision,
        state=transition,
        terminal_response_intent=intent,
        generation=1,
        lease_id="terminal-intent-lease",
    )
    assert stored.state.status == terminal_status
    assert stored.terminal_response_intent == intent

    sequence = first.run_repository.allocate_response_sequence(created.run_id)
    response = HubResponse(
        response_id=response_id_for_emission(created.run_id, intent.emission_key),
        run_id=created.run_id,
        inbound_event_id=event.event_id,
        sequence=sequence,
        kind=intent.kind,
        reply_target=event.reply_target,
        items=intent.items,
        metadata=intent.metadata,
    )
    first.response_outbox.enqueue(response, emission_key=intent.emission_key)
    delivery = first.response_outbox.claim(
        adapter=event.source.adapter,
        instance_id=event.source.instance_id,
        consumer_id="terminal-intent-consumer",
        lease_seconds=30,
        run_id=created.run_id,
    )[0]
    first.response_outbox.ack(
        delivery.response.response_id,
        consumer_id=delivery.consumer_id,
        lease_id=delivery.lease_id,
    )
    assert (
        first.run_repository.get(created.run_id).terminal_response_intent == intent
    )
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        restored = second.run_repository.get(created.run_id)
        assert restored.state.status == terminal_status
        assert restored.terminal_response_intent == intent
        assert [
            item.state.run_id
            for item in second.run_repository.list_terminal_response_intents()
        ] == [created.run_id]
    finally:
        second.stop()


@pytest.mark.parametrize(
    ("kind", "waiting_status"),
    [
        (InteractionKind.INPUT, HubRunStatus.WAITING_FOR_INPUT),
        (
            InteractionKind.CONFIRMATION,
            HubRunStatus.WAITING_FOR_CONFIRMATION,
        ),
    ],
)
def test_waiting_cancellation_is_durable(
    tmp_path,
    kind: InteractionKind,
    waiting_status: HubRunStatus,
) -> None:
    first = state_service(tmp_path)
    first.start()
    _, created = register(first, f"state:cancel-wait:{kind.value}")
    claimed = first.run_repository.claim_for_execution(
        created.run_id,
        generation=1,
        lease_id="waiting-cancel-lease",
    )
    pending = PendingInteraction(
        kind=kind,
        requested_by_invocation_id=new_invocation_id(),
        prompt="Continue?",
        subject="change" if kind == InteractionKind.CONFIRMATION else None,
    )
    waiting = first.run_repository.replace_state(
        created.run_id,
        expected_revision=claimed.state.revision,
        state=claimed.state.transition(
            waiting_status,
            pending_interaction=pending,
        ),
        generation=1,
        lease_id="waiting-cancel-lease",
    )
    cancelled = first.run_repository.cancel_if_active(
        created.run_id,
        "durable user cancellation",
    )
    assert cancelled.state.revision == waiting.state.revision + 1
    assert cancelled.state.status == HubRunStatus.CANCELLED
    assert cancelled.state.pending_interaction is None
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        restored = second.run_repository.get(created.run_id).state
        assert restored.status == HubRunStatus.CANCELLED
        assert restored.cancellation_reason == "durable user cancellation"
        assert restored.pending_interaction is None
    finally:
        second.stop()


def test_runtime_wait_cancel_removes_persistent_agent_session(
    tmp_path,
) -> None:
    service = state_service(tmp_path)
    service.start()
    event, created, pending = persist_waiting_input_with_session(
        service,
        "state:cancel-agent-wait",
    )
    runtime = BeichenHubRuntime(
        processor=_UnusedProcessor(),
        repository=service.run_repository,
        terminal_run_observer=(
            service.agent_sessions.mark_cleanup_if_unleased
        ),
        config=HubRuntimeConfig(
            worker_threads=1,
            coordinator_interval_seconds=0.005,
        ),
    )
    runtime.start()
    try:
        cancelled = runtime.cancel_run(
            created.run_id,
            reason="persistent wait cancellation",
        )
        assert cancelled.status == HubRunStatus.CANCELLED
        inspection = sqlite3.connect(tmp_path / "runtime_state.sqlite3")
        inspection.row_factory = sqlite3.Row
        row = inspection.execute(
            "SELECT run_id FROM agent_sessions WHERE run_id = ?",
            (created.run_id,),
        ).fetchone()
        inspection.close()
        assert row is None
        assert (
            service.agent_sessions.mark_cleanup_if_unleased(created.run_id)
            is True
        )

        with pytest.raises(HubRuntimeError) as late:
            runtime.submit_event(
                interaction_event(
                    "state:cancel-agent-wait:late",
                    run_id=created.run_id,
                    interaction_id=pending.interaction_id,
                    interaction_kind=InteractionKind.INPUT,
                    session_id=event.session.session_id,
                )
            )
        assert late.value.code == "HUB-INTERACTION-MISMATCH"
    finally:
        runtime.stop()
        service.stop()


def test_response_resume_lease_blocks_stale_session_cleanup(tmp_path) -> None:
    service = state_service(tmp_path)
    service.start()
    event, created, pending = persist_waiting_input_with_session(
        service,
        "state:response-wins-cleanup-race",
    )
    resumed = service.run_repository.register_event(
        interaction_event(
            "state:response-wins-cleanup-race:reply",
            run_id=created.run_id,
            interaction_id=pending.interaction_id,
            interaction_kind=InteractionKind.INPUT,
            session_id=event.session.session_id,
        ),
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    assert resumed.resumed is True
    resume_lease = service.agent_sessions.acquire(
        run_id=created.run_id,
        root_event_id=event.event_id,
        generation=2,
    )
    try:
        assert (
            service.agent_sessions.mark_cleanup_if_unleased(created.run_id)
            is False
        )
        stored = service.agent_sessions.get(created.run_id)
        assert isinstance(stored.pending, AgentPendingInput)
        inspection = sqlite3.connect(tmp_path / "runtime_state.sqlite3")
        row = inspection.execute(
            """
            SELECT cleanup_eligible FROM agent_sessions WHERE run_id = ?
            """,
            (created.run_id,),
        ).fetchone()
        inspection.close()
        assert row == (0,)
    finally:
        service.agent_sessions.delete(resume_lease)
        service.stop()


def test_invalid_runnable_record_is_quarantined_without_blocking_recovery(
    tmp_path,
) -> None:
    first = state_service(tmp_path)
    first.start()
    poisoned_event, poisoned = register(first, "state:poisoned")
    _, healthy = register(first, "state:healthy")
    first.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(database_path)
    connection.execute(
        "UPDATE runs SET payload = ? WHERE run_id = ?",
        (b"invalid-persisted-record", poisoned.run_id),
    )
    connection.commit()
    connection.close()

    second = state_service(tmp_path)
    second.start()
    try:
        recovered = second.run_repository.recover_runnable()
        assert [record.state.run_id for record in recovered] == [healthy.run_id]
        assert second.health()["row_counts"]["run_recovery_quarantine"] == 1

        inspection = sqlite3.connect(database_path)
        inspection.row_factory = sqlite3.Row
        row = inspection.execute(
            "SELECT * FROM run_recovery_quarantine WHERE run_id = ?",
            (poisoned.run_id,),
        ).fetchone()
        raw = inspection.execute(
            "SELECT status, payload FROM runs WHERE run_id = ?",
            (poisoned.run_id,),
        ).fetchone()
        inspection.close()

        assert row is not None
        assert row["reason_code"] == "run.recovery_record_invalid"
        assert row["payload_sha256"]
        assert raw["status"] == "quarantined"
        assert bytes(raw["payload"]) == b"invalid-persisted-record"

        with pytest.raises(HubRuntimeError) as quarantined_get:
            second.run_repository.get(poisoned.run_id)
        assert quarantined_get.value.code == "HUB-RUN-QUARANTINED"

        with pytest.raises(HubRuntimeError) as quarantined_duplicate:
            second.run_repository.register_event(
                poisoned_event.model_copy(),
                scheduling_key=scheduling_key_for_event(poisoned_event),
                confirmation_policy=SameActorConfirmationPolicy(),
            )
        assert quarantined_duplicate.value.code == "HUB-RUN-QUARANTINED"

        _, fresh = register(second, "state:fresh-after-quarantine")
        assert fresh.scheduled is True
    finally:
        second.stop()


def test_repeated_running_crash_is_stopped_after_bounded_recovery_budget(
    tmp_path,
) -> None:
    service = state_service(tmp_path)
    service.start()
    _, created = register(service, "state:recovery-budget")
    service.run_repository.claim_for_execution(
        created.run_id,
        generation=1,
        lease_id="recovery-budget-0",
    )

    for attempt in range(1, 4):
        recovered = service.run_repository.recover_runnable()
        assert [item.state.run_id for item in recovered] == [created.run_id]
        assert recovered[0].crash_recovery_count == attempt
        service.run_repository.claim_for_execution(
            created.run_id,
            generation=attempt + 1,
            lease_id=f"recovery-budget-{attempt}",
        )

    assert service.run_repository.recover_runnable() == []
    terminal = service.run_repository.get(created.run_id)
    assert terminal.state.status == HubRunStatus.CANCELLED
    assert terminal.crash_recovery_count == 4
    assert terminal.state.cancellation_reason == (
        "run.crash_recovery_budget_exhausted"
    )
    service.stop()


def test_run_revision_and_generation_lease_reject_late_writes(
    tmp_path,
) -> None:
    service = state_service(tmp_path)
    service.start()
    try:
        _, created = register(service, "state:lease")
        claimed = service.run_repository.claim_for_execution(
            created.run_id,
            generation=2,
            lease_id="current",
        )
        completed = claimed.state.transition(HubRunStatus.COMPLETED)
        with pytest.raises(HubRuntimeError) as stale_lease:
            service.run_repository.replace_state(
                created.run_id,
                expected_revision=claimed.state.revision,
                state=completed,
                generation=1,
                lease_id="old",
            )
        assert stale_lease.value.code == "HUB-INVALID-TRANSITION"

        service.run_repository.replace_state(
            created.run_id,
            expected_revision=claimed.state.revision,
            state=completed,
            generation=2,
            lease_id="current",
        )
        with pytest.raises(HubRuntimeError) as stale_revision:
            service.run_repository.replace_state(
                created.run_id,
                expected_revision=claimed.state.revision,
                state=completed,
            )
        assert stale_revision.value.code == "HUB-INVALID-TRANSITION"
    finally:
        service.stop()


def test_agent_session_transcript_and_pending_batch_survive_restart(
    tmp_path,
) -> None:
    first = state_service(tmp_path)
    first.start()
    run_id = new_run_id()
    root = message_event("state:agent").event_id
    lease = first.agent_sessions.acquire(
        run_id=run_id,
        root_event_id=root,
        generation=1,
    )
    catalog = CapabilityCatalogSnapshot.create(
        generation=4,
        work_mode_id=1,
        control_mode=ControlMode.PROJECT,
        capabilities=[],
    )
    mode = ResolvedWorkMode(
        scope_key="session:test",
        definition=WorkModeDefinition(mode_id=1, title="Daily"),
        source=WorkModeSelectionSource.DEFAULT,
    )
    invocation_id = new_invocation_id()
    admitted_at = utc_now()
    model_binding = ModelInvocationBinding(
        channel_id="test-channel",
        model_id="test-model",
        configuration_revision=3,
    )
    pending = AgentPendingToolBatch(
        invocation_id=invocation_id,
        calls=[
            ToolCallItem(
                tool_name="test_tool",
                arguments={"value": 1},
            )
        ],
        catalog=catalog,
        work_mode=mode,
        provider_invocation_admitted_at=admitted_at,
        model_binding=model_binding,
        provider_model_generation=7,
    )
    first.agent_sessions.save(
        lease,
        lease.session.model_copy(
            update={
                "transcript": [
                    ChatMessage(
                        role="assistant",
                        content=[ContentPart(type="text", text="working")],
                    )
                ],
                "pending": pending,
                "model_invocation_count": 1,
            }
        ),
    )
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        stored = second.agent_sessions.get(run_id)
        assert stored.transcript[0].content[0].text == "working"
        assert isinstance(stored.pending, AgentPendingToolBatch)
        assert stored.pending.invocation_id == invocation_id
        assert stored.pending.provider_invocation_admitted_at == admitted_at
        assert stored.pending.model_binding == model_binding
        assert stored.pending.provider_model_generation == 7
        resumed = second.agent_sessions.acquire(
            run_id=run_id,
            root_event_id=root,
            generation=2,
        )
        assert resumed.session.last_generation == 2
    finally:
        second.stop()


def test_unfinished_tool_reservation_becomes_uncertain_after_restart(
    tmp_path,
) -> None:
    first = state_service(tmp_path)
    first.start()
    request = ToolExecutionRequest(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        provider_call_id="provider-call",
        item_index=0,
        capability_id="test.echo",
        llm_name="test_echo",
        arguments={"value": 1},
        arguments_hash=canonical_json_hash({"value": 1}),
        catalog_generation=1,
        catalog_hash="a" * 64,
        runtime_generation=1,
    )
    first.tool_executions.reserve(request)
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        assert second.health()["recovered_uncertain_executions"] == 1
        result = second.tool_executions.lookup(request)
        assert result is not None
        assert result.status == ToolExecutionStatus.UNCERTAIN
        assert result.execution_id == request.execution_id
        assert result.output is None
    finally:
        second.stop()


@pytest.mark.parametrize(
    "resolution_code",
    [
        HUB_AGENT_CONFIRMATION_REJECTED,
        HUB_AGENT_CONFIRMATION_EXPIRED,
    ],
)
def test_confirmation_resolution_is_durable_and_idempotent(
    tmp_path,
    resolution_code: str,
) -> None:
    first = state_service(tmp_path)
    first.start()
    request = ToolExecutionRequest(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        provider_call_id="provider-confirmation",
        item_index=0,
        capability_id="test.confirmed",
        llm_name="test_confirmed",
        arguments={"value": 1},
        arguments_hash=canonical_json_hash({"value": 1}),
        catalog_generation=1,
        catalog_hash="b" * 64,
        runtime_generation=1,
    )
    timestamp = utc_now()
    pending = ToolExecutionResult(
        execution_id=request.execution_id,
        run_id=request.run_id,
        invocation_id=request.invocation_id,
        tool_call_id=request.tool_call_id,
        provider_call_id=request.provider_call_id,
        item_index=request.item_index,
        capability_id=request.capability_id,
        llm_name=request.llm_name,
        status=ToolExecutionStatus.CONFIRMATION_REQUIRED,
        error_code=HUB_CAPABILITY_CONFIRMATION_REQUIRED,
        error_message="Confirmation required.",
        confirmation_subject="test change",
        catalog_generation=request.catalog_generation,
        catalog_hash=request.catalog_hash,
        started_at=timestamp,
        finished_at=timestamp,
    )
    first.tool_executions.reserve(request)
    first.tool_executions.complete(request, pending)
    proposed = pending.model_copy(
        update={
            "status": ToolExecutionStatus.DENIED,
            "error_code": resolution_code,
            "error_message": "Confirmation was not accepted.",
            "confirmation_subject": None,
            "finished_at": utc_now(),
        }
    )
    resolved, changed = first.tool_executions.resolve_confirmation(
        pending,
        proposed,
    )
    replay, replay_changed = first.tool_executions.resolve_confirmation(
        pending,
        proposed.model_copy(update={"finished_at": utc_now()}),
    )
    assert changed is True
    assert replay_changed is False
    assert replay == resolved
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        stored = second.tool_executions.lookup(request)
        assert stored == resolved
        assert stored is not None
        assert stored.status == ToolExecutionStatus.DENIED
        assert stored.error_code == resolution_code
    finally:
        second.stop()


def test_rearmed_confirmation_has_no_missing_row_crash_gap(tmp_path) -> None:
    first = state_service(tmp_path)
    first.start()
    request = ToolExecutionRequest(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        provider_call_id="provider-confirmation-rearm",
        item_index=0,
        capability_id="test.confirmed",
        llm_name="test_confirmed",
        arguments={"value": 2},
        arguments_hash=canonical_json_hash({"value": 2}),
        catalog_generation=2,
        catalog_hash="c" * 64,
        runtime_generation=1,
    )
    timestamp = utc_now()
    pending = ToolExecutionResult(
        execution_id=request.execution_id,
        run_id=request.run_id,
        invocation_id=request.invocation_id,
        tool_call_id=request.tool_call_id,
        provider_call_id=request.provider_call_id,
        item_index=request.item_index,
        capability_id=request.capability_id,
        llm_name=request.llm_name,
        status=ToolExecutionStatus.CONFIRMATION_REQUIRED,
        error_code=HUB_CAPABILITY_CONFIRMATION_REQUIRED,
        error_message="Confirmation required.",
        confirmation_subject="test change",
        catalog_generation=request.catalog_generation,
        catalog_hash=request.catalog_hash,
        started_at=timestamp,
        finished_at=timestamp,
    )
    first.tool_executions.reserve(request)
    first.tool_executions.complete(request, pending)
    prepared = request.model_copy(
        update={
            "execution_id": new_execution_id(),
            "runtime_generation": 2,
        }
    )
    first.tool_executions.reopen_confirmation_batch(
        [prepared],
        confirmation_index=0,
    )
    first.stop()

    second = state_service(tmp_path)
    second.start()
    try:
        assert second.health()["recovered_uncertain_executions"] == 1
        recovered = second.tool_executions.lookup(prepared)
        assert recovered is not None
        assert recovered.execution_id == prepared.execution_id
        assert recovered.status == ToolExecutionStatus.UNCERTAIN
    finally:
        second.stop()
