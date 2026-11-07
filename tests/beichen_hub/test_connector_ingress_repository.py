from __future__ import annotations

import sqlite3
from datetime import timedelta

import pytest

from core.beichen_hub.contracts import utc_now
from core.beichen_hub.state_store import (
    ConnectorIngressConflictError,
    ConnectorIngressLeaseError,
    ConnectorIngressStatus,
    RuntimeStateConfig,
    RuntimeStateService,
)


def _service(path) -> RuntimeStateService:
    service = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(path)))
    service.start()
    return service


def test_connector_ingress_append_is_idempotent_and_preserves_raw_evidence(
    tmp_path,
) -> None:
    service = _service(tmp_path)
    try:
        first = service.connector_ingress.append(
            stable_event_id="onebot:event-1",
            connector_instance_id="napcat-main",
            config_revision="config-a",
            raw_payload={"post_type": "message", "message_id": 1, "text": "hi"},
        )
        duplicate = service.connector_ingress.append(
            stable_event_id="onebot:event-1",
            connector_instance_id="napcat-main",
            config_revision="config-b",
            raw_payload={"text": "hi", "message_id": 1, "post_type": "message"},
        )

        assert duplicate.spool_id == first.spool_id
        assert duplicate.config_revision == "config-a"
        assert duplicate.raw_payload() == {
            "message_id": 1,
            "post_type": "message",
            "text": "hi",
        }
        assert len(first.raw_payload_sha256) == 64
        with pytest.raises(ConnectorIngressConflictError):
            service.connector_ingress.append(
                stable_event_id="onebot:event-1",
                connector_instance_id="napcat-main",
                config_revision="config-a",
                raw_payload={
                    "post_type": "message",
                    "message_id": 1,
                    "text": "changed",
                },
            )
    finally:
        service.stop()


def test_connector_ingress_lease_retry_and_completion_are_compare_and_set(
    tmp_path,
) -> None:
    service = _service(tmp_path)
    now = utc_now()
    try:
        service.connector_ingress.append(
            stable_event_id="onebot:event-2",
            connector_instance_id="napcat-main",
            config_revision="config-a",
            raw_payload={"post_type": "message", "message_id": 2},
            now=now,
        )
        first = service.connector_ingress.claim_next(
            connector_instance_id="napcat-main",
            consumer_id="consumer-a",
            lease_seconds=10,
            now=now,
        )
        assert first is not None
        assert first.status == ConnectorIngressStatus.LEASED
        assert first.attempt_count == 1
        assert (
            service.connector_ingress.claim_next(
                connector_instance_id="napcat-main",
                consumer_id="consumer-b",
                lease_seconds=10,
                now=now,
            )
            is None
        )
        with pytest.raises(ConnectorIngressLeaseError):
            service.connector_ingress.complete(
                first.spool_id,
                consumer_id="consumer-b",
                lease_id=str(first.lease_id),
                now=now,
            )

        retryable = service.connector_ingress.retry(
            first.spool_id,
            consumer_id="consumer-a",
            lease_id=str(first.lease_id),
            error="temporary failure",
            retry_delay_seconds=5,
            now=now,
        )
        assert retryable.status == ConnectorIngressStatus.RETRYABLE
        assert retryable.last_error == "temporary failure"
        assert (
            service.connector_ingress.claim_next(
                connector_instance_id="napcat-main",
                consumer_id="consumer-b",
                lease_seconds=10,
                now=now + timedelta(seconds=4),
            )
            is None
        )
        second = service.connector_ingress.claim_next(
            connector_instance_id="napcat-main",
            consumer_id="consumer-b",
            lease_seconds=10,
            now=now + timedelta(seconds=5),
        )
        assert second is not None
        assert second.attempt_count == 2
        completed = service.connector_ingress.complete(
            second.spool_id,
            consumer_id="consumer-b",
            lease_id=str(second.lease_id),
            now=now + timedelta(seconds=6),
        )
        assert completed.status == ConnectorIngressStatus.COMPLETED
        assert completed.completed_at == now + timedelta(seconds=6)
    finally:
        service.stop()


def test_connector_ingress_expired_lease_recovers_after_runtime_restart(
    tmp_path,
) -> None:
    now = utc_now()
    first_service = _service(tmp_path)
    first = first_service.connector_ingress.append(
        stable_event_id="onebot:event-3",
        connector_instance_id="napcat-main",
        config_revision="config-a",
        raw_payload={"post_type": "message", "message_id": 3},
        now=now,
    )
    leased = first_service.connector_ingress.claim_next(
        connector_instance_id="napcat-main",
        consumer_id="dead-consumer",
        lease_seconds=1,
        now=now,
    )
    assert leased is not None
    first_service.stop()

    restarted = _service(tmp_path)
    try:
        recovered = restarted.connector_ingress.claim_next(
            connector_instance_id="napcat-main",
            consumer_id="replacement-consumer",
            lease_seconds=10,
            now=now + timedelta(seconds=2),
        )
        assert recovered is not None
        assert recovered.spool_id == first.spool_id
        assert recovered.attempt_count == 2
    finally:
        restarted.stop()


def test_fresh_runtime_schema_includes_connector_ingress_spool(tmp_path) -> None:
    from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA_VERSION

    database_path = tmp_path / "runtime_state.sqlite3"
    upgraded = _service(tmp_path)
    try:
        record = upgraded.connector_ingress.append(
            stable_event_id="onebot:migrated-event",
            connector_instance_id="napcat-main",
            config_revision="config-a",
            raw_payload={"post_type": "message", "message_id": 4},
        )
        assert record.status == ConnectorIngressStatus.PENDING
        with sqlite3.connect(database_path) as connection:
            version = connection.execute(
                "SELECT value FROM schema_meta WHERE key = 'schema_version'"
            ).fetchone()
        assert version == (str(RUNTIME_STATE_SCHEMA_VERSION),)
    finally:
        upgraded.stop()
