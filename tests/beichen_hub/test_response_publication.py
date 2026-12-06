from __future__ import annotations

import threading

import pytest

from core.beichen_hub import (
    BeichenHubRuntime,
    HubResponseKind,
    HubRuntimeConfig,
    HubRunStatus,
    ResponseDeliveryService,
    ResponseDeliveryStatus,
    ResponseTextItem,
    RunDirective,
    RunDirectiveKind,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.contracts import response_id_for_emission
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.errors import (
    HUB_RESPONSE_EMISSION_CONFLICT,
    HUB_RESPONSE_OUTBOX_WRITE_FAILED,
    HUB_XINGSHI_TRACE_WRITE_FAILED,
    HubRuntimeError,
)
from core.beichen_hub.run_repository import AdmissionAckKey
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder

from .runtime_factories import message_event


_SCOPE = "a" * 64
_EMISSION = "final:publication-test"
_TEXT = "Synthetic reply"


class _ReplyProcessor:
    def process(self, context):
        context.publish(
            HubResponseKind.FINAL,
            [ResponseTextItem(text=_TEXT)],
            emission_key=_EMISSION,
        )
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


def _state(path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(path)))
    state.run_repository.configure_admission_acknowledgements(
        lambda event: AdmissionAckKey(_SCOPE, event.event_id, "b" * 64)
    )
    return state


def _runtime(state, **kwargs):
    return BeichenHubRuntime(
        processor=_ReplyProcessor(),
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
        repository=state.run_repository,
        response_delivery=ResponseDeliveryService(state.response_outbox),
        **kwargs,
    )


def _publish(runtime, run_id, event, text=_TEXT):
    return runtime._publish_response(
        run_id, event, HubResponseKind.FINAL, [ResponseTextItem(text=text)], None, _EMISSION
    )


@pytest.mark.parametrize("fault", [
    "AFTER INSERT ON response_outbox",
    "AFTER UPDATE OF next_response_sequence ON runs",
])
def test_failed_response_write_leaves_sequence_available_after_reopen(tmp_path, fault):
    state = _state(tmp_path)
    state.start()
    try:
        event = message_event("publication:outbox-fault")
        created = state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        with state._database.transaction() as connection:
            connection.execute(f"""
                CREATE TEMP TRIGGER fail_response_write {fault}
                BEGIN SELECT RAISE(ABORT, 'injected response write failure'); END
            """)
        with pytest.raises(HubRuntimeError) as caught:
            _publish(_runtime(state), created.run_id, event)
        assert caught.value.code == HUB_RESPONSE_OUTBOX_WRITE_FAILED
        assert state.response_outbox.inspect_run(created.run_id) == ()
        next_before_retry = state.run_repository.get(created.run_id).next_response_sequence
    finally:
        state.stop()

    reopened = _state(tmp_path)
    reopened.start()
    try:
        runtime = _runtime(reopened)
        response = _publish(runtime, created.run_id, event)
        assert response is not None
        assert response.response_id == response_id_for_emission(created.run_id, _EMISSION)
        assert (next_before_retry, response.sequence) == (1, 1)
        assert _publish(runtime, created.run_id, event) == response
        with pytest.raises(HubRuntimeError) as conflict:
            _publish(runtime, created.run_id, event, text="Different content")
        assert conflict.value.code == HUB_RESPONSE_EMISSION_CONFLICT
        (inventory,) = reopened.run_repository.inspect_admission_inventory(scope_key=_SCOPE)
        assert inventory.record.next_response_sequence == 2
        assert [item.response for item in inventory.outputs] == [response]
    finally:
        reopened.stop()


def test_prepared_trace_write_failure_does_not_fail_run_or_duplicate_reply(tmp_path):
    state = _state(tmp_path / "state")
    evidence = RuntimeEvidenceService(
        config=XingshiConfig(data_directory=str(tmp_path / "trace")),
    )
    observed = []
    terminal = threading.Event()
    runtime = _runtime(
        state,
        components=(evidence, state),
        recorder=XingshiRecorder(evidence.trace_repository),
        process_observer=observed.append,
        terminal_run_observer=lambda _: terminal.set(),
    )
    runtime.start()
    try:
        with evidence.trace_database.transaction() as connection:
            connection.execute("""
                CREATE TEMP TRIGGER fail_prepared_trace BEFORE INSERT ON trace_records
                WHEN NEW.name = 'hub.response.prepared'
                BEGIN SELECT RAISE(ABORT, 'injected prepared trace failure'); END
            """)
        event = message_event("publication:trace-fault")
        submitted = runtime.submit_event(event)
        assert terminal.wait(5)
        response_id = response_id_for_emission(submitted.run_id, _EMISSION)
        committed = state.response_outbox.inspect(response_id)
        assert committed.status == ResponseDeliveryStatus.PENDING
        assert committed.response is not None
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED

        assert [item for item in observed if item.get("event") == "response.prepared_trace_failed"] == [
            {
                "component": "beichen.runtime",
                "event": "response.prepared_trace_failed",
                "run_id": submitted.run_id,
                "response_id": response_id,
                "exception_type": "HubRuntimeError",
                "error_code": HUB_XINGSHI_TRACE_WRITE_FAILED,
            }
        ]
        assert _publish(runtime, submitted.run_id, event) == committed.response
        assert state.response_outbox.inspect_run(submitted.run_id) == (committed,)
        assert state.run_repository.get(submitted.run_id).next_response_sequence == 2
    finally:
        runtime.stop()
