from __future__ import annotations

import threading
import time
import sqlite3
from typing import Any

import pytest

from core.beichen_hub import (
    AgentRunner,
    BeichenHubRuntime,
    CompositeContextProvider,
    ContextFragment,
    HubRunStatus,
    HubRunState,
    HubResponse,
    HubResponseKind,
    HubRuntimeConfig,
    HubRuntimeError,
    JsonPersonaStateStore,
    LedgerDestroyReceipt,
    LedgerLifecycleOperation,
    LedgerLifecycleOutbox,
    LedgerReadyReceipt,
    LogicalWorkThreadHostControl,
    LogicalWorkThreadRef,
    LogicalWorkThreadStatus,
    PromptManager,
    PromptingConfig,
    ResponseTextItem,
    RunContext,
    RunDirective,
    RunDirectiveKind,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
)
from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.coordinator import RunCoordinator, scheduling_key_for_event
from core.beichen_hub.contracts import (
    OutboundIntentStatus,
    OutboundRouteProjection,
    OutboundSendRequest,
    canonical_json_hash,
    new_invocation_id,
    new_tool_call_id,
    response_id_for_emission,
    utc_now,
)
from core.beichen_hub.logical_work_thread import RuntimeWorkThreadReleaseReadiness
from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA_VERSION

from .runtime_factories import message_event


def _state_service(tmp_path) -> RuntimeStateService:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )
    state.logical_work_threads.bind_release_readiness_port(_ReadyReleaseReadiness())
    return state


def _register(state: RuntimeStateService, key: str, *, session_id: str = "session-1"):
    event = message_event(key, session_id=session_id)
    result = state.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    assert result.scheduled is True
    return event, result


def _complete_run(state: RuntimeStateService, run_id: str) -> None:
    lease_id = f"complete:{run_id}"
    claimed = state.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=lease_id,
    )
    state.run_repository.replace_state(
        run_id,
        expected_revision=claimed.state.revision,
        state=claimed.state.transition(HubRunStatus.COMPLETED),
        generation=1,
        lease_id=lease_id,
    )


def _goal_proof(state: RuntimeStateService, run_id: str):
    return LogicalWorkThreadHostControl(
        state.logical_work_threads
    ).issue_goal_completion_proof(run_id)


def _cancel_run(state: RuntimeStateService, run_id: str) -> None:
    lease_id = f"cancel:{run_id}"
    claimed = state.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=lease_id,
    )
    state.run_repository.replace_state(
        run_id,
        expected_revision=claimed.state.revision,
        state=claimed.state.transition(
            HubRunStatus.CANCELLED,
            cancellation_reason="host_authorized_cancel",
        ),
        generation=1,
        lease_id=lease_id,
    )


def _wait_until(predicate: Any, timeout: float = 3.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.005)
    raise AssertionError("condition was not reached before timeout")


class _RecordingLedger:
    def __init__(
        self,
        *,
        create_ready: bool = True,
        destroy_ready: bool = True,
        destroy_ledger_empty: bool = True,
        release_ready: bool = True,
    ) -> None:
        self.create_ready = create_ready
        self.destroy_ready = destroy_ready
        self.destroy_ledger_empty = destroy_ledger_empty
        self.release_ready = release_ready
        self.create_commands: list[LedgerLifecycleOutbox] = []
        self.destroy_commands: list[LedgerLifecycleOutbox] = []

    def create_logical_work_thread(
        self,
        command: LedgerLifecycleOutbox,
    ) -> LedgerReadyReceipt | None:
        assert command.operation == LedgerLifecycleOperation.CREATE
        assert command.expected_ledger_revision is None
        assert command.fencing_token is None
        self.create_commands.append(command)
        if not self.create_ready:
            return None
        return LedgerReadyReceipt(
            outbox_id=command.outbox_id,
            ref=command.ref,
            receipt_id=f"ready:{command.outbox_id}",
            ledger_revision=1,
        )

    def destroy_logical_work_thread(
        self,
        command: LedgerLifecycleOutbox,
    ) -> LedgerDestroyReceipt | None:
        assert command.operation == LedgerLifecycleOperation.DESTROY
        assert command.expected_ledger_revision is not None
        assert command.fencing_token is not None
        assert command.terminal_kind is not None
        assert command.terminal_proof_id is not None
        assert command.terminal_proof_receipt_id is not None
        assert command.terminal_proof_source_run_id is not None
        self.destroy_commands.append(command)
        if not self.destroy_ready:
            return None
        return LedgerDestroyReceipt(
            outbox_id=command.outbox_id,
            ref=command.ref,
            receipt_id=f"destroy:{command.outbox_id}",
            ledger_revision=command.expected_ledger_revision + 1,
            ledger_empty=self.destroy_ledger_empty,
            fencing_token=command.fencing_token,
            terminal_kind=command.terminal_kind,
            terminal_proof_id=command.terminal_proof_id,
            terminal_proof_receipt_id=command.terminal_proof_receipt_id,
            terminal_proof_source_run_id=command.terminal_proof_source_run_id,
        )

    def release_ready_revision(self, _ref: LogicalWorkThreadRef) -> int | None:
        return 1 if self.release_ready else None


class _ReleaseReadyHookLedger(_RecordingLedger):
    def __init__(self, hook) -> None:
        super().__init__()
        self._hook = hook

    def release_ready_revision(self, ref: LogicalWorkThreadRef) -> int | None:
        hook, self._hook = self._hook, None
        if hook is not None:
            hook()
        return super().release_ready_revision(ref)


class _ReadyReleaseReadiness:
    def blockers(
        self,
        *,
        ref: LogicalWorkThreadRef,
        bound_run_ids: tuple[str, ...],
    ) -> tuple[str, ...]:
        del ref, bound_run_ids
        return ()

    def transactional_blockers(
        self,
        _connection: Any,
        _ref: LogicalWorkThreadRef,
        _bound_run_ids: tuple[str, ...],
    ) -> tuple[str, ...]:
        return ()


def test_ledger_ready_gate_is_durable_and_crash_recovery_parks_active_thread(
    tmp_path,
) -> None:
    first = _state_service(tmp_path)
    first.start()
    try:
        ledger = _RecordingLedger()
        first.logical_work_threads.bind_ledger_port(ledger)
        _, created = _register(first, "work-thread:ready")

        ref = first.logical_work_threads.bind_run(created.run_id)
        gate = first.logical_work_threads.prepare_for_model(created.run_id)
        assert gate.ready is True
        assert gate.ref == ref
        assert len(ledger.create_commands) == 1
        assert first.logical_work_threads.thread_for_run(
            created.run_id
        ).status == LogicalWorkThreadStatus.ACTIVE
    finally:
        first.stop()

    second = _state_service(tmp_path)
    second.start()
    try:
        restored = second.logical_work_threads.thread_for_run(created.run_id)
        assert restored.ref == ref
        assert restored.status == LogicalWorkThreadStatus.PARKED

        replay_ledger = _RecordingLedger()
        second.logical_work_threads.bind_ledger_port(replay_ledger)
        resumed = second.logical_work_threads.prepare_for_model(created.run_id)
        assert resumed.ready is True
        assert resumed.ref == ref
        assert replay_ledger.create_commands == []
    finally:
        second.stop()


def test_v11_work_thread_outbox_migrates_to_destroy_cas_columns(tmp_path) -> None:
    first = _state_service(tmp_path)
    first.start()
    first.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(database_path)
    connection.executescript(
        """
        DROP INDEX idx_occurrence_notification;
        ALTER TABLE schedule_occurrences DROP COLUMN notification_next_attempt_at;
        ALTER TABLE schedule_occurrences DROP COLUMN notification_pending;
        ALTER TABLE response_outbox DROP COLUMN prepared_delivery;
        ALTER TABLE response_outbox DROP COLUMN output_modality;
        ALTER TABLE response_outbox DROP COLUMN publication_started_at;
            DROP INDEX idx_outbound_intents_origin_run;
            ALTER TABLE outbound_intents DROP COLUMN origin_run_id;
            ALTER TABLE capability_definition_receipts DROP COLUMN invocation_target_json;
            ALTER TABLE capability_definition_receipts DROP COLUMN invocation_target_sha256;
            ALTER TABLE capability_invocation_grants DROP COLUMN invocation_projection_json;
            ALTER TABLE capability_invocation_grants DROP COLUMN invocation_projection_sha256;
            DROP INDEX idx_agent_tasks_post_ack_release;
            ALTER TABLE agent_tasks DROP COLUMN task_kind;
        ALTER TABLE agent_tasks DROP COLUMN terminal_disposition;
        ALTER TABLE agent_tasks DROP COLUMN business_target_ref;
        ALTER TABLE agent_tasks DROP COLUMN feedback_prompt;
        ALTER TABLE agent_tasks DROP COLUMN related_to_hint;
        DROP TABLE logical_work_thread_outbox;
        CREATE TABLE logical_work_thread_outbox (
            outbox_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
            operation TEXT NOT NULL CHECK(operation IN ('create', 'destroy')),
            source_run_id TEXT NOT NULL,
            idempotency_key TEXT NOT NULL UNIQUE,
            status TEXT NOT NULL CHECK(status IN ('pending', 'acknowledged')),
            delivery_attempt_count INTEGER NOT NULL CHECK(delivery_attempt_count >= 0),
            last_delivery_error TEXT,
            receipt_id TEXT,
            fencing_token TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(thread_id, thread_generation, operation),
            FOREIGN KEY(thread_id, thread_generation)
                REFERENCES logical_work_threads(thread_id, thread_generation),
            FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
            CHECK(
                (status = 'pending' AND receipt_id IS NULL)
                OR (status = 'acknowledged' AND receipt_id IS NOT NULL)
            )
        );
        UPDATE schema_meta SET value = '11' WHERE key = 'schema_version';
        """
    )
    connection.commit()
    connection.close()

    second = _state_service(tmp_path)
    second.start()
    try:
        inspection = sqlite3.connect(database_path)
        columns = {
            row[1]
            for row in inspection.execute(
                "PRAGMA table_xinfo('logical_work_thread_outbox')"
            )
        }
        version = inspection.execute(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'"
        ).fetchone()
        inspection.close()
        assert {
            "expected_ledger_revision",
            "terminal_kind",
            "terminal_proof_id",
            "terminal_proof_receipt_id",
            "terminal_proof_source_run_id",
        } <= columns
        assert version == (str(RUNTIME_STATE_SCHEMA_VERSION),)
    finally:
        second.stop()


def test_v10_runtime_state_migrates_through_frozen_v11_work_thread_schema(
    tmp_path,
) -> None:
    first = _state_service(tmp_path)
    first.start()
    first.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(database_path)
    connection.executescript(
        """
        DROP INDEX idx_occurrence_notification;
        ALTER TABLE schedule_occurrences DROP COLUMN notification_next_attempt_at;
        ALTER TABLE schedule_occurrences DROP COLUMN notification_pending;
        ALTER TABLE response_outbox DROP COLUMN prepared_delivery;
        ALTER TABLE response_outbox DROP COLUMN output_modality;
        ALTER TABLE response_outbox DROP COLUMN publication_started_at;
            DROP INDEX idx_outbound_intents_origin_run;
            ALTER TABLE outbound_intents DROP COLUMN origin_run_id;
            ALTER TABLE capability_definition_receipts DROP COLUMN invocation_target_json;
            ALTER TABLE capability_definition_receipts DROP COLUMN invocation_target_sha256;
            ALTER TABLE capability_invocation_grants DROP COLUMN invocation_projection_json;
            ALTER TABLE capability_invocation_grants DROP COLUMN invocation_projection_sha256;
            DROP INDEX idx_agent_tasks_post_ack_release;
            ALTER TABLE agent_tasks DROP COLUMN task_kind;
        ALTER TABLE agent_tasks DROP COLUMN terminal_disposition;
        ALTER TABLE agent_tasks DROP COLUMN business_target_ref;
        ALTER TABLE agent_tasks DROP COLUMN feedback_prompt;
        ALTER TABLE agent_tasks DROP COLUMN related_to_hint;
        DROP TABLE logical_work_thread_outbox;
        DROP TABLE logical_work_thread_runs;
        DROP TABLE logical_work_threads;
        UPDATE schema_meta SET value = '10' WHERE key = 'schema_version';
        """
    )
    connection.commit()
    connection.close()

    second = _state_service(tmp_path)
    second.start()
    try:
        health = second.health()
        assert health["quick_check"] == "ok"
        assert health["row_counts"]["logical_work_thread_outbox"] == 0
    finally:
        second.stop()


def test_destroy_requires_goal_proof_matching_fence_and_empty_ledger(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    try:
        ledger = _RecordingLedger(destroy_ready=False)
        state.logical_work_threads.bind_ledger_port(ledger)
        _, created = _register(state, "work-thread:destroy")
        ref = state.logical_work_threads.bind_run(created.run_id)
        assert state.logical_work_threads.prepare_for_model(created.run_id).ready
        state.logical_work_threads.park_for_run(created.run_id)
        _complete_run(state, created.run_id)

        with pytest.raises(HubRuntimeError) as denied:
            state.logical_work_threads.request_release(
                terminal_proof_id="lwtp_forged_by_model",
            )
        assert denied.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"

        proof = _goal_proof(state, created.run_id)
        closing = state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id,
        )
        assert closing.status == LogicalWorkThreadStatus.CLOSING
        assert closing.closing_fence is not None
        command = ledger.destroy_commands[-1]
        assert command.ref == ref
        assert command.fencing_token == closing.closing_fence
        assert command.expected_ledger_revision == 1
        assert command.terminal_proof_source_run_id == created.run_id
        assert command.terminal_proof_id == proof.proof_id
        assert command.terminal_proof_receipt_id == proof.host_receipt_id
        pending = state.logical_work_threads.pending_outbox()
        assert len(pending) == 1
        assert pending[0].outbox_id == command.outbox_id
        repeated = state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id,
        )
        assert repeated.closing_fence == closing.closing_fence
        assert ledger.destroy_commands[-1].outbox_id == command.outbox_id
        assert ledger.destroy_commands[-1].fencing_token == command.fencing_token

        with pytest.raises(HubRuntimeError) as stale_fence:
            state.logical_work_threads.record_destroy_receipt(
                LedgerDestroyReceipt(
                    outbox_id=command.outbox_id,
                    ref=command.ref,
                    receipt_id=f"forged:{command.outbox_id}",
                    ledger_revision=command.expected_ledger_revision + 1,
                    ledger_empty=True,
                    fencing_token="lwtf_forged",
                    terminal_kind=command.terminal_kind,
                    terminal_proof_id=command.terminal_proof_id,
                    terminal_proof_receipt_id=command.terminal_proof_receipt_id,
                    terminal_proof_source_run_id=command.terminal_proof_source_run_id,
                )
            )
        assert stale_fence.value.code == "HUB-WORK-THREAD-STATE-CONFLICT"

        with pytest.raises(HubRuntimeError) as stale_revision:
            state.logical_work_threads.record_destroy_receipt(
                LedgerDestroyReceipt(
                    outbox_id=command.outbox_id,
                    ref=command.ref,
                    receipt_id=f"stale-revision:{command.outbox_id}",
                    ledger_revision=command.expected_ledger_revision,
                    ledger_empty=True,
                    fencing_token=command.fencing_token,
                    terminal_kind=command.terminal_kind,
                    terminal_proof_id=command.terminal_proof_id,
                    terminal_proof_receipt_id=command.terminal_proof_receipt_id,
                    terminal_proof_source_run_id=command.terminal_proof_source_run_id,
                )
            )
        assert stale_revision.value.code == "HUB-WORK-THREAD-STATE-CONFLICT"

        ledger.destroy_ready = True
        ledger.destroy_ledger_empty = False
        state.logical_work_threads.replay_pending()
        assert (
            state.logical_work_threads.thread_for_run(created.run_id).status
            == LogicalWorkThreadStatus.CLOSING
        )
        ledger.destroy_ledger_empty = True
        state.logical_work_threads.replay_pending()
        released = state.logical_work_threads.thread_for_run(created.run_id)
        assert released.status == LogicalWorkThreadStatus.RELEASED
        assert released.ledger_destroy_revision == 2
    finally:
        state.stop()


def test_closing_destroy_outbox_replays_after_physical_interruption(tmp_path) -> None:
    first = _state_service(tmp_path)
    first.start()
    try:
        first_ledger = _RecordingLedger(destroy_ready=False)
        first.logical_work_threads.bind_ledger_port(first_ledger)
        _, created = _register(first, "work-thread:closing-recovery")
        ref = first.logical_work_threads.bind_run(created.run_id)
        assert first.logical_work_threads.prepare_for_model(created.run_id).ready
        first.logical_work_threads.park_for_run(created.run_id)
        _complete_run(first, created.run_id)
        proof = _goal_proof(first, created.run_id)
        assert (
            first.logical_work_threads.request_release(
                terminal_proof_id=proof.proof_id,
            ).status
            == LogicalWorkThreadStatus.CLOSING
        )
        assert len(first_ledger.destroy_commands) == 1
    finally:
        first.stop()

    second = _state_service(tmp_path)
    second.start()
    try:
        assert second.logical_work_threads.thread_for_run(
            created.run_id
        ).status == LogicalWorkThreadStatus.CLOSING
        recovered_ledger = _RecordingLedger()
        second.logical_work_threads.bind_ledger_port(recovered_ledger)
        released = second.logical_work_threads.thread_for_run(created.run_id)
        assert released.ref == ref
        assert released.status == LogicalWorkThreadStatus.RELEASED
        assert len(recovered_ledger.destroy_commands) == 1
    finally:
        second.stop()


def test_release_fails_closed_without_application_readiness_port(tmp_path) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )
    state.start()
    try:
        state.logical_work_threads.bind_ledger_port(_RecordingLedger())
        _, created = _register(state, "work-thread:unbound-release-readiness")
        assert state.logical_work_threads.prepare_for_model(created.run_id).ready
        state.logical_work_threads.park_for_run(created.run_id)
        _complete_run(state, created.run_id)
        proof = _goal_proof(state, created.run_id)

        with pytest.raises(HubRuntimeError) as denied:
            state.logical_work_threads.request_release(
                terminal_proof_id=proof.proof_id,
            )
        assert denied.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
        assert denied.value.details["blockers"] == [
            "release_readiness_port_unbound"
        ]
        assert (
            state.logical_work_threads.thread_for_run(created.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )
    finally:
        state.stop()


def test_release_waits_for_terminal_response_tool_effect_and_child_work(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    try:
        ledger = _RecordingLedger()
        state.logical_work_threads.bind_ledger_port(ledger)
        _, created = _register(state, "work-thread:release-readiness")
        assert state.logical_work_threads.prepare_for_model(created.run_id).ready
        state.logical_work_threads.park_for_run(created.run_id)
        _complete_run(state, created.run_id)

        child_blockers = ["active_child_work:child-1"]
        state.logical_work_threads.bind_release_readiness_port(
            RuntimeWorkThreadReleaseReadiness(
                response_outbox=state.response_outbox,
                outbound_intents=state.outbound_intents,
                tool_executions=state.tool_executions,
                durable_child_work_checker=lambda _ref, _runs: (),
                active_child_work_checker=lambda _ref, _runs: tuple(child_blockers),
            )
        )
        event = message_event("work-thread:release-readiness-response")
        response = HubResponse(
            response_id=response_id_for_emission(created.run_id, "release-final"),
            run_id=created.run_id,
            inbound_event_id=event.event_id,
            sequence=1,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text="terminal reply")],
        )
        state.response_outbox.enqueue(response, emission_key="release-final")
        outbound = state.outbound_intents.prepare(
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
                physical_target={"target": "release-test"},
            ),
            request=OutboundSendRequest(
                route_id="route_" + "c" * 32,
                expected_route_revision=1,
                text="outbound effect must settle",
                idempotency_key="release-outbound-effect",
                reason="release readiness test",
            ),
            owner_id="person-release",
            principal_id="principal-release",
            origin_run_id=created.run_id,
        )
        request = ToolExecutionRequest(
            run_id=created.run_id,
            invocation_id=new_invocation_id(),
            tool_call_id=new_tool_call_id(),
            item_index=0,
            capability_id="test.release-effect",
            llm_name="test_release_effect",
            arguments={"release": True},
            arguments_hash=canonical_json_hash({"release": True}),
            catalog_generation=1,
            catalog_hash="a" * 64,
            runtime_generation=1,
        )
        state.tool_executions.reserve(request)
        proof = _goal_proof(state, created.run_id)
        with pytest.raises(HubRuntimeError) as blocked:
            state.logical_work_threads.request_release(terminal_proof_id=proof.proof_id)
        assert blocked.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
        assert set(blocked.value.details["blockers"]) >= {
            f"pending_response:{response.response_id}",
            f"prepared_outbound_intent:{outbound.intent_id}",
            f"reserved_tool_execution:{created.run_id}:{request.tool_call_id}",
            "active_child_work:child-1",
        }
        assert (
            state.logical_work_threads.thread_for_run(created.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )
        assert state.logical_work_threads.thread_for_run(
            created.run_id
        ).release_requested is False
        host_control = LogicalWorkThreadHostControl(state.logical_work_threads)

        delivery = state.response_outbox.claim(
            adapter="test",
            instance_id="instance-1",
            consumer_id="consumer",
            lease_seconds=1,
        )[0]
        state.response_outbox.ack(
            delivery.response.response_id,
            consumer_id=delivery.consumer_id,
            lease_id=delivery.lease_id,
        )
        assert (
            host_control.request_goal_completion_release_if_ready(created.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )

        now = utc_now()
        state.tool_executions.complete(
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
            host_control.request_goal_completion_release_if_ready(created.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )
        child_blockers.clear()
        assert (
            host_control.request_goal_completion_release_if_ready(created.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )
        state.outbound_intents.transition(
            outbound,
            expected_status=OutboundIntentStatus.PREPARED,
            next_status=OutboundIntentStatus.CANCELLED,
        )
        assert (
            host_control.request_goal_completion_release_if_ready(created.run_id).status
            == LogicalWorkThreadStatus.RELEASED
        )
    finally:
        state.stop()


def test_authorized_cancellation_derives_receipt_from_durable_run_then_releases(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    try:
        state.logical_work_threads.bind_ledger_port(_RecordingLedger())
        _, created = _register(state, "work-thread:authorized-cancellation")
        assert state.logical_work_threads.prepare_for_model(created.run_id).ready
        state.logical_work_threads.park_for_run(created.run_id)
        _cancel_run(state, created.run_id)
        assert not hasattr(state.logical_work_threads, "issue_host_terminal_proof")
        proof = LogicalWorkThreadHostControl(
            state.logical_work_threads
        ).issue_authorized_cancellation_proof(created.run_id)
        assert (
            state.logical_work_threads.request_release(
                terminal_proof_id=proof.proof_id
            ).status
            == LogicalWorkThreadStatus.RELEASED
        )
    finally:
        state.stop()


def test_autonomous_release_atomically_rejects_child_registered_after_preflight(
    tmp_path,
) -> None:
    state = _state_service(tmp_path)
    state.start()
    try:
        _, created = _register(state, "work-thread:release-child-race")
        ref = state.logical_work_threads.bind_run(created.run_id)
        callback_id = "callback-registered-after-preflight"
        ledger = _ReleaseReadyHookLedger(
            lambda: state.logical_work_threads.register_workbench_callback_child(
                owner_run_id=created.run_id,
                callback_id=callback_id,
            )
        )
        state.logical_work_threads.bind_ledger_port(ledger)
        state.logical_work_threads.bind_release_readiness_port(
            RuntimeWorkThreadReleaseReadiness(
                response_outbox=state.response_outbox,
                outbound_intents=state.outbound_intents,
                tool_executions=state.tool_executions,
                durable_child_work_checker=(
                    state.logical_work_thread_repository.child_work_blockers
                ),
            )
        )
        assert state.logical_work_threads.prepare_for_model(created.run_id).ready
        state.logical_work_threads.park_for_run(created.run_id)
        _complete_run(state, created.run_id)

        host_control = LogicalWorkThreadHostControl(state.logical_work_threads)
        waiting = host_control.request_goal_completion_release_if_ready(created.run_id)
        assert waiting.ref == ref
        assert waiting.status == LogicalWorkThreadStatus.PARKED
        assert waiting.release_requested is False
        child = state.logical_work_thread_repository.list_child_work(ref)[0]
        assert child.child_key == callback_id

        state.logical_work_threads.settle_workbench_callback(
            owner_run_id=created.run_id,
            callback_id=callback_id,
        )
        released = host_control.request_goal_completion_release_if_ready(created.run_id)
        assert released.status == LogicalWorkThreadStatus.RELEASED
    finally:
        state.stop()


def test_release_rechecks_effect_inserted_between_preflight_and_fence(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    try:
        _, created = _register(state, "work-thread:release-effect-race")
        ref = state.logical_work_threads.bind_run(created.run_id)
        inserted: list[Any] = []

        def insert_outbound() -> None:
            inserted.append(
                state.outbound_intents.prepare(
                    route=OutboundRouteProjection(
                        route_id="route_" + "d" * 32,
                        owner_id="person-release-race",
                        principal_id="principal-release-race",
                        connector_id="test.release-race",
                        connector_instance="instance-release-race",
                        display_label="Release race test",
                        channel_kind="test",
                        route_revision=1,
                        route_fingerprint="c" * 64,
                        physical_target={"target": "release-race-test"},
                    ),
                    request=OutboundSendRequest(
                        route_id="route_" + "d" * 32,
                        expected_route_revision=1,
                        text="effect inserted between release checks",
                        idempotency_key="release-outbound-race",
                        reason="release atomic boundary test",
                    ),
                    owner_id="person-release-race",
                    principal_id="principal-release-race",
                    origin_run_id=created.run_id,
                )
            )

        state.logical_work_threads.bind_ledger_port(
            _ReleaseReadyHookLedger(insert_outbound)
        )
        state.logical_work_threads.bind_release_readiness_port(
            RuntimeWorkThreadReleaseReadiness(
                response_outbox=state.response_outbox,
                outbound_intents=state.outbound_intents,
                tool_executions=state.tool_executions,
                durable_child_work_checker=(
                    state.logical_work_thread_repository.child_work_blockers
                ),
            )
        )
        assert state.logical_work_threads.prepare_for_model(created.run_id).ready
        state.logical_work_threads.park_for_run(created.run_id)
        _complete_run(state, created.run_id)

        proof = _goal_proof(state, created.run_id)
        with pytest.raises(HubRuntimeError) as denied:
            state.logical_work_threads.request_release(
                terminal_proof_id=proof.proof_id,
            )
        assert inserted
        assert denied.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
        assert denied.value.details["blockers"] == [
            f"prepared_outbound_intent:{inserted[0].intent_id}"
        ]
        waiting = state.logical_work_threads.thread_for_run(created.run_id)
        assert waiting.ref == ref
        assert waiting.status == LogicalWorkThreadStatus.PARKED
        assert waiting.release_requested is False
        blocker = inserted[0]
        assert state.outbound_intents.release_blockers_for_runs(
            (created.run_id,)
        ) == (f"prepared_outbound_intent:{blocker.intent_id}",)

        state.outbound_intents.transition(
            blocker,
            expected_status=OutboundIntentStatus.PREPARED,
            next_status=OutboundIntentStatus.CANCELLED,
        )
        assert (
            state.logical_work_threads.request_release(
                terminal_proof_id=proof.proof_id,
            ).status
            == LogicalWorkThreadStatus.RELEASED
        )
    finally:
        state.stop()


def test_maintenance_recovers_accepted_feedback_owner_release(tmp_path) -> None:
    from core.beichen_hub.agent_tasks.maintenance import AgentTaskMaintenance

    state = _state_service(tmp_path)
    state.start()
    try:
        state.logical_work_threads.bind_ledger_port(_RecordingLedger())
        state.logical_work_threads.bind_release_readiness_port(
            RuntimeWorkThreadReleaseReadiness(
                response_outbox=state.response_outbox,
                outbound_intents=state.outbound_intents,
                tool_executions=state.tool_executions,
                durable_child_work_checker=(
                    state.logical_work_thread_repository.child_work_blockers
                ),
            )
        )
        _, owner = _register(state, "work-thread:post-ack-recovery")
        ref = state.logical_work_threads.bind_run(owner.run_id)
        assert state.logical_work_threads.prepare_for_model(owner.run_id).ready
        task = state.agent_tasks.create_waiting_task(
            owner_run_id=owner.run_id,
            task_name="recover",
            task_summary="Recover owner release after feedback acknowledgement",
            feedback_correlation="post-ack-recovery",
            logical_work_thread_ref=ref,
            wait_seconds=None,
            task_kind="workbench_task",
        )
        _complete_run(state, owner.run_id)
        state.logical_work_threads.park_after_terminal_run(owner.run_id)
        host_control = LogicalWorkThreadHostControl(state.logical_work_threads)
        waiting = host_control.request_goal_completion_release_if_ready(owner.run_id)
        assert waiting.status == LogicalWorkThreadStatus.PARKED
        assert waiting.release_requested is False

        terminal = state.agent_tasks.settle_workbench_terminal(
            task.task_id,
            terminal_disposition="completed",
            result_summary="Done",
        )
        state.agent_tasks.acknowledge_feedback(
            terminal.task_id,
            feedback_event_id=terminal.feedback_event_id or "",
        )
        maintenance = AgentTaskMaintenance(
            state.agent_tasks,
            owner_release_retry=(
                host_control.request_goal_completion_release_if_ready
            ),
        )
        result = maintenance.run_once(
            submit_event=lambda _event, **_scope: None,
        )

        assert result["post_ack_release_checked"] == 1
        assert result["post_ack_release_released"] == 1
        assert result["post_ack_release_failed"] == 0
        assert state.logical_work_threads.thread_for_run(
            owner.run_id
        ).status == LogicalWorkThreadStatus.RELEASED
        assert (
            state.agent_tasks.post_ack_release_candidate_page().candidates == ()
        )
    finally:
        state.stop()


def test_handoff_requires_ready_target_and_derives_host_acceptance(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    try:
        state.logical_work_threads.bind_ledger_port(_RecordingLedger())
        _, source = _register(state, "work-thread:handoff-release:source")
        _, target = _register(state, "work-thread:handoff-release:target")
        source_ref = state.logical_work_threads.bind_run(source.run_id)
        state.logical_work_threads.bind_run(target.run_id)
        assert state.logical_work_threads.prepare_for_model(source.run_id).ready
        state.logical_work_threads.park_for_run(source.run_id)
        _complete_run(state, source.run_id)

        with pytest.raises(HubRuntimeError) as not_ready:
            LogicalWorkThreadHostControl(
                state.logical_work_threads
            ).issue_handoff_completed_proof(
                source_run_id=source.run_id,
                target_run_id=target.run_id,
            )
        assert not_ready.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"

        assert state.logical_work_threads.prepare_for_model(target.run_id).ready
        proof = LogicalWorkThreadHostControl(
            state.logical_work_threads
        ).issue_handoff_completed_proof(
            source_run_id=source.run_id,
            target_run_id=target.run_id,
        )
        released = state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id
        )
        assert released.ref == source_ref
        assert released.status == LogicalWorkThreadStatus.RELEASED
        assert released.release_reason == "handoff_completed_ledger_destroyed"
    finally:
        state.stop()


def test_explicit_same_path_handoff_reuses_source_thread_only_before_target_starts(
    tmp_path,
) -> None:
    state = _state_service(tmp_path)
    state.start()
    try:
        state.logical_work_threads.bind_ledger_port(_RecordingLedger())
        _, source = _register(state, "work-thread:handoff:source")
        _, target = _register(state, "work-thread:handoff:target")
        source_ref = state.logical_work_threads.bind_run(source.run_id)
        target_ref = state.logical_work_threads.bind_run(target.run_id)
        assert source_ref != target_ref
        assert state.logical_work_threads.prepare_for_model(source.run_id).ready

        inherited = state.logical_work_threads.inherit_same_path(
            source_run_id=source.run_id,
            target_run_id=target.run_id,
        )
        assert inherited == source_ref
        assert state.logical_work_threads.thread_for_run(target.run_id).ref == source_ref
        assert (
            state.logical_work_thread_repository.get(target_ref).status
            == LogicalWorkThreadStatus.RELEASED
        )
    finally:
        state.stop()


class _RecordingProcessor:
    def __init__(self) -> None:
        self.contexts: list[RunContext] = []
        self._lock = threading.Lock()

    def process(self, context: RunContext) -> RunDirective:
        with self._lock:
            self.contexts.append(context)
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


def test_concurrent_runs_do_not_call_processor_before_ledger_receipts(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    processor = _RecordingProcessor()
    ledger = _RecordingLedger(create_ready=False)
    state.logical_work_threads.bind_ledger_port(ledger)
    runtime = BeichenHubRuntime(
        processor=processor,
        repository=state.run_repository,
        logical_work_threads=state.logical_work_threads,
        config=HubRuntimeConfig(
            worker_threads=2,
            coordinator_interval_seconds=0.005,
        ),
    )
    runtime.start()
    try:
        first = runtime.submit_event(
            message_event("work-thread:gate:first", session_id="first")
        )
        second = runtime.submit_event(
            message_event("work-thread:gate:second", session_id="second")
        )
        time.sleep(0.075)
        assert processor.contexts == []
        assert len(ledger.create_commands) >= 2

        ledger.create_ready = True
        _wait_until(lambda: len(processor.contexts) == 2)
        refs = {context.logical_work_thread for context in processor.contexts}
        assert None not in refs
        assert len(refs) == 2
        _wait_until(
            lambda: runtime.get_run(first.run_id).status == HubRunStatus.COMPLETED
            and runtime.get_run(second.run_id).status == HubRunStatus.COMPLETED
        )
    finally:
        runtime.stop()
        state.stop()


def test_record_only_message_keeps_normal_run_without_creating_model_ledger(
    tmp_path,
) -> None:
    state = _state_service(tmp_path)
    state.start()
    processor = _RecordingProcessor()
    ledger = _RecordingLedger(create_ready=False)
    state.logical_work_threads.bind_ledger_port(ledger)
    runtime = BeichenHubRuntime(
        processor=processor,
        repository=state.run_repository,
        logical_work_threads=state.logical_work_threads,
        config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
    )
    runtime.start()
    try:
        record_only = message_event("work-thread:record-only").model_copy(
            update={"execution": None, "reply_target": None}
        )
        submitted = runtime.submit_event(record_only)

        _wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.COMPLETED
        )

        assert len(processor.contexts) == 1
        assert processor.contexts[0].logical_work_thread is None
        assert ledger.create_commands == []
        with pytest.raises(HubRuntimeError):
            state.logical_work_threads.thread_for_run(submitted.run_id)
    finally:
        runtime.stop()
        state.stop()


class _HandoffProcessor:
    def __init__(self) -> None:
        self.source_started = threading.Event()
        self.allow_handoff = threading.Event()
        self.source_ref: LogicalWorkThreadRef | None = None
        self.inherited_ref: LogicalWorkThreadRef | None = None
        self.target_ref: LogicalWorkThreadRef | None = None

    def process(self, context: RunContext) -> RunDirective:
        if not self.source_started.is_set():
            self.source_ref = context.logical_work_thread
            self.source_started.set()
            assert self.allow_handoff.wait(timeout=2)
            target = context.next_later_input()
            assert target is not None
            self.inherited_ref = context.inherit_later_input_work_thread(target[0])
        else:
            self.target_ref = context.logical_work_thread
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


def test_coordinator_same_path_handoff_propagates_runtime_owned_ref(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    processor = _HandoffProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        repository=state.run_repository,
        logical_work_threads=state.logical_work_threads,
        config=HubRuntimeConfig(
            worker_threads=1,
            coordinator_interval_seconds=0.005,
        ),
    )
    runtime.start()
    try:
        source = runtime.submit_event(
            message_event("work-thread:runtime-handoff:source", session_id="same")
        )
        assert processor.source_started.wait(timeout=2)
        target = runtime.submit_event(
            message_event("work-thread:runtime-handoff:target", session_id="same")
        )
        processor.allow_handoff.set()
        _wait_until(
            lambda: runtime.get_run(source.run_id).status == HubRunStatus.COMPLETED
            and runtime.get_run(target.run_id).status == HubRunStatus.COMPLETED
        )
        assert processor.source_ref is not None
        assert processor.inherited_ref == processor.source_ref
        assert processor.target_ref == processor.source_ref
    finally:
        processor.allow_handoff.set()
        runtime.stop()
        state.stop()


def test_coordinator_does_not_park_shared_thread_until_all_bound_runs_are_terminal(
    tmp_path,
) -> None:
    """A resumable/non-terminal Run must not park another Run's ledger."""

    state = _state_service(tmp_path)
    state.start()
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    coordinator = RunCoordinator(
        generation=1,
        config=HubRuntimeConfig(
            worker_threads=2,
            coordinator_interval_seconds=0.005,
        ),
        repository=state.run_repository,
        processor=_RecordingProcessor(),
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
        logical_work_threads=state.logical_work_threads,
    )
    try:
        _, source = _register(
            state,
            "work-thread:shared:source",
            session_id="source",
        )
        _, target = _register(
            state,
            "work-thread:shared:target",
            session_id="target",
        )
        source_ref = state.logical_work_threads.bind_run(source.run_id)
        state.logical_work_threads.bind_run(target.run_id)
        assert state.logical_work_threads.prepare_for_model(source.run_id).ready
        assert (
            state.logical_work_threads.inherit_same_path(
                source_run_id=source.run_id,
                target_run_id=target.run_id,
            )
            == source_ref
        )

        source_lease = "shared-source"
        source_running = state.run_repository.claim_for_execution(
            source.run_id,
            generation=1,
            lease_id=source_lease,
        )
        target_lease = "shared-target"
        target_running = state.run_repository.claim_for_execution(
            target.run_id,
            generation=1,
            lease_id=target_lease,
        )

        # Queued is a valid resumable checkpoint and must not park the shared
        # thread, even while another bound Run is still running.
        checkpoint = source_running.state.transition(HubRunStatus.QUEUED)
        coordinator._record_run_state(checkpoint)
        assert (
            state.logical_work_threads.thread_for_run(source.run_id).status
            == LogicalWorkThreadStatus.ACTIVE
        )

        source_terminal = state.run_repository.replace_state(
            source.run_id,
            expected_revision=source_running.state.revision,
            state=source_running.state.transition(HubRunStatus.COMPLETED),
            generation=1,
            lease_id=source_lease,
        ).state
        coordinator._record_run_state(source_terminal)
        assert (
            state.logical_work_threads.thread_for_run(source.run_id).status
            == LogicalWorkThreadStatus.ACTIVE
        )

        target_terminal = state.run_repository.replace_state(
            target.run_id,
            expected_revision=target_running.state.revision,
            state=target_running.state.transition(HubRunStatus.COMPLETED),
            generation=1,
            lease_id=target_lease,
        ).state
        coordinator._record_run_state(target_terminal)
        assert (
            state.logical_work_threads.thread_for_run(target.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )
    finally:
        state.stop()


def test_shared_thread_release_requires_all_bound_runs_and_destroy_receipt(
    tmp_path,
) -> None:
    """Release must wait for every bound Run and an empty-ledger receipt."""

    state = _state_service(tmp_path)
    state.start()
    ledger = _RecordingLedger()
    state.logical_work_threads.bind_ledger_port(ledger)
    try:
        _, first = _register(
            state,
            "work-thread:release-gate:first",
            session_id="first",
        )
        _, second = _register(
            state,
            "work-thread:release-gate:second",
            session_id="second",
        )
        shared_ref = state.logical_work_threads.bind_run(first.run_id)
        state.logical_work_threads.bind_run(second.run_id)
        assert state.logical_work_threads.prepare_for_model(first.run_id).ready
        assert (
            state.logical_work_threads.inherit_same_path(
                source_run_id=first.run_id,
                target_run_id=second.run_id,
            )
            == shared_ref
        )

        _complete_run(state, first.run_id)
        assert (
            state.logical_work_threads.park_for_run(first.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )
        with pytest.raises(HubRuntimeError) as active_bound_run:
            proof = _goal_proof(state, first.run_id)
            state.logical_work_threads.request_release(
                terminal_proof_id=proof.proof_id,
            )
        assert active_bound_run.value.code == "HUB-WORK-THREAD-RELEASE-DENIED"
        assert ledger.destroy_commands == []
        assert (
            state.logical_work_threads.thread_for_run(first.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )

        _complete_run(state, second.run_id)
        assert (
            state.logical_work_threads.park_after_terminal_run(second.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )

        ledger.destroy_ready = False
        closing = state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id,
        )
        assert closing.status == LogicalWorkThreadStatus.CLOSING
        assert ledger.destroy_commands
        state.logical_work_threads.replay_pending()
        assert (
            state.logical_work_threads.thread_for_run(first.run_id).status
            == LogicalWorkThreadStatus.CLOSING
        )

        ledger.destroy_ready = True
        ledger.destroy_ledger_empty = False
        state.logical_work_threads.replay_pending()
        assert (
            state.logical_work_threads.thread_for_run(first.run_id).status
            == LogicalWorkThreadStatus.CLOSING
        )

        ledger.destroy_ledger_empty = True
        state.logical_work_threads.replay_pending()
        released = state.logical_work_threads.thread_for_run(first.run_id)
        assert released.status == LogicalWorkThreadStatus.RELEASED
        assert released.ledger_destroy_receipt_id is not None
    finally:
        state.stop()


class _ContextQuerySpy:
    provider_id = "test.logical_work_thread_query"

    def __init__(self) -> None:
        self.queries = []

    def query(self, query):
        self.queries.append(query)
        return [
            ContextFragment(
                fragment_id="test:logical-work-thread",
                provider_id=self.provider_id,
                category="test",
                content="captured",
                priority=1,
                relevance=1,
                provenance="test",
            )
        ]


def test_prompt_snapshot_and_request_keep_the_immutable_work_thread_ref(tmp_path) -> None:
    spy = _ContextQuerySpy()
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(providers=(spy,)),
    )
    event = message_event("work-thread:prompt")
    ref = LogicalWorkThreadRef()
    assembly = manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id="run_" + "a" * 32,
        invocation_id="inv_" + "b" * 32,
        logical_work_thread=ref,
    )
    request = build_agent_request(
        root_event=event,
        run_id="run_" + "a" * 32,
        assembly=assembly,
        max_output_tokens=2_000,
    )
    assert spy.queries[-1].logical_work_thread == ref
    assert assembly.snapshot.logical_work_thread == ref
    assert request.metadata["beichen_logical_work_thread_id"] == ref.thread_id
    assert (
        request.metadata["beichen_logical_work_thread_generation"]
        == ref.generation
    )


def test_agent_tool_context_uses_only_the_runtime_owned_work_thread(tmp_path) -> None:
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
    )
    event = message_event("work-thread:tool-context")
    ref = LogicalWorkThreadRef()
    invocation_id = new_invocation_id()
    assembly = manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id="run_" + "c" * 32,
        invocation_id=invocation_id,
        logical_work_thread=ref,
    )
    state = HubRunState.create(event.event_id, run_id="run_" + "c" * 32)
    context = RunContext(
        run_state=state,
        root_event=event,
        trigger_event=event,
        generation=1,
        logical_work_thread=ref,
        _advance_phase=lambda _phase, _invocation: state,
        _publish=lambda _kind, _items, _metadata, _key: None,
        _is_cancelled=lambda: False,
    )
    runner = object.__new__(AgentRunner)
    tool_context = runner._tool_context(
        context,
        assembly,
        invocation_id=invocation_id,
    )
    assert tool_context.logical_work_thread == ref

    mismatched_context = RunContext(
        run_state=state,
        root_event=event,
        trigger_event=event,
        generation=1,
        logical_work_thread=LogicalWorkThreadRef(),
        _advance_phase=lambda _phase, _invocation: state,
        _publish=lambda _kind, _items, _metadata, _key: None,
        _is_cancelled=lambda: False,
    )
    with pytest.raises(HubRuntimeError) as mismatch:
        runner._tool_context(
            mismatched_context,
            assembly,
            invocation_id=invocation_id,
        )
    assert mismatch.value.code == "HUB-AGENT-PROTOCOL-INVALID"


class _RetryGateProcessor:
    def __init__(self) -> None:
        self.started = threading.Event()
        self.release = threading.Event()

    def process(self, _context: RunContext) -> RunDirective:
        self.started.set()
        self.release.wait(timeout=2)
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


def test_coordinator_retry_submission_inherits_before_queue_and_is_idempotent(
    tmp_path,
) -> None:
    state = _state_service(tmp_path)
    state.start()
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    processor = _RetryGateProcessor()
    coordinator = RunCoordinator(
        generation=1,
        config=HubRuntimeConfig(
            worker_threads=1,
            input_queue_size=4,
            coordinator_interval_seconds=0.005,
        ),
        repository=state.run_repository,
        processor=processor,
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
        logical_work_threads=state.logical_work_threads,
    )
    coordinator.start()
    try:
        source = coordinator.submit(
            message_event("formal-retry:source", session_id="formal-source")
        )
        assert processor.started.wait(timeout=2)
        source_ref = state.logical_work_threads.thread_for_run(source.run_id).ref

        target_event = message_event(
            "formal-retry:target",
            session_id="formal-target",
        )
        target = coordinator.submit(
            target_event,
            continuation_source_run_id=source.run_id,
        )
        assert state.logical_work_threads.thread_for_run(target.run_id).ref == source_ref

        processor.release.set()
        _wait_until(
            lambda: state.run_repository.get(source.run_id).state.status
            == HubRunStatus.COMPLETED
            and state.run_repository.get(target.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        proof = LogicalWorkThreadHostControl(
            state.logical_work_threads
        ).issue_goal_completion_proof(target.run_id)
        released = state.logical_work_threads.request_release(
            terminal_proof_id=proof.proof_id
        )
        assert released.status == LogicalWorkThreadStatus.RELEASED

        duplicate = coordinator.submit(
            target_event,
            continuation_source_run_id=source.run_id,
        )
        assert duplicate.duplicate is True
        assert duplicate.run_id == target.run_id
        assert state.logical_work_threads.thread_for_run(duplicate.run_id).ref == source_ref
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)
        state.stop()


def test_invalid_retry_source_fails_before_creating_target_thread(tmp_path) -> None:
    state = _state_service(tmp_path)
    state.start()
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    coordinator = RunCoordinator(
        generation=1,
        config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
        repository=state.run_repository,
        processor=_RecordingProcessor(),
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
        logical_work_threads=state.logical_work_threads,
    )
    coordinator.start()
    event = message_event("formal-retry:invalid-source")
    try:
        with pytest.raises(HubRuntimeError) as invalid:
            coordinator.submit(
                event,
                continuation_source_run_id="run_" + "f" * 32,
            )
        assert invalid.value.code == "HUB-WORK-THREAD-NOT-FOUND"
        target = state.run_repository.find_by_deduplication_key(
            event.deduplication_key
        )
        assert target is not None
        assert target.state.status == HubRunStatus.CANCELLED
        with pytest.raises(HubRuntimeError):
            state.logical_work_threads.thread_for_run(target.state.run_id)
    finally:
        coordinator.stop(graceful_timeout_seconds=1)
        state.stop()


def test_workbench_terminal_continues_the_actual_owner_thread(tmp_path) -> None:
    from types import SimpleNamespace
    from core.beichen_hub.runtime import BeichenHubRuntime
    from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
    from core.beichen_hub.sidecar_protocol import SidecarRequest

    state = _state_service(tmp_path)
    state.start()
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    processor = _RetryGateProcessor()
    coordinator = RunCoordinator(
        generation=1,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
        repository=state.run_repository,
        processor=processor,
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
        logical_work_threads=state.logical_work_threads,
    )
    coordinator.start()
    try:
        owner = coordinator.submit(message_event("workbench-owner"))
        assert processor.started.wait(timeout=2)
        owner_ref = state.logical_work_threads.thread_for_run(owner.run_id).ref
        task = state.agent_tasks.create_waiting_task(
            owner_run_id=owner.run_id, task_name="review", task_summary="Review a file",
            feedback_correlation="workbench-terminal-test", logical_work_thread_ref=owner_ref,
            wait_seconds=None, task_kind="workbench_task",
        )
        processor.release.set()
        _wait_until(
            lambda: state.run_repository.get(owner.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        assert (
            state.logical_work_threads.park_after_terminal_run(owner.run_id).status
            == LogicalWorkThreadStatus.PARKED
        )
        sidecar = object.__new__(SidecarApplicationRuntime)
        sidecar.yichen_bridge = None
        submissions = []
        def submit(event, **scope):
            result = coordinator.submit(event, **scope)
            submissions.append(result)
            return result
        runtime = object.__new__(BeichenHubRuntime)
        runtime.submit_event_with_acceptance = submit
        sidecar.application = SimpleNamespace(
            runtime=runtime, runtime_state=state,
            runtime_evidence=None,
        )
        receipts = []
        def reject(code, **_kwargs):
            raise AssertionError(code)
        responder = SimpleNamespace(complete=receipts.append, fail=reject)
        request = SidecarRequest(
            request_id="workbench-terminal", operation="beichen.workbench.terminal", trace={},
            payload={"local_task_id":task.task_id,"owner_run_id":owner.run_id,
                "logical_work_thread_ref":owner_ref.model_dump(mode="json"),
                "execution_ref":"llm-task:test", "report_ref":"llm-terminal-report:test",
                "terminal_disposition":"completed", "result_summary":"Done",
                "business_target_ref":None,
                "finished_at_unix_ms":int(utc_now().timestamp()*1000)},
            max_output_bytes=4096,
        )
        sidecar._handle_workbench_terminal(request, responder)
        assert receipts[0]["accepted"] is True
        assert state.logical_work_threads.thread_for_run(submissions[0].run_id).ref == owner_ref
        sidecar._handle_workbench_terminal(request, responder)
        assert submissions[1].run_id == submissions[0].run_id
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)
        state.stop()


def test_goal_completion_keeps_callback_thread_open_until_feedback_is_accepted(
    tmp_path,
) -> None:
    from types import SimpleNamespace
    from core.beichen_hub.runtime import BeichenHubRuntime
    from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
    from core.beichen_hub.sidecar_protocol import SidecarRequest

    state = _state_service(tmp_path)
    state.start()
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    state.logical_work_threads.bind_release_readiness_port(
        RuntimeWorkThreadReleaseReadiness(
            response_outbox=state.response_outbox,
            outbound_intents=state.outbound_intents,
            tool_executions=state.tool_executions,
            durable_child_work_checker=(
                state.logical_work_thread_repository.child_work_blockers
            ),
        )
    )
    processor = _RetryGateProcessor()
    coordinator = RunCoordinator(
        generation=1,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
        repository=state.run_repository,
        processor=processor,
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
        logical_work_threads=state.logical_work_threads,
    )
    coordinator.start()
    try:
        owner = coordinator.submit(message_event("workbench-r10-owner"))
        assert processor.started.wait(timeout=2)
        owner_ref = state.logical_work_threads.thread_for_run(owner.run_id).ref
        task = state.agent_tasks.create_waiting_task(
            owner_run_id=owner.run_id,
            task_name="review",
            task_summary="Review a file",
            feedback_correlation="workbench-r10-terminal-test",
            logical_work_thread_ref=owner_ref,
            wait_seconds=None,
            task_kind="workbench_task",
        )
        processor.release.set()
        _wait_until(
            lambda: state.run_repository.get(owner.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        state.logical_work_threads.park_after_terminal_run(owner.run_id)
        host_control = LogicalWorkThreadHostControl(
            state.logical_work_threads
        )
        waiting = host_control.request_goal_completion_release_if_ready(owner.run_id)
        assert waiting.status == LogicalWorkThreadStatus.PARKED
        assert waiting.release_requested is False

        sidecar = object.__new__(SidecarApplicationRuntime)
        sidecar.yichen_bridge = None
        submissions = []

        def submit(event, **scope):
            result = coordinator.submit(event, **scope)
            submissions.append(result)
            return result

        runtime = object.__new__(BeichenHubRuntime)
        runtime.submit_event_with_acceptance = submit
        sidecar.application = SimpleNamespace(
            runtime=runtime,
            runtime_state=state,
            runtime_evidence=None,
            work_thread_host_control=host_control,
        )
        outcomes = []
        responder = SimpleNamespace(
            complete=lambda payload: outcomes.append(("complete", payload)),
            fail=lambda code, **values: outcomes.append(
                ("fail", code, values.get("retryable"))
            ),
        )
        sidecar._handle_workbench_terminal(
            SidecarRequest(
                request_id="workbench-r10-terminal",
                operation="beichen.workbench.terminal",
                trace={},
                payload={
                    "local_task_id": task.task_id,
                    "owner_run_id": owner.run_id,
                    "logical_work_thread_ref": owner_ref.model_dump(mode="json"),
                    "execution_ref": "llm-task:r10-test",
                    "report_ref": "llm-terminal-report:r10-test",
                    "terminal_disposition": "failed",
                    "failure_summary": "worker failed",
                    "business_target_ref": None,
                    "finished_at_unix_ms": int(utc_now().timestamp() * 1000),
                },
                max_output_bytes=4096,
            ),
            responder,
        )
        assert outcomes[0][0] == "complete"
        assert outcomes[0][1]["accepted"] is True
        assert outcomes[0][1]["post_ack_release"]["status"] == "pending"
        accepted = state.agent_tasks.get_task(task.task_id)
        assert accepted is not None and accepted.feedback_accepted_at is not None
        assert submissions[0].accepted is True
        assert state.logical_work_threads.thread_for_run(submissions[0].run_id).ref == owner_ref

        sidecar._handle_workbench_terminal(
            SidecarRequest(
                request_id="workbench-r10-terminal-duplicate",
                operation="beichen.workbench.terminal",
                trace={},
                payload={
                    "local_task_id": task.task_id,
                    "owner_run_id": owner.run_id,
                    "logical_work_thread_ref": owner_ref.model_dump(mode="json"),
                    "execution_ref": "llm-task:r10-test",
                    "report_ref": "llm-terminal-report:r10-test",
                    "terminal_disposition": "failed",
                    "failure_summary": "worker failed",
                    "business_target_ref": None,
                    "finished_at_unix_ms": int(accepted.finished_at.timestamp() * 1000),
                },
                max_output_bytes=4096,
            ),
            responder,
        )
        assert submissions[1].duplicate is True
        assert submissions[1].run_id == submissions[0].run_id

        _wait_until(
            lambda: state.run_repository.get(submissions[0].run_id).state.status
            == HubRunStatus.COMPLETED
        )
        state.logical_work_threads.park_after_terminal_run(submissions[0].run_id)
        released = host_control.request_goal_completion_release_if_ready(owner.run_id)
        assert released.status == LogicalWorkThreadStatus.RELEASED
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)
        state.stop()
