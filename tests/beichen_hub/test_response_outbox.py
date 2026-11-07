from __future__ import annotations

import sqlite3
import time
import zlib

import pytest

from core.beichen_hub import (
    HubResponse,
    HubResponseKind,
    HubRuntimeError,
    ResponseDeliveryStatus,
    ResponseTextItem,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.contracts import response_id_for_emission
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.errors import HUB_STATE_DATABASE_FAILED
from core.beichen_hub.delivery import (
    InMemoryResponseOutboxRepository,
    ResponseDeliveryService,
)
from core.beichen_hub.state_store.schema import (
    RUNTIME_STATE_SCHEMA,
    RUNTIME_STATE_SCHEMA_VERSION,
)

from .runtime_factories import message_event


def service_for(tmp_path) -> RuntimeStateService:
    return RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path)))


def response_for(service, key: str, sequence: int, text: str):
    event = message_event(f"outbox:{key}")
    result = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    emission_key = f"final:{key}"
    return (
        HubResponse(
            response_id=response_id_for_emission(
                result.run_id,
                emission_key,
            ),
            run_id=result.run_id,
            inbound_event_id=event.event_id,
            sequence=sequence,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text=text)],
        ),
        emission_key,
    )


@pytest.mark.parametrize("codec_name", ["json", "json+zlib"])
@pytest.mark.parametrize("damage", ["same_length_text", "declared_length"])
def test_outbox_claim_rejects_corrupted_stored_response_before_lease(
    tmp_path, codec_name: str, damage: str,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        response, emission_key = response_for(service, "integrity", 1, "hello")
        service.response_outbox.enqueue(response, emission_key=emission_key)
        row = service._database.read_one("SELECT * FROM response_outbox WHERE response_id=?",
                                         (response.response_id,))
        raw = zlib.decompress(row["payload"]) if row["payload_codec"] == "json+zlib" else bytes(row["payload"])
        if damage == "same_length_text":
            changed = raw.replace(b'"text":"hello"', b'"text":"jello"', 1)
            assert changed != raw and len(changed) == len(raw)
        else:
            changed = raw
        payload = zlib.compress(changed) if codec_name == "json+zlib" else changed
        with service._database.transaction() as connection:
            connection.execute("UPDATE response_outbox SET payload_codec=?,payload=?,payload_bytes=? WHERE response_id=?",
                (codec_name, payload, len(raw) + (damage == "declared_length"), response.response_id))

        with pytest.raises(HubRuntimeError) as captured:
            service.response_outbox.claim(consumer_id="integrity-consumer", lease_seconds=30)

        assert captured.value.code == HUB_STATE_DATABASE_FAILED
        assert isinstance(captured.value.__cause__, ValueError)
        after = service._database.read_one("SELECT status,attempt_count,lease_id FROM response_outbox WHERE response_id=?",
                                          (response.response_id,))
        assert tuple(after) == ("pending", 0, None)
    finally:
        service.stop()


def test_outbox_claim_ack_nack_and_lease_redelivery(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        response, emission_key = response_for(
            service,
            "delivery",
            1,
            "hello",
        )
        service.response_outbox.enqueue(
            response,
            emission_key=emission_key,
        )
        assert not service.response_outbox.claim(
            adapter="other",
            instance_id="instance-1",
            consumer_id="wrong",
            lease_seconds=1,
        )
        first = service.response_outbox.claim(
            adapter="test",
            instance_id="instance-1",
            consumer_id="consumer-1",
            lease_seconds=0.01,
        )[0]
        time.sleep(0.02)
        second = service.response_outbox.claim(
            adapter="test",
            instance_id="instance-1",
            consumer_id="consumer-2",
            lease_seconds=1,
        )[0]
        assert second.response.response_id == first.response.response_id
        assert second.attempt_count == 2
        retried = service.response_outbox.nack(
            second.response.response_id,
            consumer_id=second.consumer_id,
            lease_id=second.lease_id,
            retryable=True,
        )
        assert retried.status == ResponseDeliveryStatus.PENDING
        assert retried.terminal_at is None
        assert service.response_outbox.inspect(response.response_id).terminal_at is None
        third = service.response_outbox.claim(
            adapter="test",
            instance_id="instance-1",
            consumer_id="consumer-3",
            lease_seconds=1,
        )[0]
        delivered = service.response_outbox.ack(
            third.response.response_id,
            consumer_id=third.consumer_id,
            lease_id=third.lease_id,
        )
        assert delivered.status == ResponseDeliveryStatus.DELIVERED
        assert delivered.sent_at is not None
        assert delivered.terminal_at == delivered.sent_at
        assert (
            service.response_outbox.inspect(response.response_id).terminal_at
            == delivered.terminal_at
        )
        assert (
            service.response_outbox.list_delivered(limit=1)[0].terminal_at
            == delivered.terminal_at
        )
        assert service.response_outbox.health()["delivered"] == 1
    finally:
        service.stop()


def test_in_memory_outbox_keeps_terminal_at_on_inspect_and_list(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        response, emission_key = response_for(service, "memory-terminal", 1, "hello")
        repository = InMemoryResponseOutboxRepository()
        repository.enqueue(response, emission_key=emission_key)

        leased = repository.claim(
            consumer_id="memory-consumer",
            lease_seconds=1,
        )[0]
        retry = repository.nack(
            response.response_id,
            consumer_id=leased.consumer_id,
            lease_id=leased.lease_id,
            retryable=True,
        )
        assert retry.terminal_at is None
        assert repository.inspect(response.response_id).terminal_at is None

        redelivered = repository.claim(
            consumer_id="memory-consumer-2",
            lease_seconds=1,
        )[0]
        dead_letter = repository.nack(
            response.response_id,
            consumer_id=redelivered.consumer_id,
            lease_id=redelivered.lease_id,
            retryable=False,
            error_code="adapter.send_failed",
        )
        assert dead_letter.sent_at is None
        assert dead_letter.terminal_at is not None
        assert repository.inspect(response.response_id).terminal_at == (
            dead_letter.terminal_at
        )
        assert repository.inspect_run(response.run_id)[0].terminal_at == (
            dead_letter.terminal_at
        )
        assert repository.list_terminal(limit=1)[0].terminal_at == (
            dead_letter.terminal_at
        )
    finally:
        service.stop()


def test_unpublished_expired_leases_are_reclaimable_in_each_repository(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        repositories = (
            ("sqlite", service.response_outbox),
            ("memory", InMemoryResponseOutboxRepository()),
        )
        for name, repository in repositories:
            response, emission_key = response_for(
                service,
                f"unpublished-expiry-{name}",
                1,
                "hello",
            )
            repository.enqueue(response, emission_key=emission_key)
            first = repository.claim(
                consumer_id=f"{name}-first",
                lease_seconds=0.01,
            )[0]
            time.sleep(0.02)
            second = repository.claim(
                consumer_id=f"{name}-second",
                lease_seconds=1,
            )[0]
            assert second.response.response_id == first.response.response_id
            assert second.attempt_count == 2
    finally:
        service.stop()


def test_publication_started_expiry_never_requeues_in_each_repository(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        repositories = (
            ("sqlite", service.response_outbox),
            ("memory", InMemoryResponseOutboxRepository()),
        )
        for name, repository in repositories:
            response, emission_key = response_for(
                service,
                f"publication-expiry-{name}",
                1,
                "hello",
            )
            repository.enqueue(response, emission_key=emission_key)
            leased = repository.claim(
                consumer_id=f"{name}-consumer",
                lease_seconds=0.01,
            )[0]
            started = repository.mark_publication_started(
                response.response_id,
                consumer_id=leased.consumer_id,
                lease_id=leased.lease_id,
            )
            assert started.status == ResponseDeliveryStatus.LEASED

            time.sleep(0.02)
            assert not repository.claim(
                consumer_id=f"{name}-replacement",
                lease_seconds=1,
            )
            result = repository.inspect(response.response_id)
            assert result.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
            assert (
                result.error_code == "response_lease_expired_after_publication_started"
            )
            assert result.terminal_at is not None
            assert (
                repository.list_terminal(limit=1)[0].response_id == response.response_id
            )
    finally:
        service.stop()


def test_publication_started_retry_is_uncertain_but_known_failure_dead_letters(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        repository = InMemoryResponseOutboxRepository()
        delivery = ResponseDeliveryService(repository)
        observed = []
        delivery.bind_result_observer(observed.append)
        response, emission_key = response_for(service, "publication-result", 1, "hello")
        delivery.publish(response, emission_key=emission_key)
        leased = delivery.claim_any(consumer_id="consumer", lease_seconds=1)
        assert leased is not None
        delivery.mark_publication_started(
            response.response_id,
            consumer_id=leased.consumer_id,
            lease_id=leased.lease_id,
        )

        uncertain = delivery.nack(
            response.response_id,
            consumer_id=leased.consumer_id,
            lease_id=leased.lease_id,
            retryable=True,
            error_code="transport_exception",
        )
        assert uncertain.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
        assert uncertain.terminal_at is not None
        assert observed == [uncertain]
        assert delivery.claim_any(consumer_id="replacement") is None

        delivered_response, delivered_key = response_for(
            service,
            "publication-ack",
            1,
            "hello",
        )
        delivery.publish(delivered_response, emission_key=delivered_key)
        delivered_lease = delivery.claim_any(consumer_id="consumer", lease_seconds=1)
        assert delivered_lease is not None
        delivery.mark_publication_started(
            delivered_response.response_id,
            consumer_id=delivered_lease.consumer_id,
            lease_id=delivered_lease.lease_id,
        )
        delivered = delivery.ack(
            delivered_response.response_id,
            consumer_id=delivered_lease.consumer_id,
            lease_id=delivered_lease.lease_id,
        )
        assert delivered.status == ResponseDeliveryStatus.DELIVERED
        assert delivered.sent_at is not None

        known_response, known_key = response_for(
            service,
            "publication-known-failure",
            1,
            "hello",
        )
        delivery.publish(known_response, emission_key=known_key)
        known_lease = delivery.claim_any(consumer_id="consumer", lease_seconds=1)
        assert known_lease is not None
        delivery.mark_publication_started(
            known_response.response_id,
            consumer_id=known_lease.consumer_id,
            lease_id=known_lease.lease_id,
        )
        dead_letter = delivery.nack(
            known_response.response_id,
            consumer_id=known_lease.consumer_id,
            lease_id=known_lease.lease_id,
            retryable=False,
            error_code="onebot_explicit_failure",
        )
        assert dead_letter.status == ResponseDeliveryStatus.DEAD_LETTER
    finally:
        service.stop()


def test_terminal_reconciliation_iterator_crosses_the_default_page_boundary() -> None:
    repository = InMemoryResponseOutboxRepository()
    delivery = ResponseDeliveryService(repository)
    template_event = message_event("outbox:terminal-pagination")
    expected_ids: set[str] = set()
    for index in range(1_001):
        run_id = f"run_{index:032x}"
        emission_key = f"terminal-page:{index:04d}"
        response = HubResponse(
            response_id=response_id_for_emission(run_id, emission_key),
            run_id=run_id,
            inbound_event_id=template_event.event_id,
            sequence=1,
            kind=HubResponseKind.FINAL,
            reply_target=template_event.reply_target,
            items=[ResponseTextItem(text=f"terminal {index}")],
        )
        expected_ids.add(response.response_id)
        repository.enqueue(response, emission_key=emission_key)

    leased = repository.claim(
        consumer_id="terminal-pagination",
        lease_seconds=60,
        limit=1_001,
    )
    assert len(leased) == 1_001
    for item in leased:
        repository.ack(
            item.response.response_id,
            consumer_id=item.consumer_id,
            lease_id=item.lease_id,
        )

    reconciled = tuple(delivery.iter_terminal(batch_size=127))
    assert len(reconciled) == 1_001
    assert {item.response_id for item in reconciled} == expected_ids


def test_sqlite_terminal_cursor_returns_each_terminal_result_once(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        for index in range(3):
            response, emission_key = response_for(
                service,
                f"sqlite-terminal-cursor-{index}",
                1,
                f"terminal {index}",
            )
            service.response_outbox.enqueue(response, emission_key=emission_key)
        for _ in range(3):
            item = service.response_outbox.claim(
                consumer_id="sqlite-terminal-cursor",
                lease_seconds=60,
                limit=1,
            )[0]
            service.response_outbox.ack(
                item.response.response_id,
                consumer_id=item.consumer_id,
                lease_id=item.lease_id,
            )

        first = service.response_outbox.list_terminal(limit=2)
        assert len(first) == 2
        cursor = first[-1]
        assert cursor.terminal_at is not None
        second = service.response_outbox.list_terminal(
            limit=2,
            before_terminal_at=cursor.terminal_at,
            before_response_id=cursor.response_id,
        )
        assert len(second) == 1
        assert len({item.response_id for item in (*first, *second)}) == 3
    finally:
        service.stop()


def test_outbox_preserves_run_sequence_and_rejects_emission_conflict(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        first, first_key = response_for(service, "order", 1, "first")
        second = first.model_copy(
            update={
                "response_id": response_id_for_emission(
                    first.run_id,
                    "second",
                ),
                "sequence": 2,
                "items": [ResponseTextItem(text="second")],
            }
        )
        service.response_outbox.enqueue(first, emission_key=first_key)
        service.response_outbox.enqueue(second, emission_key="second")
        claimed = service.response_outbox.claim(
            adapter="test",
            instance_id="instance-1",
            consumer_id="consumer",
            lease_seconds=1,
            limit=10,
        )
        assert [item.response.sequence for item in claimed] == [1]
        service.response_outbox.ack(
            claimed[0].response.response_id,
            consumer_id=claimed[0].consumer_id,
            lease_id=claimed[0].lease_id,
        )
        assert (
            service.response_outbox.claim(
                adapter="test",
                instance_id="instance-1",
                consumer_id="consumer",
                lease_seconds=1,
                limit=10,
            )[0].response.sequence
            == 2
        )

        conflict = first.model_copy(
            update={"items": [ResponseTextItem(text="changed")]}
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.response_outbox.enqueue(
                conflict,
                emission_key=first_key,
            )
        assert captured.value.code == "HUB-RESPONSE-EMISSION-CONFLICT"
    finally:
        service.stop()


def test_runtime_state_previous_schema_migrates_response_publication_marker(
    tmp_path,
) -> None:
    path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(path)
    previous_schema = RUNTIME_STATE_SCHEMA.replace(
        "    pinned_refs INTEGER NOT NULL DEFAULT 0,\n"
        "    invocation_target_json TEXT,\n"
        "    invocation_target_sha256 TEXT\n",
        "    pinned_refs INTEGER NOT NULL DEFAULT 0\n",
        1,
    )
    for line in (
        "    invocation_projection_json TEXT,\n",
        "    invocation_projection_sha256 TEXT,\n",
    ):
        previous_schema = previous_schema.replace(line, "", 1)
    connection.executescript(previous_schema)
    connection.execute("ALTER TABLE response_outbox DROP COLUMN prepared_delivery")
    connection.execute("ALTER TABLE agent_tasks DROP COLUMN feedback_prompt")
    connection.execute("ALTER TABLE agent_tasks DROP COLUMN related_to_hint")
    connection.execute("DROP INDEX idx_agent_tasks_post_ack_release")
    connection.execute(
        "INSERT INTO schema_meta(key, value) VALUES('schema_version', ?)",
        ("22",),
    )
    connection.commit()
    connection.close()

    service = service_for(tmp_path)
    service.start()
    try:
        connection = sqlite3.connect(path)
        version = connection.execute(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'"
        ).fetchone()[0]
        table = connection.execute(
            """
            SELECT name FROM sqlite_master
            WHERE type = 'table' AND name = 'response_outbox'
            """
        ).fetchone()
        columns = {
            row[1] for row in connection.execute("PRAGMA table_info(outbound_intents)")
        }
        response_outbox_columns = {
            row[1] for row in connection.execute("PRAGMA table_info(response_outbox)")
        }
        connection.close()
        assert version == str(RUNTIME_STATE_SCHEMA_VERSION)
        assert table == ("response_outbox",)
        assert {
            "lease_id",
            "lease_consumer_id",
            "lease_expires_at",
            "origin_run_id",
        } <= columns
        assert "publication_started_at" in response_outbox_columns
        assert "output_modality" in response_outbox_columns
    finally:
        service.stop()


@pytest.mark.parametrize("memory", [False, True])
def test_framework_checkpoint_requires_a_whole_confirmed_batch_and_matching_lease(tmp_path, memory):
    service = service_for(tmp_path)
    service.start()
    try:
        response, emission_key = response_for(service, "framework-multipart", 1, "x" * 16_000)
        response = response.model_copy(update={"reply_target": response.reply_target.model_copy(update={"adapter": "yichen_framework"})})
        repository = InMemoryResponseOutboxRepository() if memory else service.response_outbox
        repository.enqueue(response, emission_key=emission_key)
        delivery = repository.claim(consumer_id="framework-consumer", lease_seconds=30)[0]
        kwargs = {"consumer_id": delivery.consumer_id, "lease_id": delivery.lease_id}
        repository.save_preparation(response.response_id, **kwargs,
            prepared_delivery={"framework_next_ordinal": 0, "framework_segment_count": 4, "framework_batch_size": 2})
        repository.mark_publication_started(response.response_id, **kwargs)
        with pytest.raises(ValueError, match="framework.delivery_checkpoint_invalid"):
            repository.checkpoint_framework_publication(response.response_id, **kwargs, next_ordinal=1, segment_count=4)
        with pytest.raises(HubRuntimeError):
            repository.checkpoint_framework_publication(response.response_id, consumer_id=delivery.consumer_id,
                lease_id="stale", next_ordinal=2, segment_count=4)
        assert repository.inspect(response.response_id).status == ResponseDeliveryStatus.LEASED
        checkpoint = repository.checkpoint_framework_publication(response.response_id, **kwargs, next_ordinal=2, segment_count=4)
        assert checkpoint.status == ResponseDeliveryStatus.PENDING
        next_delivery = repository.claim(consumer_id="framework-consumer", lease_seconds=30)[0]
        assert next_delivery.prepared_delivery == {"framework_next_ordinal": 2, "framework_segment_count": 4, "framework_batch_size": 2}
        with pytest.raises(HubRuntimeError):
            repository.ack(response.response_id, **kwargs)
        repository.mark_publication_started(response.response_id, consumer_id=next_delivery.consumer_id,
                                            lease_id=next_delivery.lease_id)
        uncertain = repository.nack(response.response_id, consumer_id=next_delivery.consumer_id,
            lease_id=next_delivery.lease_id, retryable=True)
        assert uncertain.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
        assert repository.claim(consumer_id="framework-consumer", lease_seconds=30) == ()
    finally:
        service.stop()


@pytest.mark.parametrize("memory", [False, True])
def test_framework_checkpoint_cannot_reopen_an_unrelated_adapter_publication(tmp_path, memory):
    service = service_for(tmp_path)
    service.start()
    try:
        response, emission_key = response_for(service, "not-framework", 1, "text")
        repository = InMemoryResponseOutboxRepository() if memory else service.response_outbox
        repository.enqueue(response, emission_key=emission_key)
        delivery = repository.claim(consumer_id="consumer", lease_seconds=30)[0]
        kwargs = {"consumer_id": delivery.consumer_id, "lease_id": delivery.lease_id}
        repository.save_preparation(response.response_id, **kwargs,
            prepared_delivery={"framework_next_ordinal": 0, "framework_segment_count": 4, "framework_batch_size": 2})
        repository.mark_publication_started(response.response_id, **kwargs)
        with pytest.raises(ValueError, match="framework.delivery_checkpoint_invalid"):
            repository.checkpoint_framework_publication(response.response_id, **kwargs, next_ordinal=2, segment_count=4)
        assert repository.inspect(response.response_id).status == ResponseDeliveryStatus.LEASED
    finally:
        service.stop()
