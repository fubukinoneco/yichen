from __future__ import annotations

import sqlite3

import pytest

from core.beichen_hub import (
    HubRunStatus,
    HubRuntimeError,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import (
    HubResponse,
    HubResponseKind,
    ResponseTextItem,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    canonical_json_hash,
    new_invocation_id,
    new_tool_call_id,
    utc_now,
)
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import (
    BlockedProposal,
    BudgetDimension,
    BudgetRenewalOutcome,
    BudgetRenewalRequest,
    CriterionProgress,
    EvidenceReference,
    MigrationCandidateStatus,
    ResponsibilityDamageDescriptor,
    ResponsibilityStatus,
    ResponsibilityWaitKind,
    StableObjectReference,
    SuccessCriterion,
)
from core.beichen_hub.responsibility.errors import (
    HUB_RESPONSIBILITY_CORRUPTED,
)
from core.beichen_hub.responsibility.schema import (
    RESPONSIBILITY_MIGRATION_FROM_V5,
    RESPONSIBILITY_MIGRATION_FROM_V6,
    RESPONSIBILITY_MIGRATION_FROM_V7,
    RESPONSIBILITY_SCHEMA_SQL,
)
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase

from .runtime_factories import message_event


def service_for(
    tmp_path,
    *,
    responsibility_config: ResponsibilityConfig | None = None,
) -> RuntimeStateService:
    return RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path)),
        responsibility_config=responsibility_config,
    )


def reference(reference_id: str) -> StableObjectReference:
    return StableObjectReference(
        owner_module="tests.beichen_hub",
        reference_kind="legacy-fixture",
        reference_id=reference_id,
    )


def evidence(reference_id: str) -> EvidenceReference:
    return EvidenceReference(
        owner_module="tests.beichen_hub",
        reference_kind="recovery-artifact",
        reference_id=reference_id,
        content_sha256="1" * 64,
        reader_capability="tests.read_recovery_artifact",
    )


def register_run(service: RuntimeStateService, key: str):
    event = message_event(key)
    result = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    return event, result.run_id


def start_run(service: RuntimeStateService, run_id: str) -> None:
    service.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=f"{run_id}:recovery-budget-lease",
    )


def create_responsibility(service: RuntimeStateService, key: str):
    result = service.responsibilities.create(
        producer_id="tests.recovery",
        idempotency_key=f"{key}:create",
        title=f"Recovery responsibility {key}",
        summary="A responsibility used to test recovery classification.",
        goal_summary="Classify this responsibility after startup.",
        criteria=(
            SuccessCriterion(
                criterion_id="done",
                statement="The recovery fixture is classified.",
            ),
        ),
    )
    assert result.snapshot is not None
    return result.snapshot


def terminalize_run(service: RuntimeStateService, run_id: str) -> None:
    lease_id = f"{run_id}:recovery-lease"
    claimed = service.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=lease_id,
    )
    state = claimed.state.transition(HubRunStatus.COMPLETED)
    service.run_repository.replace_state(
        run_id,
        expected_revision=claimed.state.revision,
        state=state,
        generation=1,
        lease_id=lease_id,
    )


def table_rows(path, table: str) -> list[tuple]:
    connection = sqlite3.connect(path)
    try:
        return [
            tuple(row)
            for row in connection.execute(
                f"SELECT * FROM {table} ORDER BY 1"
            ).fetchall()
        ]
    finally:
        connection.close()


def drop_responsibility_tables(connection: sqlite3.Connection) -> None:
    for table in (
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
        "responsibility_goals",
        "responsibility_revisions",
        "responsibility_conflicts",
        "responsibility_commands",
        "responsibilities",
    ):
        connection.execute(f"DROP TABLE IF EXISTS {table}")


def test_responsibility_v5_to_v8_migrations_preserve_unrelated_runtime_rows(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    event, run_id = register_run(service, "migration:legacy-run")

    session_lease = service.agent_sessions.acquire(
        run_id=run_id,
        root_event_id=event.event_id,
        generation=1,
    )
    service.agent_sessions.release(session_lease)

    arguments = {"query": "legacy"}
    tool_request = ToolExecutionRequest(
        run_id=run_id,
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        item_index=0,
        capability_id="legacy.lookup",
        llm_name="legacy-model",
        arguments=arguments,
        arguments_hash=canonical_json_hash(arguments),
        catalog_generation=1,
        catalog_hash="2" * 64,
        runtime_generation=1,
    )
    service.tool_executions.reserve(tool_request)
    now = utc_now()
    service.tool_executions.complete(
        tool_request,
        ToolExecutionResult(
            execution_id=tool_request.execution_id,
            run_id=run_id,
            invocation_id=tool_request.invocation_id,
            tool_call_id=tool_request.tool_call_id,
            item_index=tool_request.item_index,
            capability_id=tool_request.capability_id,
            llm_name=tool_request.llm_name,
            status=ToolExecutionStatus.SUCCEEDED,
            output={"legacy": True},
            catalog_generation=tool_request.catalog_generation,
            catalog_hash=tool_request.catalog_hash,
            started_at=now,
            finished_at=now,
        ),
    )
    response = HubResponse(
        run_id=run_id,
        inbound_event_id=event.event_id,
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=event.reply_target,
        items=[ResponseTextItem(text="legacy response")],
    )
    service.response_outbox.enqueue(response, emission_key="legacy:response")
    service.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    old_tables = (
        "runs",
        "inbound_events",
        "agent_sessions",
        "tool_executions",
        "response_outbox",
    )
    before = {table: table_rows(database_path, table) for table in old_tables}
    connection = sqlite3.connect(database_path)
    try:
        drop_responsibility_tables(connection)
        connection.execute(
            "UPDATE schema_meta SET value = '5' WHERE key = 'schema_version'"
        )
        connection.commit()
    finally:
        connection.close()

    # This fixture removes only M02 tables, not every later runtime column.
    # Exercise its actual v5-v8 migrations rather than pretending it is a v5 database.
    migrated = SQLiteDatabase(
        database_path,
        schema_name="runtime_state",
        supported_schema_version=8,
        schema_sql=RESPONSIBILITY_SCHEMA_SQL,
        busy_timeout_ms=5_000,
        migrations={
            5: RESPONSIBILITY_MIGRATION_FROM_V5,
            6: RESPONSIBILITY_MIGRATION_FROM_V6,
            7: RESPONSIBILITY_MIGRATION_FROM_V7,
        },
    )
    migrated.start()
    try:
        assert table_rows(database_path, "schema_meta")[-1][-1] == "8"
        after = {table: table_rows(database_path, table) for table in old_tables}
        assert after == before
        health = migrated.health(table_counts=("responsibilities", "responsibility_goals"))
        assert health["row_counts"]["responsibilities"] == 0
        assert health["row_counts"]["responsibility_goals"] == 0
    finally:
        migrated.stop()


def test_run_crash_fuse_uses_responsibility_local_configuration(tmp_path) -> None:
    service = service_for(
        tmp_path,
        responsibility_config=ResponsibilityConfig(crash_loop_fuse_count=1),
    )
    service.start()
    try:
        _, run_id = register_run(service, "recovery:configured-fuse")
        service.run_repository.claim_for_execution(
            run_id,
            generation=1,
            lease_id="configured-fuse:first",
        )
        assert service.run_repository.recover_runnable()[0].crash_recovery_count == 1
        service.run_repository.claim_for_execution(
            run_id,
            generation=2,
            lease_id="configured-fuse:second",
        )
        assert service.run_repository.recover_runnable() == []
        terminal = service.run_repository.get(run_id)
        assert terminal.state.status == HubRunStatus.CANCELLED
        assert terminal.crash_recovery_count == 2
    finally:
        service.stop()


def test_startup_recovery_classifies_states_and_isolates_damaged_responsibility(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    runnable = create_responsibility(service, "runnable")

    waiting = create_responsibility(service, "waiting")
    waiting_checkpoint_result, waiting_checkpoint = service.responsibilities.record_checkpoint(
        waiting.responsibility_id,
        expected_revision=waiting.revision,
        producer_id="tests.recovery",
        idempotency_key="waiting:checkpoint",
        summary="Waiting has a durable checkpoint.",
    )
    waiting_result, _ = service.responsibilities.enter_wait(
        waiting.responsibility_id,
        expected_revision=waiting_checkpoint_result.snapshot.revision,
        producer_id="tests.recovery",
        idempotency_key="waiting:enter",
        kind=ResponsibilityWaitKind.USER,
        owner_module="tests.recovery",
        expected_receipt_kind="recovery.receipt",
        resume_summary="Resume when the recovery receipt arrives.",
        checkpoint_id=waiting_checkpoint.checkpoint_id,
    )
    assert waiting_result.snapshot is not None

    paused = create_responsibility(service, "paused")
    paused_result = service.responsibilities.pause(
        paused.responsibility_id,
        expected_revision=paused.revision,
        producer_id="tests.recovery",
        idempotency_key="paused:pause",
        reason="Paused for startup recovery.",
    )
    assert paused_result.snapshot is not None

    blocked = create_responsibility(service, "blocked")
    blocked_checkpoint_result, blocked_checkpoint = service.responsibilities.record_checkpoint(
        blocked.responsibility_id,
        expected_revision=blocked.revision,
        producer_id="tests.recovery",
        idempotency_key="blocked:checkpoint",
        summary="Blocked has a durable checkpoint.",
        evidence_references=(evidence("blocked"),),
    )
    blocked_result = service.responsibilities.mark_blocked(
        BlockedProposal(
            responsibility_id=blocked.responsibility_id,
            expected_revision=blocked_checkpoint_result.snapshot.revision,
            checkpoint_id=blocked_checkpoint.checkpoint_id,
            blocker="The recovery fixture is unavailable.",
            attempted_paths=("Tried the fixture path.",),
            evidence_references=(evidence("blocked"),),
            resume_condition="Restore the fixture.",
            user_explanation="The fixture must be restored by the operator.",
        ),
        producer_id="tests.recovery",
        idempotency_key="blocked:mark",
    )
    assert blocked_result.snapshot is not None

    mismatch = create_responsibility(service, "mismatch")
    _, mismatch_run = register_run(service, "mismatch:run")
    mismatch_link, _ = service.responsibilities.attach_run(
        mismatch.responsibility_id,
        mismatch_run,
        expected_revision=mismatch.revision,
        producer_id="tests.recovery",
        idempotency_key="mismatch:attach",
    )
    mismatch_checkpoint_result, _ = service.responsibilities.record_checkpoint(
        mismatch.responsibility_id,
        expected_revision=mismatch_link.snapshot.revision,
        producer_id="tests.recovery",
        idempotency_key="mismatch:checkpoint",
        summary="The active Run has a checkpoint.",
        run_id=mismatch_run,
        progress=("progress before crash",),
        criterion_progress=(
            CriterionProgress(
                criterion_id="done",
                summary="Progress was observed before the crash.",
            ),
        ),
    )
    assert mismatch_checkpoint_result.snapshot is not None
    terminalize_run(service, mismatch_run)

    _, uncertain_run = register_run(service, "uncertain:run")
    start_run(service, uncertain_run)
    uncertain_budget = service.responsibilities.ensure_run_budget(
        uncertain_run,
        producer_id="tests.recovery",
        idempotency_key="uncertain:budget",
    )
    uncertain_reservation = service.responsibilities.reserve_budget(
        uncertain_budget.account.account_id,
        uncertain_budget.grant.grant_id,
        uncertain_run,
        producer_id="tests.recovery",
        idempotency_key="uncertain:reserve",
        operation_fingerprint="3" * 64,
        requested={BudgetDimension.TOOL_CALLS: 1},
    )
    assert uncertain_reservation.reservation is not None

    damaged = create_responsibility(service, "damaged")
    service.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(database_path)
    try:
        connection.execute(
            "UPDATE responsibilities SET payload = ? WHERE responsibility_id = ?",
            (b"not-a-responsibility-payload", damaged.responsibility_id),
        )
        connection.commit()
    finally:
        connection.close()

    recovered = service_for(tmp_path)
    recovered.start()
    try:
        recovery = recovered.responsibilities.recovery
        assert recovery is not None
        assert runnable.responsibility_id in recovery.runnable
        assert waiting.responsibility_id in recovery.waiting
        assert paused.responsibility_id in recovery.paused
        assert blocked.responsibility_id in recovery.blocked
        assert mismatch.responsibility_id in recovery.active_run_mismatches
        assert uncertain_reservation.reservation.reservation_id in (
            recovery.uncertain_reservations
        )
        assert damaged.responsibility_id in recovery.damaged

        assert recovered.responsibilities.get(runnable.responsibility_id).status == (
            ResponsibilityStatus.ACTIVE
        )
        with pytest.raises(HubRuntimeError) as captured:
            recovered.responsibilities.get(damaged.responsibility_id)
        assert captured.value.code == HUB_RESPONSIBILITY_CORRUPTED
        page = recovered.responsibilities.page(limit=200)
        damage_rows = [
            item
            for item in page.items
            if isinstance(item, ResponsibilityDamageDescriptor)
        ]
        assert [item.responsibility_id for item in damage_rows] == [
            damaged.responsibility_id
        ]
        assert recovered.responsibilities.get_budget_reservation(
            uncertain_reservation.reservation.reservation_id
        ).status.value == "uncertain"
        assert recovered.responsibilities.health().status == "degraded"
    finally:
        recovered.stop()


def test_startup_isolates_damaged_budget_reservation_without_releasing_it(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    _, run_id = register_run(service, "recovery:damaged-budget:run")
    start_run(service, run_id)
    budget = service.responsibilities.ensure_run_budget(
        run_id,
        producer_id="tests.recovery",
        idempotency_key="damaged-budget:ensure",
    )
    reservation = service.responsibilities.reserve_budget(
        budget.account.account_id,
        budget.grant.grant_id,
        run_id,
        producer_id="tests.recovery",
        idempotency_key="damaged-budget:reserve",
        operation_fingerprint="7" * 64,
        requested={BudgetDimension.TOOL_CALLS: 1},
    ).reservation
    service.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    with sqlite3.connect(database_path) as connection:
        connection.execute(
            """
            UPDATE responsibility_budget_reservations SET payload = ?
            WHERE reservation_id = ?
            """,
            (b"damaged-budget-payload", reservation.reservation_id),
        )

    recovered = service_for(tmp_path)
    recovered.start()
    try:
        recovery = recovered.responsibilities.recovery
        assert recovery is not None
        assert reservation.reservation_id in recovery.damaged_budget_records
        assert reservation.reservation_id not in recovery.uncertain_reservations
        account = recovered.responsibilities.get_budget_account(
            budget.account.account_id
        )
        assert account.reserved[BudgetDimension.TOOL_CALLS] == 1
        assert recovered.responsibilities.health().status == "degraded"
    finally:
        recovered.stop()


def test_migration_candidates_stay_candidates_and_public_history_is_paginated(
    tmp_path,
) -> None:
    service = service_for(
        tmp_path,
        responsibility_config=ResponsibilityConfig(
            default_page_size=2,
            max_page_size=3,
        ),
    )
    service.start()
    try:
        candidates = []
        for index in range(2):
            added = service.responsibilities.add_migration_candidate(
                producer_id="tests.recovery",
                idempotency_key=f"candidate:{index}",
                source_reference=reference(f"legacy-{index}"),
                reason="A legacy record may represent a durable commitment.",
                proposed_title=f"Candidate {index}",
                proposed_goal="Review this candidate before creating responsibility state.",
            )
            candidates.append(added.candidate)
        candidate_page, candidate_cursor = service.responsibilities.list_migration_candidates(
            limit=1
        )
        assert len(candidate_page) == 1
        assert candidate_cursor is not None
        next_candidates, next_cursor = service.responsibilities.list_migration_candidates(
            cursor=candidate_cursor,
            limit=1,
        )
        assert next_cursor is None
        assert {item.candidate_id for item in candidate_page + next_candidates} == {
            item.candidate_id for item in candidates
        }
        accepted = service.responsibilities.review_migration_candidate(
            candidates[0].candidate_id,
            producer_id="tests.recovery",
            idempotency_key="candidate:accept",
            status=MigrationCandidateStatus.ACCEPTED,
            review_reference=reference("review-0"),
        )
        assert accepted.candidate.status == MigrationCandidateStatus.ACCEPTED
        assert all(
            candidate_id not in {
                item.responsibility_id
                for item in service.responsibilities.page(limit=200).items
                if hasattr(item, "responsibility_id")
            }
            for candidate_id in (candidate.candidate_id for candidate in candidates)
        )

        responsibilities = [
            create_responsibility(service, f"pagination:{index}")
            for index in range(5)
        ]
        first_page = service.responsibilities.page(limit=2)
        assert len(first_page.items) == 2
        assert first_page.has_more is True
        assert first_page.next_cursor is not None
        second_page = service.responsibilities.page(
            cursor=first_page.next_cursor,
            limit=2,
        )
        assert len(second_page.items) == 2
        assert second_page.has_more is True
        assert second_page.next_cursor is not None
        third_page = service.responsibilities.page(
            cursor=second_page.next_cursor,
            limit=2,
        )
        assert len(third_page.items) >= 1
        assert third_page.has_more is False
        all_ids = {
            item.responsibility_id
            for page in (first_page, second_page, third_page)
            for item in page.items
        }
        assert all_ids == {item.responsibility_id for item in responsibilities}

        history = responsibilities[0]
        current = history
        for index in range(3):
            result, _ = service.responsibilities.record_checkpoint(
                history.responsibility_id,
                expected_revision=current.revision,
                producer_id="tests.recovery",
                idempotency_key=f"history:checkpoint:{index}",
                summary=f"History checkpoint {index}.",
                progress=(f"step {index}",),
            )
            assert result.snapshot is not None
            current = result.snapshot
        checkpoints, checkpoint_cursor = service.responsibilities.list_checkpoints(
            history.responsibility_id,
            limit=2,
        )
        assert tuple(item.sequence for item in checkpoints) == (1, 2)
        assert checkpoint_cursor == 2
        last_checkpoints, last_cursor = service.responsibilities.list_checkpoints(
            history.responsibility_id,
            after_sequence=checkpoint_cursor,
            limit=2,
        )
        assert tuple(item.sequence for item in last_checkpoints) == (3,)
        assert last_cursor is None

        revisions, revision_cursor = service.responsibilities.list_revisions(
            history.responsibility_id,
            limit=2,
        )
        assert len(revisions) == 2
        assert revision_cursor == 2
        tail_revisions, tail_cursor = service.responsibilities.list_revisions(
            history.responsibility_id,
            after_revision=revision_cursor,
            limit=10,
        )
        assert [record.revision for record in revisions + tail_revisions] == [
            1,
            2,
            3,
            4,
        ]
        assert tail_cursor is None

        _, standalone_run = register_run(service, "pagination:budget:run")
        start_run(service, standalone_run)
        budget = service.responsibilities.ensure_run_budget(
            standalone_run,
            producer_id="tests.recovery",
            idempotency_key="pagination:budget:ensure",
        )
        renewal = service.responsibilities.review_renewal(
            BudgetRenewalRequest(
                account_id=budget.account.account_id,
                run_id=standalone_run,
                requested={BudgetDimension.TOOL_CALLS: 1},
                progress_signature=service.responsibilities.budget_progress_signature(
                    budget.account.account_id,
                    standalone_run,
                ),
                progress_summary="One more bounded budget page.",
            ),
            producer_id="tests.recovery",
            idempotency_key="pagination:budget:renewal",
        )
        assert renewal.renewal_decision is not None
        assert renewal.renewal_decision.outcome == BudgetRenewalOutcome.APPROVED
        grants, grant_cursor = service.responsibilities.list_budget_grants(
            budget.account.account_id,
            limit=1,
        )
        assert len(grants) == 1
        assert grant_cursor is not None
        remaining_grants, remaining_cursor = service.responsibilities.list_budget_grants(
            budget.account.account_id,
            cursor=grant_cursor,
            limit=1,
        )
        assert len(remaining_grants) == 1
        assert remaining_cursor is None
    finally:
        service.stop()
