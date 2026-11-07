from __future__ import annotations

import asyncio
import json
import threading
from datetime import timedelta

import pytest

from core.beichen_hub import HubRuntimeError, SameActorConfirmationPolicy
from core.beichen_hub.contracts import (
    AttachmentLocator, AttachmentReference, HubResponse, HubResponseKind,
    ResponseAttachmentItem, ResponseDeliveryStatus, ResponseTextItem,
    new_response_id, utc_now,
)
from core.beichen_hub.connectors import NapCatQQConnector, OneBotReverseWebSocketServer
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import InMemoryResponseOutboxRepository
from tests.beichen_hub.runtime_factories import message_event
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
        assert repository.inspect(response.response_id).prepared_delivery["speech_error"].endswith("broken voice model")
    asyncio.run(case())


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


def test_qq_recovery_segments_skip_tts_and_feedback_exception_never_requeues(tmp_path):
    async def case():
        repository = InMemoryResponseOutboxRepository()
        calls = []
        server = make_server(tmp_path, repository, lambda *args: calls.append(args),
                             automatic_speech_enabled=lambda response: False)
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
            raise RuntimeError("feedback admission unavailable")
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
