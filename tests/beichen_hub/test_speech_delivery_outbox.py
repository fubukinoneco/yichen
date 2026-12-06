from __future__ import annotations

import asyncio
import json
import threading
from datetime import timedelta
from types import SimpleNamespace

import pytest

from core.beichen_hub import BeichenApplication, HubRuntimeError, LLMCoreMaintenanceConfig, SameActorConfirmationPolicy
from core.beichen_hub.contracts import (
    AttachmentLocator, AttachmentReference, HubResponse, HubResponseKind, HubRunStatus,
    ResponseAttachmentItem, ResponseDeliveryStatus, ResponseTextItem,
    new_response_id, utc_now,
)
from core.beichen_hub.connectors import NapCatQQConnector, OneBotReverseWebSocketServer
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import InMemoryResponseOutboxRepository
from core.beichen_hub.speech_delivery import is_speech_delivery_feedback
from core.llm_core import ChatOutput, ErrorInfo, Operation, ReasoningOutputItem, TextOutputItem
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderError, ProviderResult
from tests.beichen_hub.runtime_factories import message_event
from tests.beichen_hub.test_application_phase1 import wait_until
from tests.beichen_hub.test_response_outbox import service_for
from tests.beichen_hub.test_onebot_server import _delivery, _empty_wav, _free_port, _speech_settings_store


@pytest.fixture(params=["memory", "sqlite"])
def outbox(request, tmp_path):
    service = service_for(tmp_path)
    service.start()
    paths = {}
    repository = (service.response_outbox if request.param == "sqlite" else
                  InMemoryResponseOutboxRepository(scheduling_key_for_run=paths.get))

    def response(key, path="same"):
        event = message_event(key, session_id=path)
        scheduling_key = scheduling_key_for_event(event)
        registration = service.run_repository.register_event(
            event, scheduling_key=scheduling_key,
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        paths[registration.run_id] = scheduling_key
        return HubResponse(run_id=registration.run_id, inbound_event_id=event.event_id,
                           sequence=1, kind=HubResponseKind.PROGRESS,
                           reply_target=event.reply_target, items=[ResponseTextItem(text=key)])
    try:
        yield repository, response, service
    finally:
        service.stop()


def test_same_path_cross_run_order_and_independent_path(outbox):
    repository, response, _ = outbox
    first, later, independent = response("A"), response("B"), response("D", "other")
    for item in (first, later, independent):
        repository.enqueue(item, emission_key=item.response_id)
    claimed = repository.claim(consumer_id="worker", lease_seconds=160, limit=4)
    assert [item.response.response_id for item in claimed] == [first.response_id, independent.response_id]
    assert repository.claim(consumer_id="other", lease_seconds=1, run_id=later.run_id) == ()
    repository.ack(first.response_id, consumer_id="worker", lease_id=claimed[0].lease_id)
    assert repository.claim(consumer_id="other", lease_seconds=1)[0].response == later


def test_per_run_sequence_is_not_replaced_by_insertion_order(outbox):
    repository, response, _ = outbox
    first = response("A")
    second = first.model_copy(update={"response_id": new_response_id(), "sequence": 2})
    repository.enqueue(second, emission_key="second")
    repository.enqueue(first, emission_key="first")
    assert repository.claim(consumer_id="worker", lease_seconds=1)[0].response == first


def test_preparation_owned_immutable_and_reclaimed_without_mutating_response(outbox):
    repository, response, service = outbox
    item = response("cache")
    repository.enqueue(item, emission_key="cache")
    leased = repository.claim(consumer_id="worker", lease_seconds=160)[0]
    preparation = {"attachments": [], "speech_error": "actual failure"}
    with pytest.raises(HubRuntimeError):
        repository.save_preparation(item.response_id, consumer_id="wrong", lease_id=leased.lease_id,
                                    prepared_delivery=preparation)
    result = repository.save_preparation(item.response_id, consumer_id="worker", lease_id=leased.lease_id,
                                        prepared_delivery=preparation)
    assert result.prepared_delivery == preparation
    with pytest.raises(HubRuntimeError):
        repository.save_preparation(item.response_id, consumer_id="worker", lease_id=leased.lease_id,
                                    prepared_delivery={"speech_error": "changed"})
    repository.nack(item.response_id, consumer_id="worker", lease_id=leased.lease_id, retryable=True)
    if repository is service.response_outbox:
        service.stop()
        service.start()
    replay = repository.claim(consumer_id="replay", lease_seconds=160)[0]
    assert replay.prepared_delivery == preparation
    assert replay.response == item
    ack = repository.ack(item.response_id, consumer_id="replay", lease_id=replay.lease_id)
    assert ack.prepared_delivery == preparation
    assert repository.list_delivered()[0].prepared_delivery == preparation


def test_speech_lease_survives_five_seconds_and_expired_owner_cannot_save(outbox, monkeypatch):
    repository, response, _ = outbox
    item = response("lease")
    repository.enqueue(item, emission_key="lease")
    now = utc_now()
    monkeypatch.setattr("core.beichen_hub.delivery.utc_now", lambda: now)
    monkeypatch.setattr("core.beichen_hub.state_store.response_outbox.utc_now", lambda: now)
    leased = repository.claim(consumer_id="worker", lease_seconds=160)[0]
    now += timedelta(seconds=6)
    assert repository.claim(consumer_id="competitor", lease_seconds=160) == ()
    preparation = {"attachments": [], "speech_error": "failure"}
    repository.save_preparation(item.response_id, consumer_id="worker", lease_id=leased.lease_id,
                                prepared_delivery=preparation)
    now += timedelta(seconds=155)
    with pytest.raises(HubRuntimeError):
        repository.save_preparation(item.response_id, consumer_id="worker", lease_id=leased.lease_id,
                                    prepared_delivery=preparation)
    replay = repository.claim(consumer_id="competitor", lease_seconds=160)[0]
    assert replay.prepared_delivery == preparation


def make_server(tmp_path, repository, synthesize, **kwargs):
    return OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(),
        settings_store=_speech_settings_store(tmp_path, port=_free_port()),
        claim_responses=repository.claim, ack_response=repository.ack,
        nack_response=repository.nack, save_response_preparation=repository.save_preparation,
        mark_response_publication_started=repository.mark_publication_started,
        mark_response_publication_uncertain=repository.mark_publication_uncertain,
        synthesize_text=synthesize, poll_interval_seconds=.01, **kwargs,
    )


class ReceiptSocket:
    def __init__(self, server, reject_at=None):
        self.server, self.reject_at = server, reject_at
        self.payloads = []

    async def send(self, raw):
        payload = json.loads(raw)
        self.payloads.append(payload)
        success = len(self.payloads) != self.reject_at
        self.server._pending_echo[payload["echo"]].set_result({
            "status": "ok" if success else "failed", "retcode": 0 if success else 1,
            "data": {"message_id": len(self.payloads)},
        })


@pytest.mark.parametrize("kind", [HubResponseKind.PROGRESS, HubResponseKind.FINAL])
def test_qq_each_segment_cached_across_consumer_restart(tmp_path, kind):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        response = _delivery().response.model_copy(update={"kind": kind})
        repository.enqueue(response, emission_key="segment")
        wav = tmp_path / "speech.wav"
        wav.write_bytes(_empty_wav())
        calls = []
        def synthesize(*args):
            calls.append(args[0])
            return str(wav)
        first = make_server(tmp_path, repository, synthesize)
        delivery = repository.claim(consumer_id=first._consumer_id, lease_seconds=first._lease_seconds)[0]
        action = first._connector.bridge.response_to_output_action(response)
        await first._with_speech_output(action, response.response_id, delivery=delivery)
        repository.nack(response.response_id, consumer_id=first._consumer_id, lease_id=delivery.lease_id, retryable=True)
        first._cleanup_all_speech_outputs()
        second = make_server(tmp_path, repository, synthesize)
        second._loop = asyncio.get_running_loop()
        replay = repository.claim(consumer_id=second._consumer_id, lease_seconds=second._lease_seconds)[0]
        socket = ReceiptSocket(second)
        await second._deliver_response(socket, replay)
        assert calls == ["hello qq"]
        assert len(socket.payloads) == 2
        assert repository.inspect(response.response_id).status == ResponseDeliveryStatus.DELIVERED
        assert wav.exists()
        assert second._lease_seconds >= second._speech_timeout_seconds + second._delivery_send_budget
    asyncio.run(case())


def test_qq_cold_speech_waits_once_without_losing_the_delivery_lease(tmp_path, monkeypatch):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        response = _delivery().response
        repository.enqueue(response, emission_key="cold-voice")
        wav = tmp_path / "speech.wav"
        wav.write_bytes(_empty_wav())
        now = utc_now()
        monkeypatch.setattr("core.beichen_hub.delivery.utc_now", lambda: now)
        calls, waits = [], []

        def synthesize(text, *_args):
            calls.append(text)
            return str(wav)

        server = make_server(tmp_path, repository, synthesize,
                             synthesis_delivery_timeout=lambda default, snapshot: 190)
        server._loop = asyncio.get_running_loop()
        lease, = repository.claim(consumer_id=server._consumer_id, lease_seconds=server._response_lease_seconds)
        assert server._lease_seconds == 160 and server._response_lease_seconds == 260

        async def slow_call(function, *args, timeout, **kwargs):
            nonlocal now
            waits.append(timeout)
            now += timedelta(seconds=165)
            if timeout < 165:
                raise TimeoutError
            assert repository.claim(consumer_id="competitor", lease_seconds=1) == ()
            return function(*args, **kwargs)

        monkeypatch.setattr(server._tts_call, "call_async", slow_call)
        socket = ReceiptSocket(server)
        await server._deliver_response(socket, lease)
        assert waits == [190] and calls == ["hello qq"]
        assert len(socket.payloads) == 2
        saved = repository.inspect(response.response_id)
        assert saved.status == ResponseDeliveryStatus.DELIVERED and saved.prepared_delivery["speech_error"] is None

    asyncio.run(case())


@pytest.mark.parametrize("reject", [False, True])
def test_qq_failure_feedback_only_after_confirmed_text_ack(tmp_path, reject):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        response = _delivery().response
        repository.enqueue(response, emission_key="fallback")
        calls, feedback = [], []
        def synthesize(*args):
            calls.append(args[0])
            raise ValueError("broken voice model")
        def report(original, error):
            assert repository.inspect(original.response_id).status == ResponseDeliveryStatus.DELIVERED
            feedback.append(error)
        server = make_server(tmp_path, repository, synthesize, speech_failure_feedback=report)
        server._loop = asyncio.get_running_loop()
        delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=server._lease_seconds)[0]
        socket = ReceiptSocket(server, reject_at=1 if reject else None)
        await server._deliver_response(socket, delivery)
        assert calls == ["hello qq"]
        assert len(socket.payloads) == 1
        assert bool(feedback) is not reject
        assert repository.inspect(response.response_id).prepared_delivery["speech_error"] == "speech.inference_failed"
        assert feedback == ([] if reject else ["speech.inference_failed"])
    asyncio.run(case())


def test_qq_reasoning_feedback_completes_without_an_inbound_experience(tmp_path, config_dir, monkeypatch):
    answers = iter(("Original reply", "Speech repair note"))
    synthesis_calls, feedback_runs = [], []
    create_adapter = LLMManager._create_adapter

    def execute(request, progress=None, resume_state=None):
        if request.operation == Operation.TEXT_TO_SPEECH:
            synthesis_calls.append(request.input.text)
            raise ProviderError(ErrorInfo(code="SOVITS-INFERENCE", module="LOCAL_SOVITS",
                                          message="PRIVATE-synthetic-inference-failure", retryable=False))
        return ProviderResult(data=ChatOutput(items=[
            ReasoningOutputItem(text="Synthetic provider reasoning"),
            TextOutputItem(text=next(answers)),
        ], finish_reason="stop").to_event_data())

    def create_reasoning_adapter(manager, channel):
        adapter = create_adapter(manager, channel)
        if channel.adapter == "test_placeholder":
            adapter.execute = execute
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", create_reasoning_adapter)
    app = BeichenApplication(
        project_root=tmp_path, core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    app.start()
    try:
        app.model_role_settings.update({"roles": {
            "primary_chat": {"enabled": True, "channel_id": "local_a", "model_id": "local_all"},
            "tts": {"enabled": True, "channel_id": "local_a", "model_id": "vits_aishell3_zh_int8"},
        }})
        connector = app.napcat_connector
        event = connector.bridge.to_inbound_event(connector.information_from_onebot_event({
            "post_type": "message", "message_type": "private", "self_id": 10001,
            "user_id": 10002, "message_id": 1, "message": "hello",
        }))
        original = app.runtime.submit_event(event)

        def terminal(run_id):
            return app.runtime.get_run(run_id).status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED}

        wait_until(lambda: terminal(original.run_id))
        original_state = app.runtime.get_run(original.run_id)
        assert original_state.status == HubRunStatus.COMPLETED, original_state.failure_code

        def feedback(response, error):
            assert app.runtime.inspect_response(response.response_id).status == ResponseDeliveryStatus.DELIVERED
            submission = app.onebot_server._speech_failure_feedback(response, error)
            feedback_runs.append(submission.run_id)
            return submission

        async def deliver():
            server = make_server(tmp_path, app.response_delivery, app.onebot_server._synthesize_text,
                                 speech_failure_feedback=feedback, recorder=app.xingshi_graph.recorder)
            server._loop = asyncio.get_running_loop()
            socket = ReceiptSocket(server)

            async def deliver_run(run_id):
                delivery, = app.runtime.claim_responses(
                    adapter=event.reply_target.adapter, instance_id=event.reply_target.instance_id,
                    consumer_id=server._consumer_id, run_id=run_id, lease_seconds=server._lease_seconds,
                )
                await server._deliver_response(socket, delivery)
                return delivery.response

            reply = await deliver_run(original.run_id)
            feedback_run_id, = feedback_runs
            wait_until(lambda: terminal(feedback_run_id))
            feedback_state = app.runtime.get_run(feedback_run_id)
            assert feedback_state.status == HubRunStatus.COMPLETED, feedback_state.failure_code
            feedback_event = app.runtime.get_run_record(feedback_run_id).root_event
            assert is_speech_delivery_feedback(feedback_event)
            assert feedback_event.payload.data["response_id"] == reply.response_id
            assert app.information_control._repository.query(event_id=feedback_event.event_id) is None
            feedback_response = await deliver_run(feedback_run_id)
            assert feedback_response.metadata["automatic_speech_disabled"] is True
            duplicate = app.onebot_server._speech_failure_feedback(reply, "SOVITS-INFERENCE")
            assert duplicate.duplicate and duplicate.run_id == feedback_run_id
            assert app.onebot_server._speech_failure_feedback(feedback_response, "speech.inference_failed") is None
            assert synthesis_calls == ["Original reply"]
            assert [p["params"]["message"][0]["data"]["text"] for p in socket.payloads] == [
                "Original reply", "Speech repair note",
            ]
            assert feedback_runs == [feedback_run_id]
            assert app.runtime.inspect_response(reply.response_id).status == ResponseDeliveryStatus.DELIVERED
            records = app.runtime_evidence.system_event_page(limit=100)["records"]
            diagnostic, = (row["detail"] for row in records if row["name"] == "onebot.speech.synthesis_failed")
            assert diagnostic["run_id"] == original.run_id and diagnostic["response_id"] == reply.response_id
            assert diagnostic["error_code"] == "SOVITS-INFERENCE" and diagnostic["stage"] == "speech_provider_terminal"
            assert diagnostic["elapsed_ms"] >= diagnostic["queue_ms"] >= 0
            assert diagnostic["text_chars"] == len("Original reply")
            llm_failure, = (row["detail"] for row in records if row["name"] == "llm.task.failed")
            assert all(llm_failure[key] == diagnostic[key] for key in ("request_id", "task_id", "trace_id"))
            joined, = (row["detail"] for row in records if row["name"] == "speech.feedback_submitted")
            assert joined["run_id"] == feedback_run_id and joined["response_id"] == reply.response_id
            assert "PRIVATE-synthetic-inference-failure" not in json.dumps(records)

        asyncio.run(deliver())
    finally:
        app.stop()


def test_qq_partial_delivery_never_requeues(tmp_path):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        response = _delivery().response
        repository.enqueue(response, emission_key="partial")
        wav = tmp_path / "speech.wav"
        wav.write_bytes(_empty_wav())
        feedback = []
        server = make_server(tmp_path, repository, lambda *args: str(wav),
                             speech_failure_feedback=lambda *args: feedback.append(args))
        server._loop = asyncio.get_running_loop()
        delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=server._lease_seconds)[0]
        await server._deliver_response(ReceiptSocket(server, reject_at=2), delivery)
        assert repository.inspect(response.response_id).status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
        assert repository.claim(consumer_id="retry", lease_seconds=1) == ()
        assert feedback == []
    asyncio.run(case())


def test_qq_slow_speech_does_not_block_other_path_and_cancel_suppresses_send(tmp_path):
    async def case():
        paths = {}
        repository = InMemoryResponseOutboxRepository(scheduling_key_for_run=paths.get)
        slow, other = _delivery().response, _delivery().response
        paths.update({slow.run_id: "slow", other.run_id: "other"})
        other = other.model_copy(update={"metadata": {"automatic_speech_disabled": True}})
        for response in (slow, other):
            repository.enqueue(response, emission_key=response.response_id)
        started, release = threading.Event(), threading.Event()
        cancelled = set()
        wav = tmp_path / "speech.wav"
        wav.write_bytes(_empty_wav())
        def synthesize(*args):
            started.set()
            assert release.wait(3)
            return str(wav)
        server = make_server(tmp_path, repository, synthesize,
                             is_response_cancelled=lambda response: response.response_id in cancelled)
        server._loop = asyncio.get_running_loop()
        socket = ReceiptSocket(server)
        task = asyncio.create_task(server._send_pending_loop(socket))
        try:
            deadline = asyncio.get_running_loop().time() + 2
            while (
                repository.inspect(other.response_id).status != ResponseDeliveryStatus.DELIVERED
                or not started.is_set()
            ):
                assert asyncio.get_running_loop().time() < deadline
                await asyncio.sleep(.01)
            assert started.is_set()
            assert not release.is_set()
            cancelled.add(slow.response_id)
            release.set()
            while repository.inspect(slow.response_id).status == ResponseDeliveryStatus.LEASED:
                assert asyncio.get_running_loop().time() < deadline
                await asyncio.sleep(.01)
            assert repository.inspect(slow.response_id).status == ResponseDeliveryStatus.DEAD_LETTER
            assert len(socket.payloads) == 1
        finally:
            release.set()
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
    asyncio.run(case())


def test_qq_native_audio_bypasses_synthesis(tmp_path):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        wav = tmp_path / "native.wav"
        wav.write_bytes(_empty_wav())
        response = _delivery().response
        response = response.model_copy(update={"items": [*response.items, ResponseAttachmentItem(
            attachment=AttachmentReference(media_type="audio", filename=wav.name,
                locators=[AttachmentLocator(kind="local_path", value=str(wav))]),
        )]})
        calls = []
        server = make_server(tmp_path, repository, lambda *args: calls.append(args))
        action = server._connector.bridge.response_to_output_action(response)
        assert await server._with_speech_output(action, response.response_id) == action
        assert calls == []
    asyncio.run(case())


@pytest.mark.parametrize("feedback_exception", [RuntimeError, TimeoutError])
def test_qq_recovery_segments_skip_tts_and_feedback_exception_never_requeues(tmp_path, feedback_exception):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        calls, observed = [], []
        recorder = SimpleNamespace(
            record_process_event=observed.append,
            record_error=lambda **record: observed.append({"event": record["name"], **record["payload"]}),
        )
        server = make_server(tmp_path, repository, lambda *args: calls.append(args),
                             automatic_speech_enabled=lambda response: False, recorder=recorder)
        server._loop = asyncio.get_running_loop()
        socket = ReceiptSocket(server)
        for kind in (HubResponseKind.PROGRESS, HubResponseKind.FINAL):
            response = _delivery().response.model_copy(update={"kind": kind})
            repository.enqueue(response, emission_key="recovery")
            delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=160)[0]
            await server._deliver_response(socket, delivery)
            assert repository.inspect(response.response_id).status == ResponseDeliveryStatus.DELIVERED
        assert calls == []
        assert len(socket.payloads) == 2

        def fail_synthesis(*args):
            raise ValueError("model missing")
        def fail_feedback(*args):
            raise feedback_exception("PRIVATE-feedback-exception")
        server._automatic_speech_enabled = None
        server._synthesize_text = fail_synthesis
        server._speech_failure_feedback = fail_feedback
        response = _delivery().response
        repository.enqueue(response, emission_key="feedback-failure")
        delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=160)[0]
        await server._deliver_response(socket, delivery)
        assert repository.inspect(response.response_id).status == ResponseDeliveryStatus.DELIVERED
        assert repository.claim(consumer_id="retry", lease_seconds=1) == ()
        assert server._speech_output_errors == {}
        assert server._delivered_responses == 3
        assert [item["event"] for item in observed if item.get("response_id") == response.response_id] == [
            "onebot.speech.synthesis_failed", "onebot.response.sending",
            "onebot.response.delivered", "speech.feedback_failed",
        ]
        assert observed[-1]["exception_type"] == feedback_exception.__name__
        assert observed[-1]["stage"] == "speech_feedback_submit"
        assert "PRIVATE-feedback-exception" not in json.dumps(observed)
    asyncio.run(case())


def test_qq_failed_preparation_replay_does_not_call_synthesis_again(tmp_path):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        response = _delivery().response
        repository.enqueue(response, emission_key="failure-replay")
        calls = []
        def synthesize(*args):
            calls.append(args)
            raise ValueError("invalid voice")
        server = make_server(tmp_path, repository, synthesize)
        action = server._connector.bridge.response_to_output_action(response)
        for index in range(2):
            delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=160)[0]
            assert await server._with_speech_output(action, response.response_id, delivery=delivery) == action
            repository.nack(response.response_id, consumer_id=server._consumer_id,
                            lease_id=delivery.lease_id, retryable=True)
            server = make_server(tmp_path, repository, synthesize)
        assert len(calls) == 1
    asyncio.run(case())


def test_qq_legacy_preparation_reuses_only_known_code_for_feedback(tmp_path):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        response = _delivery().response
        repository.enqueue(response, emission_key="legacy-error")
        feedback = []
        server = make_server(tmp_path, repository, lambda *_: pytest.fail("must reuse preparation"),
                             speech_failure_feedback=lambda _, error: feedback.append(error))
        server._loop = asyncio.get_running_loop()
        delivery, = repository.claim(consumer_id=server._consumer_id, lease_seconds=160)
        legacy = {"attachments": [], "speech_error": "SOVITS-INFERENCE: PRIVATE-OLD-VOICE-PATH"}
        repository.save_preparation(response.response_id, consumer_id=server._consumer_id,
                                    lease_id=delivery.lease_id, prepared_delivery=legacy)
        await server._deliver_response(ReceiptSocket(server), delivery.model_copy(update={"prepared_delivery": legacy}))
        assert feedback == ["SOVITS-INFERENCE"]
        assert repository.inspect(response.response_id).prepared_delivery == legacy
    asyncio.run(case())
