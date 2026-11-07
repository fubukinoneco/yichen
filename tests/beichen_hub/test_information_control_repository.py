from __future__ import annotations

import hashlib
import sqlite3
import zlib
from datetime import timedelta

import pytest

from core.beichen_hub import (
    HubResponse,
    HubResponseKind,
    HubRuntimeError,
    ResponseTextItem,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.contracts import response_id_for_emission, utc_now
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA_VERSION
from core.beichen_hub.experience_journal.contracts import (
    ExperienceAppendStatus,
    ExperienceReceipt,
    new_experience_entry_id,
)
from core.beichen_hub.information_control.contracts import (
    AudienceVisibility,
    ChannelActor,
    ChannelNormalizedInformation,
    ChannelPath,
    CompletenessStatus,
    GovernanceProjection,
    IdentityProjection,
    InformationActorKind,
    InformationAudience,
    InformationCategory,
    InformationCompleteness,
    InformationDirection,
    InformationTarget,
    IngressDomain,
    ProjectionEvidence,
    ProjectionStatus,
    RawEvidence,
    RawEvidenceStatus,
    RuntimeCorrelation,
    SourceProof,
    TargetKind,
    TextInformationPart,
    build_final_inbound,
)
from core.beichen_hub.information_control.repository import (
    INFORMATION_STATE_CONFLICT,
)
from core.beichen_hub.information_control.state import InformationRecordStatus

from .runtime_factories import message_event


def _service(tmp_path) -> RuntimeStateService:
    return RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path)))


def _register_run(service: RuntimeStateService, key: str):
    event = message_event(f"information:{key}")
    result = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    return event, result


def _projections():
    evidence = (
        ProjectionEvidence(
            provider="beichen.information.test",
            evidence_id="fixture-projection",
        ),
    )
    return (
        IdentityProjection(
            status=ProjectionStatus.UNAVAILABLE,
            revision="identity:v1",
            evidence=evidence,
        ),
        GovernanceProjection(
            status=ProjectionStatus.UNAVAILABLE,
            revision="governance:v1",
            evidence=evidence,
        ),
    )


def _information(
    *,
    information_id: str,
    idempotency_key: str,
    direction: InformationDirection,
    text: str,
) -> ChannelNormalizedInformation:
    outbound = direction == InformationDirection.OUTBOUND
    return ChannelNormalizedInformation(
        information_id=information_id,
        idempotency_key=idempotency_key,
        category=(
            InformationCategory.BEICHEN_EXPRESSION
            if outbound
            else InformationCategory.HUMAN_MESSAGE
        ),
        direction=direction,
        path=ChannelPath(
            ingress_domain=IngressDomain.YICHEN_NATIVE,
            stable_endpoint="beichen-test-endpoint",
            activity_scope="repository-fixture",
        ),
        actor=ChannelActor(
            kind=(
                InformationActorKind.BEICHEN if outbound else InformationActorKind.HUMAN
            ),
            channel_account_id="beichen" if outbound else "person-1",
        ),
        target=InformationTarget(
            kind=TargetKind.DIRECT_SESSION,
            target_id="repository-fixture",
        ),
        audience=InformationAudience(
            visibility=AudienceVisibility.DIRECT,
            channel_account_ids=("person-1",),
        ),
        content=(TextInformationPart(part_id="text-1", text=text),),
        source_proof=SourceProof(
            connector_id="beichen-test-connector",
            adapter="beichen-test-adapter",
            protocol="fixture-v1",
            normalization_version="fixture-v1",
        ),
        raw_evidence=RawEvidence(status=RawEvidenceStatus.UNAVAILABLE),
        completeness=InformationCompleteness(status=CompletenessStatus.COMPLETE),
    )


def _admit_and_claim(
    service: RuntimeStateService,
    key: str,
    *,
    received_at=None,
):
    event, result = _register_run(service, key)
    admitted = service.information_control.query(event_id=event.event_id)
    assert admitted is not None
    information = admitted.channel_information
    assert information is not None
    claimed = service.information_control.claim_inbound(
        event.event_id,
        result.run_id,
        received_at or utc_now(),
    )
    return event, result, information, admitted, claimed


def _finalize(
    service: RuntimeStateService,
    information: ChannelNormalizedInformation,
    claimed,
    run_id: str,
    *,
    source_revision: str = "source:v1",
):
    identity, governance = _projections()
    final = build_final_inbound(
        information,
        received_at=claimed.boundary_at,
        experience_order=claimed.experience_order,
        standardized_at=utc_now(),
        identity=identity,
        governance=governance,
        source_revision=source_revision,
        runtime=RuntimeCorrelation(run_id=run_id),
    )
    return final, service.information_control.finalize(
        information.information_id,
        final,
        expected_revision=claimed.revision,
    )


def _enqueue_response(service: RuntimeStateService, key: str):
    event, result = _register_run(service, f"response:{key}")
    emission_key = f"final:{key}"
    response = HubResponse(
        response_id=response_id_for_emission(result.run_id, emission_key),
        run_id=result.run_id,
        inbound_event_id=event.event_id,
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=event.reply_target,
        items=[ResponseTextItem(text=f"output {key}")],
    )
    service.response_outbox.enqueue(response, emission_key=emission_key)
    return response


def test_fresh_schema_and_v9_migration_share_runtime_database(tmp_path) -> None:
    first = _service(tmp_path)
    first.start()
    event, result = _register_run(first, "migration-preserved-run")
    try:
        health = first.health()
        assert health["row_counts"]["information_records"] == 1
        assert health["row_counts"]["experience_boundaries"] == 0
    finally:
        first.stop()

    path = tmp_path / "runtime_state.sqlite3"
    with sqlite3.connect(path) as connection:
        connection.execute("PRAGMA foreign_keys = OFF")
        connection.execute("ALTER TABLE response_outbox DROP COLUMN prepared_delivery")
        connection.execute("DROP INDEX idx_agent_tasks_post_ack_release")
        connection.execute("DROP INDEX idx_occurrence_notification")
        connection.execute("ALTER TABLE response_outbox DROP COLUMN sent_at")
        connection.execute(
            "ALTER TABLE response_outbox DROP COLUMN publication_started_at"
        )
        connection.execute("ALTER TABLE response_outbox DROP COLUMN output_modality")
        connection.execute("DROP INDEX idx_outbound_intents_origin_run")
        connection.execute("ALTER TABLE outbound_intents DROP COLUMN origin_run_id")
        connection.execute(
            "ALTER TABLE schedule_occurrences DROP COLUMN notification_pending"
        )
        connection.execute(
            "ALTER TABLE schedule_occurrences "
            "DROP COLUMN notification_next_attempt_at"
        )
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN task_kind")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN terminal_disposition")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN business_target_ref")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN feedback_prompt")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN related_to_hint")
        connection.execute(
            "ALTER TABLE capability_definition_receipts "
            "DROP COLUMN invocation_target_json"
        )
        connection.execute(
            "ALTER TABLE capability_definition_receipts "
            "DROP COLUMN invocation_target_sha256"
        )
        connection.execute(
            "ALTER TABLE capability_invocation_grants "
            "DROP COLUMN invocation_projection_json"
        )
        connection.execute(
            "ALTER TABLE capability_invocation_grants "
            "DROP COLUMN invocation_projection_sha256"
        )
        connection.execute("DROP TABLE logical_work_thread_outbox")
        connection.execute("DROP TABLE logical_work_thread_runs")
        connection.execute("DROP TABLE logical_work_threads")
        connection.execute(
            "UPDATE schema_meta SET value = '9' WHERE key = 'schema_version'"
        )

    migrated = _service(tmp_path)
    migrated.start()
    try:
        with sqlite3.connect(path) as connection:
            version = connection.execute(
                "SELECT value FROM schema_meta WHERE key = 'schema_version'"
            ).fetchone()[0]
            tables = {
                row[0]
                for row in connection.execute(
                    """
                    SELECT name FROM sqlite_master
                    WHERE type = 'table' AND name IN (
                        'information_records', 'experience_boundaries'
                    )
                    """
                )
            }
        assert version == str(RUNTIME_STATE_SCHEMA_VERSION)
        assert tables == {"information_records", "experience_boundaries"}
        assert migrated.run_repository.get(result.run_id).root_event == event
    finally:
        migrated.stop()


def test_admission_has_no_boundary_and_claim_replay_preserves_it(tmp_path) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        event, result = _register_run(service, "claim-replay")
        admitted = service.information_control.query(event_id=event.event_id)
        assert admitted is not None
        information = admitted.channel_information
        assert information is not None
        duplicate = service.information_control.register_admission(
            information,
            event_id=event.event_id,
            run_id=result.run_id,
        )
        assert admitted.status == InformationRecordStatus.ADMITTED
        assert admitted.boundary_at is None
        assert admitted.experience_order is None
        assert duplicate.revision == admitted.revision
        assert service.health()["row_counts"]["experience_boundaries"] == 0

        received_at = utc_now()
        claimed = service.information_control.claim_inbound(
            event.event_id,
            result.run_id,
            received_at,
        )
        replay = service.information_control.claim_inbound(
            event.event_id,
            result.run_id,
            received_at + timedelta(hours=1),
        )
        assert claimed.status == InformationRecordStatus.CLAIMED
        assert claimed.boundary_at == received_at
        assert claimed.experience_order == 1
        assert replay.boundary_at == claimed.boundary_at
        assert replay.experience_order == claimed.experience_order
        assert replay.revision == claimed.revision
    finally:
        service.stop()


def test_final_replay_is_idempotent_and_different_hash_conflicts(tmp_path) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        _, result, information, _, claimed = _admit_and_claim(
            service,
            "final-conflict",
        )
        final, standardized = _finalize(
            service,
            information,
            claimed,
            result.run_id,
        )
        replay = service.information_control.finalize(
            information.information_id,
            final,
            expected_revision=claimed.revision,
        )
        assert replay.status == InformationRecordStatus.STANDARDIZED
        assert replay.revision == standardized.revision

        identity, governance = _projections()
        conflicting_final = build_final_inbound(
            information,
            received_at=claimed.boundary_at,
            experience_order=claimed.experience_order,
            standardized_at=final.standardized_at,
            identity=identity,
            governance=governance,
            source_revision="source:v2",
            runtime=RuntimeCorrelation(run_id=result.run_id),
        )
        conflict = service.information_control.finalize(
            information.information_id,
            conflicting_final,
            expected_revision=standardized.revision,
        )
        assert conflict.status == InformationRecordStatus.CONFLICT
        assert conflict.final_hash == final.final_hash
        assert conflict.error_code == "information.final_hash_conflict"
    finally:
        service.stop()


def test_m01_receipt_is_recoverable_and_pending_transition_uses_cas(
    tmp_path,
) -> None:
    first = _service(tmp_path)
    first.start()
    _, result, information, _, claimed = _admit_and_claim(
        first,
        "receipt-recovery",
    )
    final, standardized = _finalize(
        first,
        information,
        claimed,
        result.run_id,
    )
    with pytest.raises(HubRuntimeError) as stale:
        first.information_control.mark_journal_pending(
            information.information_id,
            expected_revision=claimed.revision,
        )
    assert stale.value.code == INFORMATION_STATE_CONFLICT
    pending = first.information_control.mark_journal_pending(
        information.information_id,
        expected_revision=standardized.revision,
    )
    assert [
        item.information_id for item in first.information_control.list_pending_journal()
    ] == [information.information_id]
    receipt = ExperienceReceipt(
        status=ExperienceAppendStatus.COMMITTED,
        entry_id=new_experience_entry_id(),
        sequence=1,
        producer_id="beichen.information_control",
        idempotency_key=information.idempotency_key,
        content_hash=final.final_hash,
        journaled_at=utc_now(),
    )
    journaled = first.information_control.mark_journaled(
        information.information_id,
        receipt,
        expected_revision=pending.revision,
    )
    first.stop()

    second = _service(tmp_path)
    second.start()
    try:
        restored = second.information_control.query(information.information_id)
        assert restored is not None
        assert restored.status == InformationRecordStatus.JOURNALED
        assert restored.final_information == final
        assert restored.journal_receipt == receipt
        assert restored.revision == journaled.revision
        duplicate_receipt = receipt.model_copy(
            update={"status": ExperienceAppendStatus.DUPLICATE}
        )
        duplicate = second.information_control.mark_journaled(
            information.information_id,
            duplicate_receipt,
            expected_revision=pending.revision,
        )
        assert duplicate.revision == journaled.revision
    finally:
        second.stop()


def test_journal_transitions_reuse_current_record_and_keep_idempotent_races(
    tmp_path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        _, result, information, _, claimed = _admit_and_claim(service, "no-readback")
        final, standardized = _finalize(service, information, claimed, result.run_id)
        repository = service.information_control
        original_read = repository._require_decoded_in_transaction

        def unexpected_read(*_args, **_kwargs):
            raise AssertionError("internal state transition must not reread payloads")

        monkeypatch.setattr(repository, "_require_decoded_in_transaction", unexpected_read)
        pending = repository.mark_journal_pending(
            information.information_id,
            expected_revision=standardized.revision,
            _current=standardized,
        )
        assert pending.final_information is standardized.final_information
        monkeypatch.setattr(repository, "_require_decoded_in_transaction", original_read)
        assert repository.mark_journal_pending(
            information.information_id,
            expected_revision=standardized.revision,
            _current=standardized,
        ) == pending
        assert repository.finalize(
            information.information_id, final,
            expected_revision=claimed.revision, _current=claimed,
        ) == pending
        monkeypatch.setattr(repository, "_require_decoded_in_transaction", unexpected_read)
        receipt = ExperienceReceipt(
            status=ExperienceAppendStatus.COMMITTED,
            entry_id=new_experience_entry_id(),
            sequence=1,
            producer_id="beichen.information_control",
            idempotency_key=information.idempotency_key,
            content_hash=final.final_hash,
            journaled_at=utc_now(),
        )
        journaled = repository.mark_journaled(
            information.information_id, receipt,
            expected_revision=pending.revision, _current=pending,
        )
        assert journaled.status == InformationRecordStatus.JOURNALED
        assert journaled.final_information is standardized.final_information
        assert journaled.journal_receipt is receipt
        monkeypatch.setattr(repository, "_require_decoded_in_transaction", original_read)
        assert repository.mark_journaled(
            information.information_id, receipt,
            expected_revision=pending.revision, _current=pending,
        ) == journaled
        with pytest.raises(HubRuntimeError) as mismatched_receipt:
            repository.mark_journaled(
                information.information_id,
                receipt.model_copy(update={"entry_id": new_experience_entry_id()}),
                expected_revision=pending.revision, _current=pending,
            )
        assert mismatched_receipt.value.code == INFORMATION_STATE_CONFLICT
        for operation in (
            lambda: repository.finalize(
                "different-record", final,
                expected_revision=claimed.revision, _current=claimed,
            ),
            lambda: repository.mark_journal_pending(
                "different-record",
                expected_revision=standardized.revision, _current=standardized,
            ),
            lambda: repository.mark_journaled(
                "different-record", receipt,
                expected_revision=pending.revision, _current=pending,
            ),
        ):
            with pytest.raises(HubRuntimeError) as wrong_binding:
                operation()
            assert wrong_binding.value.code == INFORMATION_STATE_CONFLICT
        stored = service._database.read_one(
            "SELECT * FROM information_records WHERE information_id=?",
            (information.information_id,),
        )
        stored_raw = []
        for payload_column in ("channel_payload", "final_payload", "journal_receipt"):
            payload = bytes(stored[payload_column])
            stored_raw.append(zlib.decompress(payload)
                if stored[f"{payload_column}_codec"] == "json+zlib" else payload)
        raw_sha256 = hashlib.sha256
        hashed_raw = []

        def integrity_hash(raw):
            assert raw in stored_raw, "query must not rebuild semantic JSON for hashing"
            hashed_raw.append(raw)
            return raw_sha256(raw)

        monkeypatch.setattr("hashlib.sha256", integrity_hash)
        assert repository.query(information.information_id) == journaled
        assert hashed_raw == stored_raw
    finally:
        service.stop()


def test_inbound_and_outbound_boundaries_share_monotonic_order(tmp_path) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        _, _, _, _, inbound = _admit_and_claim(service, "order-in")
        response = _enqueue_response(service, "order-out")
        outbound_information = _information(
            information_id="information-order-out",
            idempotency_key="information:order-out",
            direction=InformationDirection.OUTBOUND,
            text="outbound boundary",
        )
        sent_at = utc_now()
        outbound = service.information_control.register_outbound_boundary(
            outbound_information,
            response_id=response.response_id,
            run_id=response.run_id,
            sent_at=sent_at,
        )
        replay = service.information_control.register_outbound_boundary(
            outbound_information,
            response_id=response.response_id,
            run_id=response.run_id,
            sent_at=sent_at + timedelta(minutes=5),
        )
        assert inbound.experience_order is not None
        assert outbound.experience_order == inbound.experience_order + 1
        assert outbound.boundary_at == sent_at
        assert replay.experience_order == outbound.experience_order
        assert replay.boundary_at == sent_at
    finally:
        service.stop()


def test_bad_final_payload_is_isolated_from_other_pending_rows(tmp_path) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        _, bad_run, bad_information, _, bad_claimed = _admit_and_claim(
            service,
            "bad-payload",
        )
        _, good_run, good_information, _, good_claimed = _admit_and_claim(
            service,
            "good-payload",
        )
        _, bad_standardized = _finalize(
            service,
            bad_information,
            bad_claimed,
            bad_run.run_id,
        )
        _, good_standardized = _finalize(
            service,
            good_information,
            good_claimed,
            good_run.run_id,
        )

        path = tmp_path / "runtime_state.sqlite3"
        with sqlite3.connect(path) as connection:
            connection.execute(
                "UPDATE information_records SET final_payload = ? "
                "WHERE information_id = ?",
                (b"damaged-final-payload", bad_information.information_id),
            )

        pending = service.information_control.list_pending_journal()
        assert [item.information_id for item in pending] == [
            good_information.information_id
        ]
        assert pending[0].revision == good_standardized.revision
        failed = service.information_control.query(bad_information.information_id)
        assert failed is not None
        assert failed.status == InformationRecordStatus.FAILED
        assert failed.error_code == ("beichen.information_control.payload_corrupt")
        healthy = service.information_control.query(good_information.information_id)
        assert healthy is not None
        assert healthy.status == InformationRecordStatus.STANDARDIZED
        assert bad_standardized.final_hash is not None
        assert service.health()["row_counts"]["information_records"] == 2
    finally:
        service.stop()
