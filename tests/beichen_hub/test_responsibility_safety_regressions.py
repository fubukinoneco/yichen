from __future__ import annotations

import sqlite3
from datetime import timedelta
from unittest.mock import patch

import pytest

from core.beichen_hub import (
    HubRunStatus,
    HubRuntimeError,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import utc_now
from core.beichen_hub.errors import HUB_STATE_DATABASE_FAILED
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import (
    BudgetDimension,
    BudgetRenewalOutcome,
    BudgetRenewalRequest,
    BudgetReservationState,
    CompletionProposal,
    CriterionProgress,
    CriterionSatisfaction,
    EffectReference,
    EffectState,
    EvidenceReference,
    ResponsibilityDamageDescriptor,
    ResponsibilityStatus,
    ResponsibilityWaitKind,
    StableObjectReference,
    SuccessCriterion,
)
from core.beichen_hub.responsibility.errors import (
    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
    HUB_RESPONSIBILITY_CORRUPTED,
    HUB_RESPONSIBILITY_WAIT_MISMATCH,
)
from core.beichen_hub.xingshi_graph.codec import PayloadCodec
from core.beichen_hub.responsibility.schema import (
    RESPONSIBILITY_MIGRATION_FROM_V6,
    RESPONSIBILITY_MIGRATION_FROM_V7,
    RESPONSIBILITY_SCHEMA_SQL,
)
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase

from .runtime_factories import message_event


M02_TABLES = (
    "responsibility_migration_candidates",
    "responsibility_budget_adoptions",
    "responsibility_budget_renewals",
    "responsibility_budget_ledger",
    "responsibility_budget_reservations",
    "responsibility_budget_grants",
    "responsibility_budget_accounts",
    "responsibility_run_closures",
    "responsibility_run_links",
    "responsibility_wait_closures",
    "responsibility_waits",
    "responsibility_checkpoints",
    "responsibility_progress_baselines",
    "responsibility_progress_baseline_manifests",
    "responsibility_progress_baseline_facts",
    "responsibility_progress_facts",
    "responsibility_goals",
    "responsibility_revisions",
    "responsibility_conflicts",
    "responsibility_commands",
    "responsibilities",
)


def service_for(
    tmp_path,
    *,
    responsibility_config: ResponsibilityConfig | None = None,
) -> RuntimeStateService:
    return RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path)),
        responsibility_config=responsibility_config,
    )


def progress_migration_service_for(tmp_path) -> RuntimeStateService:
    # These fixtures roll back only M02 tables. Keep their v6-v8 migration
    # isolated from unrelated runtime tables already in their current shape.
    database = SQLiteDatabase(
        tmp_path / "runtime_state.sqlite3",
        schema_name="runtime_state",
        supported_schema_version=8,
        schema_sql=RESPONSIBILITY_SCHEMA_SQL,
        busy_timeout_ms=5_000,
        migrations={
            6: RESPONSIBILITY_MIGRATION_FROM_V6,
            7: RESPONSIBILITY_MIGRATION_FROM_V7,
        },
    )
    with patch(
        "core.beichen_hub.state_store.service.create_runtime_state_database",
        return_value=database,
    ):
        return service_for(tmp_path)


def reference(reference_id: str) -> StableObjectReference:
    return StableObjectReference(
        owner_module="tests.beichen_hub.responsibility_safety",
        reference_kind="fixture",
        reference_id=reference_id,
    )


def evidence(reference_id: str) -> EvidenceReference:
    return EvidenceReference(
        owner_module="tests.beichen_hub.responsibility_safety",
        reference_kind="artifact",
        reference_id=reference_id,
        content_sha256="a" * 64,
        reader_capability="tests.read_fixture",
    )


def create_responsibility(
    service: RuntimeStateService,
    key: str,
    *,
    criteria: tuple[SuccessCriterion, ...] = (
        SuccessCriterion(
            criterion_id="done",
            statement="The bounded responsibility is complete.",
        ),
    ),
):
    result = service.responsibilities.create(
        producer_id="tests.responsibility_safety",
        idempotency_key=f"{key}:create",
        title=f"Safety regression {key}",
        summary="A bounded responsibility for a safety regression.",
        goal_summary="Preserve the M02 lifecycle invariant.",
        criteria=criteria,
    )
    assert result.snapshot is not None
    return result.snapshot


def register_run(service: RuntimeStateService, key: str) -> str:
    event = message_event(key)
    result = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    return result.run_id


def claim_run(service: RuntimeStateService, run_id: str):
    return service.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=f"{run_id}:safety-regression-lease",
    )


def terminalize_run(
    service: RuntimeStateService,
    run_id: str,
    status: HubRunStatus = HubRunStatus.COMPLETED,
) -> None:
    record = service.run_repository.get(run_id)
    assert record.state.status == HubRunStatus.RUNNING
    assert record.execution_generation is not None
    assert record.execution_lease_id is not None
    if status == HubRunStatus.FAILED:
        state = record.state.transition(
            status,
            failure_code="TEST-FAILED",
            failure_message="The safety regression Run failed.",
        )
    elif status == HubRunStatus.CANCELLED:
        state = record.state.transition(
            status,
            cancellation_reason="The safety regression Run was cancelled.",
        )
    else:
        state = record.state.transition(status)
    service.run_repository.replace_state(
        run_id,
        expected_revision=record.state.revision,
        state=state,
        generation=record.execution_generation,
        lease_id=record.execution_lease_id,
    )


def link_and_checkpoint(
    service: RuntimeStateService,
    snapshot,
    key: str,
    *,
    progress: tuple[str, ...] = ("one bounded step",),
    next_steps: tuple[str, ...] = ("inspect the next bounded step",),
    evidence_references: tuple[EvidenceReference, ...] = (),
    criterion_progress: tuple[CriterionProgress, ...] = (),
    effects: tuple[EffectReference, ...] | None = None,
):
    run_id = register_run(service, f"{key}:run")
    claim_run(service, run_id)
    linked, grant = service.responsibilities.attach_run(
        snapshot.responsibility_id,
        run_id,
        expected_revision=snapshot.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key=f"{key}:attach",
    )
    checkpoint_result, checkpoint = service.responsibilities.record_checkpoint(
        snapshot.responsibility_id,
        expected_revision=linked.snapshot.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key=f"{key}:checkpoint",
        summary="The Run recorded a bounded safety checkpoint.",
        run_id=run_id,
        progress=progress,
        next_steps=next_steps,
        evidence_references=evidence_references,
        criterion_progress=criterion_progress,
        effects=effects,
    )
    assert checkpoint_result.snapshot is not None
    return checkpoint_result.snapshot, run_id, checkpoint, grant


def completion_proposal(snapshot, checkpoint, *evidence_references) -> CompletionProposal:
    return CompletionProposal(
        responsibility_id=snapshot.responsibility_id,
        expected_revision=snapshot.revision,
        checkpoint_id=checkpoint.checkpoint_id,
        goal_revision=snapshot.goal_revision,
        satisfactions=(
            CriterionSatisfaction(
                criterion_id="done",
                summary="The bounded result is evidenced.",
                evidence_references=tuple(evidence_references),
            ),
        ),
        summary="The safety regression completion proposal is fully evidenced.",
    )


def drop_m02_tables(connection: sqlite3.Connection) -> None:
    for table in M02_TABLES:
        connection.execute(f"DROP TABLE IF EXISTS {table}")


def test_malformed_v5_goal_migration_fails_atomically(tmp_path) -> None:
    bootstrap = service_for(tmp_path)
    bootstrap.start()
    bootstrap.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    with sqlite3.connect(database_path) as connection:
        drop_m02_tables(connection)
        connection.execute("CREATE TABLE responsibility_goals (dummy TEXT)")
        connection.execute(
            "INSERT INTO responsibility_goals(dummy) VALUES (?)",
            ("dummy",),
        )
        connection.execute(
            "UPDATE schema_meta SET value = '5' WHERE key = 'schema_version'"
        )
        connection.commit()

    failed = service_for(tmp_path)
    with pytest.raises(HubRuntimeError) as captured:
        failed.start()
    assert captured.value.code == HUB_STATE_DATABASE_FAILED

    with sqlite3.connect(database_path) as connection:
        version = connection.execute(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'"
        ).fetchone()[0]
        tables = {
            str(row[0])
            for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            )
        }
        dummy = connection.execute(
            "SELECT dummy FROM responsibility_goals"
        ).fetchone()[0]

    assert version == "5"
    assert tables.intersection(M02_TABLES) == {"responsibility_goals"}
    assert dummy == "dummy"


def test_v6_progress_fact_migration_is_additive_and_atomic(tmp_path) -> None:
    bootstrap = service_for(tmp_path)
    bootstrap.start()
    created = create_responsibility(bootstrap, "v6-progress-baseline")
    legacy_evidence = evidence("v6-progress-baseline:legacy-evidence")
    legacy_effect = EffectReference(
        effect=reference("v6-progress-baseline:effect"),
        state=EffectState.OPEN,
        observation_reference=evidence("v6-progress-baseline:effect-observation"),
    )
    run_id = register_run(bootstrap, "v6-progress-baseline:run")
    claim_run(bootstrap, run_id)
    linked, grant = bootstrap.responsibilities.attach_run(
        created.responsibility_id,
        run_id,
        expected_revision=created.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key="v6-progress-baseline:attach",
    )
    assert linked.snapshot is not None
    reserved = bootstrap.responsibilities.reserve_budget(
        grant.account_id,
        grant.grant_id,
        run_id,
        producer_id="tests.responsibility_safety",
        idempotency_key="v6-progress-baseline:reserve",
        operation_fingerprint="6" * 64,
        requested={BudgetDimension.TOOL_CALLS: 1},
    )
    assert reserved.reservation is not None
    bootstrap.responsibilities.settle_budget(
        reserved.reservation.reservation_id,
        producer_id="tests.responsibility_safety",
        idempotency_key="v6-progress-baseline:settle",
        actual={BudgetDimension.TOOL_CALLS: 1},
    )
    checkpoint_result, checkpoint = bootstrap.responsibilities.record_checkpoint(
        created.responsibility_id,
        expected_revision=linked.snapshot.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key="v6-progress-baseline:checkpoint",
        summary="The version-six fixture contains observable progress.",
        run_id=run_id,
        evidence_references=(legacy_evidence,),
        criterion_progress=(
            CriterionProgress(
                criterion_id="done",
                summary="The legacy evidence supports the criterion.",
                evidence_references=(legacy_evidence,),
            ),
        ),
        effects=(legacy_effect,),
    )
    assert checkpoint_result.snapshot is not None
    bootstrap.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    legacy_signature = "b" * 64
    codec = PayloadCodec()
    with sqlite3.connect(database_path) as connection:
        row = connection.execute(
            """
            SELECT payload_codec, payload, payload_sha256
            FROM responsibility_checkpoints WHERE checkpoint_id = ?
            """,
            (checkpoint.checkpoint_id,),
        ).fetchone()
        assert row is not None
        payload = codec.decode(
            codec=str(row[0]),
            payload=bytes(row[1]),
            sha256=str(row[2]),
        )
        payload["progress_signature"] = legacy_signature
        encoded = codec.encode(payload)
        connection.execute(
            """
            UPDATE responsibility_checkpoints
            SET progress_signature = ?, payload_codec = ?, payload = ?,
                payload_sha256 = ?, payload_bytes = ?
            WHERE checkpoint_id = ?
            """,
            (
                legacy_signature,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                checkpoint.checkpoint_id,
            ),
        )
        connection.execute(
            """
            UPDATE responsibility_budget_reservations SET updated_at = ?
            WHERE reservation_id = ?
            """,
            (
                (checkpoint.created_at + timedelta(days=1)).isoformat(),
                reserved.reservation.reservation_id,
            ),
        )
        connection.execute(
            "DROP TABLE responsibility_progress_baseline_manifests"
        )
        connection.execute("DROP TABLE responsibility_progress_baseline_facts")
        connection.execute("DROP TABLE responsibility_progress_facts")
        connection.execute("DROP TABLE responsibility_progress_baselines")
        connection.execute(
            "UPDATE schema_meta SET value = '6' WHERE key = 'schema_version'"
        )
        connection.commit()

    migrated = progress_migration_service_for(tmp_path)
    migrated.start()
    try:
        recovery = migrated.responsibilities.recovery
        assert recovery is not None
        assert created.responsibility_id not in recovery.damaged
        assert created.responsibility_id in recovery.active_runs
        recovered = migrated.responsibilities.get(created.responsibility_id)

        with sqlite3.connect(database_path) as connection:
            version = connection.execute(
                "SELECT value FROM schema_meta WHERE key = 'schema_version'"
            ).fetchone()[0]
            baseline = connection.execute(
                """
                SELECT checkpoint_id, progress_signature, migrated_from_schema
                FROM responsibility_progress_baselines
                WHERE responsibility_id = ?
                """,
                (created.responsibility_id,),
            ).fetchone()
            manifest = connection.execute(
                """
                SELECT state, fact_count, hydrated_at, failure_code
                FROM responsibility_progress_baseline_manifests
                WHERE responsibility_id = ?
                """,
                (created.responsibility_id,),
            ).fetchone()
            baseline_fact_count = connection.execute(
                """
                SELECT COUNT(*) FROM responsibility_progress_baseline_facts
                WHERE responsibility_id = ?
                """,
                (created.responsibility_id,),
            ).fetchone()[0]
            active_fact_count = connection.execute(
                """
                SELECT COUNT(*) FROM responsibility_progress_facts
                WHERE responsibility_id = ?
                """,
                (created.responsibility_id,),
            ).fetchone()[0]
        assert version == "8"
        assert baseline == (checkpoint.checkpoint_id, legacy_signature, 6)
        assert manifest is not None
        assert manifest[0:2] == ("ready", 4)
        assert manifest[2] is not None
        assert manifest[3] is None
        assert baseline_fact_count == 4
        assert active_fact_count == 0

        outcomes: list[BudgetRenewalOutcome] = []
        for index in range(4):
            renewal = migrated.responsibilities.review_renewal(
                BudgetRenewalRequest(
                    account_id=grant.account_id,
                    run_id=run_id,
                    checkpoint_id=checkpoint.checkpoint_id,
                    requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                    progress_signature=legacy_signature,
                    progress_summary="No new durable progress exists.",
                ),
                producer_id="tests.responsibility_safety",
                idempotency_key=f"v6-progress-baseline:renewal:{index}",
            )
            assert renewal.renewal_decision is not None
            outcomes.append(renewal.renewal_decision.outcome)
        assert outcomes == [
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.FUSED,
        ]

        replayed_result, replayed = migrated.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=recovered.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="v6-progress-baseline:replay",
            summary="The old evidence is replayed after migration.",
            run_id=run_id,
            evidence_references=(legacy_evidence,),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="The legacy criterion evidence is replayed.",
                    evidence_references=(legacy_evidence,),
                ),
            ),
            effects=(legacy_effect,),
        )
        assert replayed_result.snapshot is not None
        assert replayed.progress_signature == legacy_signature
        replay_renewal = migrated.responsibilities.review_renewal(
            BudgetRenewalRequest(
                account_id=grant.account_id,
                run_id=run_id,
                checkpoint_id=replayed.checkpoint_id,
                requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                progress_signature=replayed.progress_signature,
                progress_summary="Replayed evidence is not new progress.",
            ),
            producer_id="tests.responsibility_safety",
            idempotency_key="v6-progress-baseline:replay-renewal",
        )
        assert replay_renewal.renewal_decision is not None
        assert replay_renewal.renewal_decision.outcome == BudgetRenewalOutcome.FUSED
        assert replay_renewal.account.no_progress_windows == 4

        extended_result, extended = migrated.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=replayed_result.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="v6-progress-baseline:extended",
            summary="Genuinely new evidence extends the legacy baseline.",
            run_id=run_id,
            evidence_references=(evidence("v6-progress-baseline:new-evidence"),),
        )
        assert extended_result.snapshot is not None
        assert extended.progress_signature != legacy_signature
        renewed = migrated.responsibilities.review_renewal(
            BudgetRenewalRequest(
                account_id=grant.account_id,
                run_id=run_id,
                checkpoint_id=extended.checkpoint_id,
                requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                progress_signature=extended.progress_signature,
                progress_summary="New evidence is observable progress.",
            ),
            producer_id="tests.responsibility_safety",
            idempotency_key="v6-progress-baseline:new-renewal",
        )
        assert renewed.renewal_decision is not None
        assert renewed.renewal_decision.outcome == BudgetRenewalOutcome.APPROVED
        assert renewed.account.no_progress_windows == 0
    finally:
        migrated.stop()

    restarted = progress_migration_service_for(tmp_path)
    restarted.start()
    try:
        recovery = restarted.responsibilities.recovery
        assert recovery is not None
        assert created.responsibility_id not in recovery.damaged
        assert created.responsibility_id in recovery.active_runs
        assert (
            restarted.responsibilities.get_checkpoint(extended.checkpoint_id)
            .progress_signature
            == extended.progress_signature
        )
    finally:
        restarted.stop()


def test_v7_baseline_damage_isolated_and_checkpoint_operation_tamper_rejected(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    healthy = create_responsibility(service, "v7-hydration-healthy")
    missing = create_responsibility(service, "v7-hydration-missing")
    operation = create_responsibility(service, "v7-hydration-operation")

    checkpoints = {}
    for key, snapshot, effects in (
        ("healthy", healthy, None),
        ("missing", missing, None),
        (
            "operation",
            operation,
            (
                EffectReference(
                    effect=reference("v7-hydration-operation:effect"),
                    state=EffectState.OPEN,
                    observation_reference=evidence(
                        "v7-hydration-operation:observation"
                    ),
                ),
            ),
        ),
    ):
        result, checkpoint = service.responsibilities.record_checkpoint(
            snapshot.responsibility_id,
            expected_revision=snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key=f"v7-hydration:{key}:checkpoint",
            summary=f"The {key} version-seven fixture has one checkpoint.",
            effects=effects,
        )
        assert result.snapshot is not None
        checkpoints[key] = checkpoint
    service.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    with sqlite3.connect(database_path) as connection:
        for key, snapshot in (
            ("healthy", healthy),
            ("missing", missing),
            ("operation", operation),
        ):
            checkpoint = checkpoints[key]
            connection.execute(
                """
                INSERT INTO responsibility_progress_baselines(
                    responsibility_id, checkpoint_id, progress_signature,
                    migrated_from_schema, created_at
                ) VALUES(?, ?, ?, 6, ?)
                """,
                (
                    snapshot.responsibility_id,
                    checkpoint.checkpoint_id,
                    checkpoint.progress_signature,
                    checkpoint.created_at.isoformat(),
                ),
            )
        connection.execute("DELETE FROM responsibility_progress_facts")
        connection.execute(
            "DROP TABLE responsibility_progress_baseline_manifests"
        )
        connection.execute("DROP TABLE responsibility_progress_baseline_facts")
        connection.execute(
            """
            UPDATE responsibility_progress_baselines SET checkpoint_id = ?
            WHERE responsibility_id = ?
            """,
            ("chk_" + "f" * 32, missing.responsibility_id),
        )
        connection.execute(
            """
            UPDATE responsibility_revisions SET operation = 'pause'
            WHERE responsibility_id = ? AND operation = 'checkpoint'
            """,
            (operation.responsibility_id,),
        )
        connection.execute(
            "UPDATE schema_meta SET value = '7' WHERE key = 'schema_version'"
        )
        connection.commit()

    recovered = progress_migration_service_for(tmp_path)
    recovered.start()
    try:
        recovery = recovered.responsibilities.recovery
        assert recovery is not None
        assert healthy.responsibility_id in recovery.runnable
        assert missing.responsibility_id in recovery.damaged
        assert operation.responsibility_id in recovery.damaged
        assert recovered.responsibilities.get(healthy.responsibility_id)
        for damaged_id in (
            missing.responsibility_id,
            operation.responsibility_id,
        ):
            with pytest.raises(HubRuntimeError) as captured:
                recovered.responsibilities.get(damaged_id)
            assert captured.value.code == HUB_RESPONSIBILITY_CORRUPTED
        with sqlite3.connect(database_path) as connection:
            states = dict(
                connection.execute(
                    """
                    SELECT responsibility_id, state
                    FROM responsibility_progress_baseline_manifests
                    """
                ).fetchall()
            )
        assert states[healthy.responsibility_id] == "ready"
        assert states[missing.responsibility_id] == "damaged"
        assert states[operation.responsibility_id] == "damaged"
    finally:
        recovered.stop()


def test_close_run_pauses_responsibility_and_recovery_does_not_make_it_runnable(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    created = create_responsibility(service, "close-run-pauses")
    checkpointed, run_id, checkpoint, _ = link_and_checkpoint(
        service,
        created,
        "close-run-pauses",
    )
    terminalize_run(service, run_id)
    closed = service.responsibilities.close_run(
        created.responsibility_id,
        run_id,
        expected_revision=checkpointed.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key="close-run-pauses:close",
        terminal_status=HubRunStatus.COMPLETED.value,
        end_checkpoint_id=checkpoint.checkpoint_id,
    )
    assert closed.snapshot is not None
    assert closed.snapshot.status == ResponsibilityStatus.PAUSED
    service.stop()

    recovered = service_for(tmp_path)
    recovered.start()
    try:
        recovery = recovered.responsibilities.recovery
        assert recovery is not None
        assert created.responsibility_id in recovery.paused
        assert created.responsibility_id not in recovery.runnable
        assert recovered.responsibilities.get(
            created.responsibility_id
        ).status == ResponsibilityStatus.PAUSED
    finally:
        recovered.stop()


def test_uncertain_effect_survives_checkpoint_and_run_close_until_evidenced_close(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, "uncertain-effect")
        completion_evidence = evidence("completion")
        uncertain = EffectReference(
            effect=reference("external-effect"),
            state=EffectState.UNCERTAIN,
        )
        checkpointed, run_id, first_checkpoint, _ = link_and_checkpoint(
            service,
            created,
            "uncertain-effect:first",
            evidence_references=(completion_evidence,),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="The bounded result is observable.",
                ),
            ),
            effects=(uncertain,),
        )
        next_result, next_checkpoint = service.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=checkpointed.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="uncertain-effect:progress-only",
            summary="Only ordinary progress changed.",
            run_id=run_id,
            progress=("a later bounded step",),
            next_steps=("close the observed external effect",),
            evidence_references=(completion_evidence,),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="The bounded result is observable.",
                ),
            ),
        )
        assert next_result.snapshot is not None
        assert next_result.snapshot.effects == (uncertain,)
        assert next_checkpoint.progress_signature == first_checkpoint.progress_signature

        terminalize_run(service, run_id)
        closed = service.responsibilities.close_run(
            created.responsibility_id,
            run_id,
            expected_revision=next_result.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="uncertain-effect:close-run",
            terminal_status=HubRunStatus.COMPLETED.value,
            end_checkpoint_id=next_checkpoint.checkpoint_id,
        )
        assert closed.snapshot is not None
        assert closed.snapshot.status == ResponsibilityStatus.PAUSED
        assert closed.snapshot.effects == (uncertain,)
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.complete(
                completion_proposal(closed.snapshot, next_checkpoint, completion_evidence),
                producer_id="tests.responsibility_safety",
                idempotency_key="uncertain-effect:complete-rejected",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_COMPLETION_REJECTED

        closed_effect = EffectReference(
            effect=uncertain.effect,
            state=EffectState.CLOSED,
            observation_reference=evidence("effect-closed"),
        )
        final_result, final_checkpoint = service.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=closed.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="uncertain-effect:close-effect",
            summary="The external effect was explicitly reconciled.",
            evidence_references=(completion_evidence,),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="The bounded result is observable.",
                ),
            ),
            effects=(closed_effect,),
        )
        assert final_result.snapshot is not None
        assert final_result.snapshot.effects == (closed_effect,)
        completed = service.responsibilities.complete(
            completion_proposal(
                final_result.snapshot,
                final_checkpoint,
                completion_evidence,
            ),
            producer_id="tests.responsibility_safety",
            idempotency_key="uncertain-effect:complete",
        )
        assert completed.snapshot is not None
        assert completed.snapshot.status == ResponsibilityStatus.COMPLETED
    finally:
        service.stop()


def test_linked_run_has_no_standalone_account_and_closed_grant_cannot_reserve(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, "linked-budget")
        checkpointed, run_id, checkpoint, grant = link_and_checkpoint(
            service,
            created,
            "linked-budget",
            evidence_references=(evidence("complete"),),
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.ensure_run_budget(
                run_id,
                producer_id="tests.responsibility_safety",
                idempotency_key="linked-budget:standalone",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT

        terminalize_run(service, run_id)
        closed = service.responsibilities.close_run(
            created.responsibility_id,
            run_id,
            expected_revision=checkpointed.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="linked-budget:close-run",
            terminal_status=HubRunStatus.COMPLETED.value,
            end_checkpoint_id=checkpoint.checkpoint_id,
        )
        assert closed.snapshot is not None
        resumed = service.responsibilities.resume(
            created.responsibility_id,
            expected_revision=closed.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="linked-budget:resume",
            reason="The closed Run was reviewed.",
        )
        assert resumed.snapshot is not None
        completed = service.responsibilities.complete(
            completion_proposal(
                resumed.snapshot,
                checkpoint,
                evidence("complete"),
            ),
            producer_id="tests.responsibility_safety",
            idempotency_key="linked-budget:complete",
        )
        assert completed.snapshot is not None
        assert completed.snapshot.status == ResponsibilityStatus.COMPLETED

        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.reserve_budget(
                grant.account_id,
                grant.grant_id,
                run_id,
                producer_id="tests.responsibility_safety",
                idempotency_key="linked-budget:late-reserve",
                operation_fingerprint="1" * 64,
                requested={BudgetDimension.TOOL_CALLS: 1},
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT
    finally:
        service.stop()


def test_budget_overrun_is_recorded_and_uncertain_requires_evidence_reconcile(
    tmp_path,
) -> None:
    service = service_for(
        tmp_path,
        responsibility_config=ResponsibilityConfig(initial_tool_calls=1),
    )
    service.start()
    try:
        run_id = register_run(service, "budget-overrun")
        claim_run(service, run_id)
        budget = service.responsibilities.ensure_run_budget(
            run_id,
            producer_id="tests.responsibility_safety",
            idempotency_key="budget-overrun:ensure",
        )
        reserved = service.responsibilities.reserve_budget(
            budget.account.account_id,
            budget.grant.grant_id,
            run_id,
            producer_id="tests.responsibility_safety",
            idempotency_key="budget-overrun:reserve",
            operation_fingerprint="2" * 64,
            requested={BudgetDimension.TOOL_CALLS: 1},
        )
        assert reserved.reservation is not None
        settled = service.responsibilities.settle_budget(
            reserved.reservation.reservation_id,
            producer_id="tests.responsibility_safety",
            idempotency_key="budget-overrun:settle",
            actual={BudgetDimension.TOOL_CALLS: 2},
        )
        assert settled.reservation is not None
        assert settled.reservation.actual == {BudgetDimension.TOOL_CALLS: 2}
        assert settled.account.reserved == {}
        assert settled.account.consumed[BudgetDimension.TOOL_CALLS] == 2
        assert settled.account.overrun == {BudgetDimension.TOOL_CALLS: 1}
        ledger, _ = service.responsibilities.list_budget_ledger(
            budget.account.account_id,
            limit=100,
        )
        assert any(
            item.entry_kind == "overrun"
            and item.dimension == BudgetDimension.TOOL_CALLS
            and item.amount == 1
            for item in ledger
        )

        uncertain_run = register_run(service, "budget-uncertain")
        claim_run(service, uncertain_run)
        uncertain_budget = service.responsibilities.ensure_run_budget(
            uncertain_run,
            producer_id="tests.responsibility_safety",
            idempotency_key="budget-uncertain:ensure",
        )
        uncertain_reserved = service.responsibilities.reserve_budget(
            uncertain_budget.account.account_id,
            uncertain_budget.grant.grant_id,
            uncertain_run,
            producer_id="tests.responsibility_safety",
            idempotency_key="budget-uncertain:reserve",
            operation_fingerprint="3" * 64,
            requested={BudgetDimension.TOOL_CALLS: 1},
        )
        assert uncertain_reserved.reservation is not None
        marked = service.responsibilities.mark_budget_uncertain(
            uncertain_reserved.reservation.reservation_id,
            producer_id="tests.responsibility_safety",
            idempotency_key="budget-uncertain:mark",
        )
        assert marked.reservation is not None
        assert marked.reservation.status == BudgetReservationState.UNCERTAIN
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.release_budget(
                marked.reservation.reservation_id,
                producer_id="tests.responsibility_safety",
                idempotency_key="budget-uncertain:direct-release",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT

        reconciled = service.responsibilities.reconcile_uncertain_budget(
            marked.reservation.reservation_id,
            producer_id="tests.responsibility_safety",
            idempotency_key="budget-uncertain:reconcile-release",
            target=BudgetReservationState.RELEASED,
            reconciliation_reference=evidence("budget-reconcile"),
        )
        assert reconciled.reservation is not None
        assert reconciled.reservation.status == BudgetReservationState.RELEASED
        assert reconciled.reservation.reconciliation_reference == evidence(
            "budget-reconcile"
        )
        assert reconciled.account.reserved == {}
    finally:
        service.stop()


def test_checkpoint_text_does_not_change_host_signature_and_standalone_renewal_uses_host_signature(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, "signature-checkpoint")
        first_evidence = evidence("signature-checkpoint:shared")
        second_evidence = EvidenceReference(
            owner_module=first_evidence.owner_module,
            reference_kind=first_evidence.reference_kind,
            reference_id=first_evidence.reference_id,
            version_id="v1",
            content_sha256=first_evidence.content_sha256,
            reader_capability=first_evidence.reader_capability,
        )
        linked, run_id, first, _ = link_and_checkpoint(
            service,
            created,
            "signature-checkpoint",
            progress=("same semantic progress",),
            next_steps=("same semantic next step",),
            evidence_references=(first_evidence, second_evidence),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="The same criterion evidence is present.",
                    evidence_references=(first_evidence, second_evidence),
                ),
            ),
        )
        second_result, second = service.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=linked.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="signature-checkpoint:changed-text",
            summary="Only checkpoint narration changed.",
            run_id=run_id,
            progress=("different wording",),
            next_steps=("a differently worded next step",),
            evidence_references=(second_evidence, first_evidence),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="Only the evidence order and narration changed.",
                    evidence_references=(second_evidence, first_evidence),
                ),
            ),
        )
        assert second_result.snapshot is not None
        assert second.progress_signature == first.progress_signature

        standalone_run = register_run(service, "signature-standalone")
        claim_run(service, standalone_run)
        budget = service.responsibilities.ensure_run_budget(
            standalone_run,
            producer_id="tests.responsibility_safety",
            idempotency_key="signature-standalone:ensure",
        )
        host_signature = service.responsibilities.budget_progress_signature(
            budget.account.account_id,
            standalone_run,
        )
        wrong_signature = (
            ("0" if host_signature[0] != "0" else "1") + host_signature[1:]
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.review_renewal(
                BudgetRenewalRequest(
                    account_id=budget.account.account_id,
                    run_id=standalone_run,
                    requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                    progress_signature=wrong_signature,
                    progress_summary="This renewal uses a caller-made signature.",
                ),
                producer_id="tests.responsibility_safety",
                idempotency_key="signature-standalone:wrong",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT

        approved = service.responsibilities.review_renewal(
            BudgetRenewalRequest(
                account_id=budget.account.account_id,
                run_id=standalone_run,
                requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                progress_signature=host_signature,
                progress_summary="This renewal uses the host budget signature.",
            ),
            producer_id="tests.responsibility_safety",
            idempotency_key="signature-standalone:correct",
        )
        assert approved.renewal_decision is not None
        assert approved.renewal_decision.outcome == BudgetRenewalOutcome.APPROVED
    finally:
        service.stop()


def test_revised_goal_and_new_run_reject_stale_checkpoint_renewal(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, "renewal-current-goal")
        checkpoint_result, stale_checkpoint = (
            service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=created.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key="renewal-current-goal:checkpoint",
                summary="The original goal has a checkpoint without a Run.",
            )
        )
        assert checkpoint_result.snapshot is not None
        revised = service.responsibilities.revise_goal(
            created.responsibility_id,
            expected_revision=checkpoint_result.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="renewal-current-goal:revise",
            summary="The revised goal requires a new current checkpoint.",
            criteria=(
                SuccessCriterion(
                    criterion_id="done",
                    statement="The bounded responsibility is complete.",
                ),
                SuccessCriterion(
                    criterion_id="reviewed",
                    statement="The revised result is reviewed.",
                ),
            ),
            change_reason="The goal was strengthened before the next Run.",
        )
        assert revised.snapshot is not None
        assert revised.snapshot.goal_revision == 2
        assert revised.snapshot.latest_checkpoint_id is None
        assert revised.snapshot.checkpoint_sequence == stale_checkpoint.sequence

        run_id = register_run(service, "renewal-current-goal:new-run")
        claim_run(service, run_id)
        linked, grant = service.responsibilities.attach_run(
            created.responsibility_id,
            run_id,
            expected_revision=revised.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="renewal-current-goal:attach",
        )
        assert linked.snapshot is not None
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.review_renewal(
                BudgetRenewalRequest(
                    account_id=grant.account_id,
                    run_id=run_id,
                    checkpoint_id=stale_checkpoint.checkpoint_id,
                    requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                    progress_signature=stale_checkpoint.progress_signature,
                    progress_summary="A stale checkpoint must not fund the new Run.",
                ),
                producer_id="tests.responsibility_safety",
                idempotency_key="renewal-current-goal:stale-renewal",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT
        current_result, current_checkpoint = (
            service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=linked.snapshot.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key="renewal-current-goal:current-checkpoint",
                summary="The new goal and Run have no new observable fact yet.",
                run_id=run_id,
            )
        )
        assert current_result.snapshot is not None
        assert current_checkpoint.progress_signature == (
            stale_checkpoint.progress_signature
        )
    finally:
        service.stop()


def test_uncertain_effect_timestamp_churn_cannot_create_progress_or_hide_fuse(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, "uncertain-progress")
        uncertain = EffectReference(
            effect=reference("uncertain-progress:effect"),
            state=EffectState.UNCERTAIN,
        )
        snapshot, run_id, checkpoint, grant = link_and_checkpoint(
            service,
            created,
            "uncertain-progress",
            effects=(uncertain,),
        )
        original_signature = checkpoint.progress_signature
        for index in range(4):
            result, checkpoint = service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=snapshot.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"uncertain-progress:checkpoint:{index}",
                summary=f"Timestamp-only uncertain observation {index}.",
                run_id=run_id,
                effects=(
                    EffectReference(
                        effect=uncertain.effect,
                        state=EffectState.UNCERTAIN,
                    ),
                ),
            )
            assert result.snapshot is not None
            snapshot = result.snapshot
            assert snapshot.effects == (uncertain,)
            assert checkpoint.progress_signature == original_signature

        for index in range(4):
            renewal = service.responsibilities.review_renewal(
                BudgetRenewalRequest(
                    account_id=grant.account_id,
                    run_id=run_id,
                    checkpoint_id=checkpoint.checkpoint_id,
                    requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                    progress_signature=checkpoint.progress_signature,
                    progress_summary="The caller omits the persisted uncertain effect.",
                ),
                producer_id="tests.responsibility_safety",
                idempotency_key=f"uncertain-progress:renewal:{index}",
            )
            assert renewal.grant is None
            assert renewal.renewal_decision is not None
            assert renewal.renewal_decision.outcome == BudgetRenewalOutcome.FUSED
            assert "uncertain_effect" in renewal.renewal_decision.reason_codes
        assert renewal.account.no_progress_windows == 3
    finally:
        service.stop()


def test_progress_fact_ledger_prevents_effect_observation_ab_cycles(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, "progress-ab-cycle")
        effect = reference("progress-ab-cycle:effect")
        observation_a = evidence("progress-ab-cycle:observation-a")
        observation_b = evidence("progress-ab-cycle:observation-b")
        snapshot, run_id, checkpoint, grant = link_and_checkpoint(
            service,
            created,
            "progress-ab-cycle",
            effects=(
                EffectReference(
                    effect=effect,
                    state=EffectState.OPEN,
                    observation_reference=observation_a,
                ),
            ),
        )
        signatures = [checkpoint.progress_signature]
        outcomes: list[BudgetRenewalOutcome] = []

        def renew(index: int) -> None:
            result = service.responsibilities.review_renewal(
                BudgetRenewalRequest(
                    account_id=grant.account_id,
                    run_id=run_id,
                    checkpoint_id=checkpoint.checkpoint_id,
                    requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                    progress_signature=checkpoint.progress_signature,
                    progress_summary="Only a genuinely new durable fact may reset review.",
                ),
                producer_id="tests.responsibility_safety",
                idempotency_key=f"progress-ab-cycle:renewal:{index}",
            )
            assert result.renewal_decision is not None
            outcomes.append(result.renewal_decision.outcome)

        renew(0)
        for index, observation in enumerate(
            (observation_b, observation_a, observation_b, observation_a),
            start=1,
        ):
            result, checkpoint = service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=snapshot.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"progress-ab-cycle:checkpoint:{index}",
                summary=f"Effect observation cycle {index}.",
                run_id=run_id,
                effects=(
                    EffectReference(
                        effect=effect,
                        state=EffectState.OPEN,
                        observation_reference=observation,
                    ),
                ),
            )
            assert result.snapshot is not None
            snapshot = result.snapshot
            signatures.append(checkpoint.progress_signature)
            renew(index)

        assert signatures[0] != signatures[1]
        assert len(set(signatures[1:])) == 1
        assert outcomes[:-1] == [BudgetRenewalOutcome.APPROVED] * 4
        assert outcomes[-1] == BudgetRenewalOutcome.FUSED
    finally:
        service.stop()


def test_progress_fact_ledger_ignores_old_settled_operation_subsets(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, "progress-operation-cycle")
        snapshot, run_id, checkpoint, grant = link_and_checkpoint(
            service,
            created,
            "progress-operation-cycle",
        )
        operation_signatures: list[str] = []
        operation_ids = ("4" * 64, "5" * 64)
        for index, fingerprint in enumerate(operation_ids):
            reserved = service.responsibilities.reserve_budget(
                grant.account_id,
                grant.grant_id,
                run_id,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"progress-operation-cycle:reserve:{index}",
                operation_fingerprint=fingerprint,
                requested={BudgetDimension.TOOL_CALLS: 1},
            )
            assert reserved.reservation is not None
            service.responsibilities.settle_budget(
                reserved.reservation.reservation_id,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"progress-operation-cycle:settle:{index}",
                actual={BudgetDimension.TOOL_CALLS: 1},
            )
            result, checkpoint = service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=snapshot.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"progress-operation-cycle:checkpoint:{index}",
                summary=f"Settled operation {index} is now durable.",
                run_id=run_id,
                operation_fingerprints=(fingerprint,),
            )
            assert result.snapshot is not None
            snapshot = result.snapshot
            operation_signatures.append(checkpoint.progress_signature)

        for index, fingerprint in enumerate(operation_ids * 2, start=2):
            result, checkpoint = service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=snapshot.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"progress-operation-cycle:replay:{index}",
                summary=f"Old operation subset {index} was cited again.",
                run_id=run_id,
                operation_fingerprints=(fingerprint,),
            )
            assert result.snapshot is not None
            snapshot = result.snapshot
            operation_signatures.append(checkpoint.progress_signature)

        assert operation_signatures[0] != operation_signatures[1]
        assert len(set(operation_signatures[1:])) == 1
    finally:
        service.stop()


def test_cross_responsibility_wait_reference_is_damaged_not_waiting(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()

    def waiting_case(key: str):
        created = create_responsibility(service, key)
        checkpoint_result, checkpoint = service.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=created.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key=f"{key}:checkpoint",
            summary="The responsibility has its own wait checkpoint.",
        )
        assert checkpoint_result.snapshot is not None
        entered, wait = service.responsibilities.enter_wait(
            created.responsibility_id,
            expected_revision=checkpoint_result.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key=f"{key}:wait",
            kind=ResponsibilityWaitKind.USER,
            owner_module="tests.responsibility_safety",
            expected_receipt_kind="safety.receipt",
            resume_summary="Resume only from this responsibility's wait.",
            checkpoint_id=checkpoint.checkpoint_id,
        )
        assert entered.snapshot is not None
        return entered.snapshot, wait

    left, _ = waiting_case("cross-wait:left")
    right, right_wait = waiting_case("cross-wait:right")
    service.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    codec = PayloadCodec()
    with sqlite3.connect(database_path) as connection:
        connection.row_factory = sqlite3.Row
        row = connection.execute(
            "SELECT * FROM responsibilities WHERE responsibility_id = ?",
            (left.responsibility_id,),
        ).fetchone()
        payload = codec.decode(
            codec=str(row["payload_codec"]),
            payload=bytes(row["payload"]),
            sha256=str(row["payload_sha256"]),
        )
        payload["active_wait_id"] = right_wait.wait_id
        encoded = codec.encode(payload)
        connection.execute(
            """
            UPDATE responsibilities
            SET active_wait_id = ?, payload_codec = ?, payload = ?,
                payload_sha256 = ?, payload_bytes = ?
            WHERE responsibility_id = ?
            """,
            (
                right_wait.wait_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                left.responsibility_id,
            ),
        )
        connection.commit()

    recovered = service_for(tmp_path)
    recovered.start()
    try:
        recovery = recovered.responsibilities.recovery
        assert recovery is not None
        assert left.responsibility_id in recovery.damaged
        assert left.responsibility_id not in recovery.waiting
        assert right.responsibility_id in recovery.waiting
        with pytest.raises(HubRuntimeError) as captured:
            recovered.responsibilities.get(left.responsibility_id)
        assert captured.value.code == HUB_RESPONSIBILITY_CORRUPTED
        page = recovered.responsibilities.page(limit=200)
        assert any(
            isinstance(item, ResponsibilityDamageDescriptor)
            and item.responsibility_id == left.responsibility_id
            for item in page.items
        )
    finally:
        recovered.stop()


def test_checkpoint_history_gap_and_wait_payload_identity_are_damaged(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    history = create_responsibility(service, "history-gap")
    first_result, first_checkpoint = service.responsibilities.record_checkpoint(
        history.responsibility_id,
        expected_revision=history.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key="history-gap:first",
        summary="The first checkpoint must remain in history.",
    )
    assert first_result.snapshot is not None
    second_result, _ = service.responsibilities.record_checkpoint(
        history.responsibility_id,
        expected_revision=first_result.snapshot.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key="history-gap:second",
        summary="The second checkpoint does not replace the first.",
    )
    assert second_result.snapshot is not None

    wait_owner = create_responsibility(service, "wait-payload-identity")
    wait_checkpoint_result, wait_checkpoint = (
        service.responsibilities.record_checkpoint(
            wait_owner.responsibility_id,
            expected_revision=wait_owner.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key="wait-payload-identity:checkpoint",
            summary="The wait row and payload must share one identity.",
        )
    )
    assert wait_checkpoint_result.snapshot is not None
    wait_result, wait = service.responsibilities.enter_wait(
        wait_owner.responsibility_id,
        expected_revision=wait_checkpoint_result.snapshot.revision,
        producer_id="tests.responsibility_safety",
        idempotency_key="wait-payload-identity:wait",
        kind=ResponsibilityWaitKind.USER,
        owner_module="tests.responsibility_safety",
        expected_receipt_kind="safety.receipt",
        resume_summary="Resume from the exact wait identity.",
        checkpoint_id=wait_checkpoint.checkpoint_id,
    )
    assert wait_result.snapshot is not None
    service.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    codec = PayloadCodec()
    with sqlite3.connect(database_path) as connection:
        connection.row_factory = sqlite3.Row
        connection.execute(
            "DELETE FROM responsibility_checkpoints WHERE checkpoint_id = ?",
            (first_checkpoint.checkpoint_id,),
        )
        row = connection.execute(
            "SELECT * FROM responsibility_waits WHERE wait_id = ?",
            (wait.wait_id,),
        ).fetchone()
        payload = codec.decode(
            codec=str(row["payload_codec"]),
            payload=bytes(row["payload"]),
            sha256=str(row["payload_sha256"]),
        )
        payload["wait_id"] = "rwait_" + "f" * 32
        encoded = codec.encode(payload)
        connection.execute(
            """
            UPDATE responsibility_waits
            SET payload_codec = ?, payload = ?, payload_sha256 = ?, payload_bytes = ?
            WHERE wait_id = ?
            """,
            (
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                wait.wait_id,
            ),
        )
        connection.commit()

    recovered = service_for(tmp_path)
    recovered.start()
    try:
        recovery = recovered.responsibilities.recovery
        assert recovery is not None
        assert history.responsibility_id in recovery.damaged
        assert wait_owner.responsibility_id in recovery.damaged
        assert history.responsibility_id not in recovery.runnable
        assert wait_owner.responsibility_id not in recovery.waiting
        with pytest.raises(HubRuntimeError) as captured:
            recovered.responsibilities.get_wait(wait.wait_id)
        assert captured.value.code == HUB_RESPONSIBILITY_CORRUPTED
    finally:
        recovered.stop()


@pytest.mark.parametrize("wait_kind", tuple(ResponsibilityWaitKind))
def test_wait_subject_and_future_not_before_reject_for_every_wait_kind(
    tmp_path,
    wait_kind: ResponsibilityWaitKind,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        expected_subject = reference(f"subject:{wait_kind.value}")
        wrong_subject = reference(f"wrong-subject:{wait_kind.value}")
        subject_owner = "tests.responsibility_safety"

        subject_case = create_responsibility(
            service,
            f"wait-subject:{wait_kind.value}",
        )
        subject_checkpoint_result, subject_checkpoint = (
            service.responsibilities.record_checkpoint(
                subject_case.responsibility_id,
                expected_revision=subject_case.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"wait-subject:{wait_kind.value}:checkpoint",
                summary="The subject-bound wait has a durable checkpoint.",
            )
        )
        subject_entered, subject_wait = service.responsibilities.enter_wait(
            subject_case.responsibility_id,
            expected_revision=subject_checkpoint_result.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key=f"wait-subject:{wait_kind.value}:enter",
            kind=wait_kind,
            owner_module=subject_owner,
            expected_receipt_kind="safety.receipt",
            resume_summary="Resume after the exact subject receipt.",
            checkpoint_id=subject_checkpoint.checkpoint_id,
            subject_reference=expected_subject,
            not_before=(
                utc_now() - timedelta(seconds=1)
                if wait_kind == ResponsibilityWaitKind.TIME
                else None
            ),
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.close_wait(
                subject_case.responsibility_id,
                subject_wait.wait_id,
                expected_revision=subject_entered.snapshot.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"wait-subject:{wait_kind.value}:wrong-subject",
                receipt_kind="safety.receipt",
                receipt_reference=evidence(f"subject-receipt:{wait_kind.value}"),
                subject_reference=wrong_subject,
            )
        assert captured.value.code == HUB_RESPONSIBILITY_WAIT_MISMATCH

        future_case = create_responsibility(
            service,
            f"wait-future:{wait_kind.value}",
        )
        future_checkpoint_result, future_checkpoint = (
            service.responsibilities.record_checkpoint(
                future_case.responsibility_id,
                expected_revision=future_case.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"wait-future:{wait_kind.value}:checkpoint",
                summary="The future wait has a durable checkpoint.",
            )
        )
        future_entered, future_wait = service.responsibilities.enter_wait(
            future_case.responsibility_id,
            expected_revision=future_checkpoint_result.snapshot.revision,
            producer_id="tests.responsibility_safety",
            idempotency_key=f"wait-future:{wait_kind.value}:enter",
            kind=wait_kind,
            owner_module=subject_owner,
            expected_receipt_kind="safety.receipt",
            resume_summary="Resume after the future boundary.",
            checkpoint_id=future_checkpoint.checkpoint_id,
            subject_reference=expected_subject,
            not_before=utc_now() + timedelta(hours=1),
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.close_wait(
                future_case.responsibility_id,
                future_wait.wait_id,
                expected_revision=future_entered.snapshot.revision,
                producer_id="tests.responsibility_safety",
                idempotency_key=f"wait-future:{wait_kind.value}:too-early",
                receipt_kind="safety.receipt",
                receipt_reference=evidence(f"future-receipt:{wait_kind.value}"),
                subject_reference=expected_subject,
            )
        assert captured.value.code == HUB_RESPONSIBILITY_WAIT_MISMATCH
    finally:
        service.stop()


def test_non_integer_revision_damage_isolated_from_healthy_page_rows(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    damaged = create_responsibility(service, "page-damaged")
    healthy = create_responsibility(service, "page-healthy")
    service.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    with sqlite3.connect(database_path) as connection:
        connection.execute(
            "UPDATE responsibilities SET revision = ? WHERE responsibility_id = ?",
            ("not-an-integer", damaged.responsibility_id),
        )
        connection.commit()

    recovered = service_for(tmp_path)
    recovered.start()
    try:
        page = recovered.responsibilities.page(limit=200)
        healthy_items = [
            item
            for item in page.items
            if getattr(item, "responsibility_id", None) == healthy.responsibility_id
        ]
        damaged_items = [
            item
            for item in page.items
            if isinstance(item, ResponsibilityDamageDescriptor)
            and item.responsibility_id == damaged.responsibility_id
        ]
        assert len(healthy_items) == 1
        assert len(damaged_items) == 1
        assert damaged_items[0].revision_hint is None
    finally:
        recovered.stop()
