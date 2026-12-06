from __future__ import annotations

import pytest

from core.beichen_hub import (
    HubRuntimeError,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import utc_now
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import (
    BudgetDimension,
    BudgetOwnerKind,
    BudgetRenewalOutcome,
    BudgetRenewalRequest,
    BudgetReservationState,
    CriterionProgress,
)
from core.beichen_hub.responsibility.errors import (
    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
    HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
    HUB_RESPONSIBILITY_NOT_FOUND,
)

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


def register_run(service: RuntimeStateService, key: str):
    event = message_event(key)
    result = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    service.run_repository.claim_for_execution(
        result.run_id,
        generation=1,
        lease_id=f"{result.run_id}:budget-lease",
    )
    return event, result.run_id


def request(
    account_id: str,
    run_id: str,
    *,
    progress_signature: str,
    requested=None,
    checkpoint_id: str | None = None,
    requires_user_approval: bool = False,
    has_uncertain_effect: bool = False,
) -> BudgetRenewalRequest:
    return BudgetRenewalRequest(
        account_id=account_id,
        run_id=run_id,
        checkpoint_id=checkpoint_id,
        requested=requested
        or {BudgetDimension.MODEL_INVOCATIONS: 2},
        progress_signature=progress_signature,
        progress_summary="The bounded budget request reports observable progress.",
        requires_user_approval=requires_user_approval,
        has_uncertain_effect=has_uncertain_effect,
        created_at=utc_now(),
    )


def test_standalone_and_responsibility_budgets_reconcile_all_reservation_states(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        _, standalone_run = register_run(service, "budget:standalone:run")
        ensured = service.responsibilities.ensure_run_budget(
            standalone_run,
            producer_id="tests.budget",
            idempotency_key="budget:standalone:ensure",
        )
        assert ensured.grant is not None
        assert ensured.account.owner_kind == BudgetOwnerKind.RUN
        replayed = service.responsibilities.ensure_run_budget(
            standalone_run,
            producer_id="tests.budget",
            idempotency_key="budget:standalone:ensure",
        )
        assert replayed.duplicate is True
        assert replayed.account.account_id == ensured.account.account_id
        assert replayed.grant is not None
        assert replayed.grant.grant_id == ensured.grant.grant_id

        reserved = service.responsibilities.reserve_budget(
            ensured.account.account_id,
            ensured.grant.grant_id,
            standalone_run,
            producer_id="tests.budget",
            idempotency_key="budget:reserve:settle",
            operation_fingerprint="1" * 64,
            requested={BudgetDimension.MODEL_INVOCATIONS: 2},
        )
        assert reserved.reservation is not None
        assert reserved.reservation.status == BudgetReservationState.RESERVED
        assert reserved.account.reserved[BudgetDimension.MODEL_INVOCATIONS] == 2
        reservation_replay = service.responsibilities.reserve_budget(
            ensured.account.account_id,
            ensured.grant.grant_id,
            standalone_run,
            producer_id="tests.budget",
            idempotency_key="budget:reserve:settle",
            operation_fingerprint="1" * 64,
            requested={BudgetDimension.MODEL_INVOCATIONS: 2},
        )
        assert reservation_replay.duplicate is True

        settled = service.responsibilities.settle_budget(
            reserved.reservation.reservation_id,
            producer_id="tests.budget",
            idempotency_key="budget:settle",
            actual={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        assert settled.reservation is not None
        assert settled.reservation.status == BudgetReservationState.SETTLED
        assert settled.reservation.actual == {
            BudgetDimension.MODEL_INVOCATIONS: 1
        }
        assert settled.account.reserved == {}
        assert settled.account.consumed[BudgetDimension.MODEL_INVOCATIONS] == 1
        ledger_after_settle, _ = service.responsibilities.list_budget_ledger(
            ensured.account.account_id,
            limit=100,
        )
        settled_replay = service.responsibilities.settle_budget(
            reserved.reservation.reservation_id,
            producer_id="tests.budget",
            idempotency_key="budget:settle",
            actual={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        assert settled_replay.duplicate is True
        ledger_after_replay, _ = service.responsibilities.list_budget_ledger(
            ensured.account.account_id,
            limit=100,
        )
        assert len(ledger_after_replay) == len(ledger_after_settle)

        released = service.responsibilities.reserve_budget(
            ensured.account.account_id,
            ensured.grant.grant_id,
            standalone_run,
            producer_id="tests.budget",
            idempotency_key="budget:release:reserve",
            operation_fingerprint="2" * 64,
            requested={BudgetDimension.TOOL_CALLS: 1},
        )
        released_result = service.responsibilities.release_budget(
            released.reservation.reservation_id,
            producer_id="tests.budget",
            idempotency_key="budget:release",
        )
        assert released_result.reservation is not None
        assert released_result.reservation.status == BudgetReservationState.RELEASED
        assert released_result.account.reserved == {}

        uncertain = service.responsibilities.reserve_budget(
            ensured.account.account_id,
            ensured.grant.grant_id,
            standalone_run,
            producer_id="tests.budget",
            idempotency_key="budget:uncertain:reserve",
            operation_fingerprint="3" * 64,
            requested={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        uncertain_result = service.responsibilities.mark_budget_uncertain(
            uncertain.reservation.reservation_id,
            producer_id="tests.budget",
            idempotency_key="budget:uncertain",
        )
        assert uncertain_result.reservation is not None
        assert uncertain_result.reservation.status == BudgetReservationState.UNCERTAIN
        assert uncertain_result.account.reserved[BudgetDimension.MODEL_INVOCATIONS] == 1

        # A responsibility Run receives the same grant and ledger treatment as
        # a standalone Run, but its account is owned by the responsibility.
        _, responsibility_run_id = register_run(
            service,
            "budget:responsibility:run",
        )
        responsibility = service.responsibilities.create(
            producer_id="tests.budget",
            idempotency_key="budget:responsibility:create",
            title="Budget responsibility",
            summary="A responsibility budget owner.",
            goal_summary="Reconcile the responsibility budget.",
            criteria=(
                {
                    "criterion_id": "done",
                    "statement": "The budget responsibility is reconciled.",
                },
            ),
        )
        assert responsibility.snapshot is not None
        linked, responsibility_grant = service.responsibilities.attach_run(
            responsibility.snapshot.responsibility_id,
            responsibility_run_id,
            expected_revision=responsibility.snapshot.revision,
            producer_id="tests.budget",
            idempotency_key="budget:responsibility:attach",
        )
        responsibility_reserved = service.responsibilities.reserve_budget(
            responsibility_grant.account_id,
            responsibility_grant.grant_id,
            responsibility_run_id,
            producer_id="tests.budget",
            idempotency_key="budget:responsibility:reserve",
            operation_fingerprint="4" * 64,
            requested={BudgetDimension.TOOL_CALLS: 1},
        )
        assert responsibility_reserved.account.owner_kind == BudgetOwnerKind.RESPONSIBILITY
        assert responsibility_reserved.account.owner_id == (
            responsibility.snapshot.responsibility_id
        )
        responsibility_settled = service.responsibilities.settle_budget(
            responsibility_reserved.reservation.reservation_id,
            producer_id="tests.budget",
            idempotency_key="budget:responsibility:settle",
            actual={BudgetDimension.TOOL_CALLS: 1},
        )
        assert responsibility_settled.reservation.status == BudgetReservationState.SETTLED
        assert linked.snapshot is not None
    finally:
        service.stop()


def test_standalone_run_budget_adoption_preserves_usage_and_closes_source(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        _, run_id = register_run(service, "budget:adoption:run")
        standalone = service.responsibilities.ensure_run_budget(
            run_id,
            producer_id="tests.budget",
            idempotency_key="budget:adoption:ensure",
        )
        reservation = service.responsibilities.reserve_budget(
            standalone.account.account_id,
            standalone.grant.grant_id,
            run_id,
            producer_id="tests.budget",
            idempotency_key="budget:adoption:reserve",
            operation_fingerprint="9" * 64,
            requested={BudgetDimension.MODEL_INVOCATIONS: 2},
        )
        service.responsibilities.settle_budget(
            reservation.reservation.reservation_id,
            producer_id="tests.budget",
            idempotency_key="budget:adoption:settle",
            actual={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        responsibility = service.responsibilities.create(
            producer_id="tests.budget",
            idempotency_key="budget:adoption:create-responsibility",
            title="Adopted budget responsibility",
            summary="Preserve standalone usage during responsibility upgrade.",
            goal_summary="Continue without erasing the prior Run ledger.",
            criteria=(
                {
                    "criterion_id": "continued",
                    "statement": "The upgraded responsibility continues.",
                },
            ),
        ).snapshot
        adopted = service.responsibilities.adopt_run_budget(
            responsibility.responsibility_id,
            run_id,
            expected_revision=responsibility.revision,
            producer_id="tests.budget",
            idempotency_key="budget:adoption:adopt",
        )
        assert adopted.adoption is not None
        assert adopted.account.owner_kind == BudgetOwnerKind.RESPONSIBILITY
        assert adopted.account.consumed[BudgetDimension.MODEL_INVOCATIONS] == 1
        assert service.responsibilities.get_budget_adoption_for_run(run_id) == (
            adopted.adoption
        )

        replay = service.responsibilities.adopt_run_budget(
            responsibility.responsibility_id,
            run_id,
            expected_revision=responsibility.revision,
            producer_id="tests.budget",
            idempotency_key="budget:adoption:adopt",
        )
        assert replay.duplicate is True
        assert replay.adoption == adopted.adoption

        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.reserve_budget(
                standalone.account.account_id,
                standalone.grant.grant_id,
                run_id,
                producer_id="tests.budget",
                idempotency_key="budget:adoption:late-reserve",
                operation_fingerprint="8" * 64,
                requested={BudgetDimension.MODEL_INVOCATIONS: 1},
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT
    finally:
        service.stop()


def test_renewal_policy_covers_approved_partial_requires_user_and_fuses(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        _, approved_run = register_run(service, "renewal:approved:run")
        approved_budget = service.responsibilities.ensure_run_budget(
            approved_run,
            producer_id="tests.budget",
            idempotency_key="renewal:approved:budget",
        )
        approved = service.responsibilities.review_renewal(
            request(
                approved_budget.account.account_id,
                approved_run,
                progress_signature=service.responsibilities.budget_progress_signature(
                    approved_budget.account.account_id,
                    approved_run,
                ),
                requested={BudgetDimension.MODEL_INVOCATIONS: 2},
            ),
            producer_id="tests.budget",
            idempotency_key="renewal:approved",
        )
        assert approved.renewal_decision is not None
        assert approved.renewal_decision.outcome == BudgetRenewalOutcome.APPROVED
        assert approved.renewal_decision.approved == {
            BudgetDimension.MODEL_INVOCATIONS: 2
        }
        assert approved.grant is not None

        _, partial_run = register_run(service, "renewal:partial:run")
        partial_budget = service.responsibilities.ensure_run_budget(
            partial_run,
            producer_id="tests.budget",
            idempotency_key="renewal:partial:budget",
            hard_limits={BudgetDimension.MODEL_INVOCATIONS: 10},
        )
        assert partial_budget.grant is not None
        partial = service.responsibilities.review_renewal(
            request(
                partial_budget.account.account_id,
                partial_run,
                progress_signature=service.responsibilities.budget_progress_signature(
                    partial_budget.account.account_id,
                    partial_run,
                ),
                requested={BudgetDimension.MODEL_INVOCATIONS: 5},
            ),
            producer_id="tests.budget",
            idempotency_key="renewal:partial",
        )
        assert partial.renewal_decision is not None
        assert partial.renewal_decision.outcome == BudgetRenewalOutcome.PARTIALLY_APPROVED
        assert partial.renewal_decision.approved == {
            BudgetDimension.MODEL_INVOCATIONS: 2
        }

        _, user_run = register_run(service, "renewal:user:run")
        user_budget = service.responsibilities.ensure_run_budget(
            user_run,
            producer_id="tests.budget",
            idempotency_key="renewal:user:budget",
        )
        requires_user = service.responsibilities.review_renewal(
            request(
                user_budget.account.account_id,
                user_run,
                progress_signature=service.responsibilities.budget_progress_signature(
                    user_budget.account.account_id,
                    user_run,
                ),
                requires_user_approval=True,
            ),
            producer_id="tests.budget",
            idempotency_key="renewal:requires-user",
        )
        assert requires_user.renewal_decision is not None
        assert requires_user.renewal_decision.outcome == BudgetRenewalOutcome.REQUIRES_USER
        assert requires_user.grant is None

        _, fuse_run = register_run(service, "renewal:fuse:run")
        fuse_budget = service.responsibilities.ensure_run_budget(
            fuse_run,
            producer_id="tests.budget",
            idempotency_key="renewal:fuse:budget",
        )
        outcomes = []
        for index in range(4):
            decision = service.responsibilities.review_renewal(
                request(
                    fuse_budget.account.account_id,
                    fuse_run,
                    progress_signature=service.responsibilities.budget_progress_signature(
                        fuse_budget.account.account_id,
                        fuse_run,
                    ),
                    requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                ),
                producer_id="tests.budget",
                idempotency_key=f"renewal:fuse:{index}",
            )
            assert decision.renewal_decision is not None
            outcomes.append(decision.renewal_decision.outcome)
        assert outcomes == [
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.FUSED,
        ]
        assert decision.grant is None
        assert decision.account.no_progress_windows == 3
    finally:
        service.stop()


def test_uncertain_reservation_and_uncertain_effect_fuse_renewal(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        _, run_id = register_run(service, "renewal:uncertain:run")
        budget = service.responsibilities.ensure_run_budget(
            run_id,
            producer_id="tests.budget",
            idempotency_key="renewal:uncertain:budget",
        )
        reserved = service.responsibilities.reserve_budget(
            budget.account.account_id,
            budget.grant.grant_id,
            run_id,
            producer_id="tests.budget",
            idempotency_key="renewal:uncertain:reserve",
            operation_fingerprint="5" * 64,
            requested={BudgetDimension.TOOL_CALLS: 1},
        )
        uncertain = service.responsibilities.mark_budget_uncertain(
            reserved.reservation.reservation_id,
            producer_id="tests.budget",
            idempotency_key="renewal:uncertain:mark",
        )
        assert uncertain.reservation.status == BudgetReservationState.UNCERTAIN
        fused = service.responsibilities.review_renewal(
            request(
                budget.account.account_id,
                run_id,
                progress_signature=service.responsibilities.budget_progress_signature(
                    budget.account.account_id,
                    run_id,
                ),
            ),
            producer_id="tests.budget",
            idempotency_key="renewal:uncertain:review",
        )
        assert fused.renewal_decision is not None
        assert fused.renewal_decision.outcome == BudgetRenewalOutcome.FUSED
        assert fused.renewal_decision.reason_codes == ("uncertain_effect",)

        _, effect_run = register_run(service, "renewal:effect:run")
        effect_budget = service.responsibilities.ensure_run_budget(
            effect_run,
            producer_id="tests.budget",
            idempotency_key="renewal:effect:budget",
        )
        effect_fused = service.responsibilities.review_renewal(
            request(
                effect_budget.account.account_id,
                effect_run,
                progress_signature=service.responsibilities.budget_progress_signature(
                    effect_budget.account.account_id,
                    effect_run,
                ),
                has_uncertain_effect=True,
            ),
            producer_id="tests.budget",
            idempotency_key="renewal:effect:review",
        )
        assert effect_fused.renewal_decision is not None
        assert effect_fused.renewal_decision.outcome == BudgetRenewalOutcome.FUSED
    finally:
        service.stop()


def test_responsibility_renewal_uses_latest_checkpoint_progress(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        _, run_id = register_run(service, "renewal:responsibility:run")
        created = service.responsibilities.create(
            producer_id="tests.budget",
            idempotency_key="renewal:responsibility:create",
            title="Renewing responsibility",
            summary="A responsibility with checkpoint-bound renewal.",
            goal_summary="Make progress in bounded segments.",
            criteria=(
                {
                    "criterion_id": "done",
                    "statement": "A bounded segment is complete.",
                },
            ),
        )
        assert created.snapshot is not None
        linked, grant = service.responsibilities.attach_run(
            created.snapshot.responsibility_id,
            run_id,
            expected_revision=created.snapshot.revision,
            producer_id="tests.budget",
            idempotency_key="renewal:responsibility:attach",
        )
        checkpoint_result, checkpoint = service.responsibilities.record_checkpoint(
            created.snapshot.responsibility_id,
            expected_revision=linked.snapshot.revision,
            producer_id="tests.budget",
            idempotency_key="renewal:responsibility:checkpoint",
            summary="The latest checkpoint proves progress.",
            run_id=run_id,
            progress=("one segment",),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="The segment has progressed.",
                ),
            ),
        )
        assert checkpoint_result.snapshot is not None
        renewal = service.responsibilities.review_renewal(
            BudgetRenewalRequest(
                account_id=grant.account_id,
                run_id=run_id,
                checkpoint_id=checkpoint.checkpoint_id,
                requested={BudgetDimension.TOOL_CALLS: 1},
                progress_signature=checkpoint.progress_signature,
                progress_summary="The checkpoint has observable progress.",
            ),
            producer_id="tests.budget",
            idempotency_key="renewal:responsibility:review",
        )
        assert renewal.renewal_decision is not None
        assert renewal.renewal_decision.outcome == BudgetRenewalOutcome.APPROVED
        assert renewal.grant is not None
        assert renewal.account.granted[BudgetDimension.MODEL_INVOCATIONS] > 0
        # A separate responsibility grant cannot spend another grant's dimensions.
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.reserve_budget(
                grant.account_id, renewal.grant.grant_id, run_id,
                producer_id="tests.budget", idempotency_key="renewal:responsibility:cross-grant",
                operation_fingerprint="6" * 64, requested={BudgetDimension.MODEL_INVOCATIONS: 1},
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_EXHAUSTED
    finally:
        service.stop()


def test_renewal_owner_rejects_stale_checkpoint_and_unknown_account(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        _, run_id = register_run(service, "renewal:owner:run")
        budget = service.responsibilities.ensure_run_budget(
            run_id,
            producer_id="tests.budget",
            idempotency_key="renewal:owner:budget",
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.review_renewal(
                BudgetRenewalRequest(
                    account_id=budget.account.account_id,
                    run_id=run_id,
                    requested={BudgetDimension.MODEL_INVOCATIONS: 1},
                    progress_signature="1" * 64,
                    progress_summary="A standalone renewal cannot name a checkpoint.",
                    checkpoint_id="chk_" + "0" * 32,
                ),
                producer_id="tests.budget",
                idempotency_key="renewal:owner:bad-checkpoint",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT

        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.review_renewal(
                request(
                    "budget_" + "0" * 32,
                    run_id,
                    progress_signature="2" * 64,
                ),
                producer_id="tests.budget",
                idempotency_key="renewal:owner:unknown-account",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_NOT_FOUND
    finally:
        service.stop()


def _standalone_observer_storage_rows(service):
    tables = (
        "responsibility_budget_accounts", "responsibility_budget_grants",
        "responsibility_budget_reservations", "responsibility_budget_ledger",
        "responsibility_budget_renewals", "responsibility_budget_adoptions",
        "responsibility_run_links", "responsibility_commands",
    )
    return {table: tuple(tuple(row) for row in service._database.read_all(f"SELECT * FROM {table} ORDER BY 1"))
        for table in tables}


def test_standalone_budget_observer_reads_only_the_exact_existing_run_without_writes(tmp_path, monkeypatch) -> None:
    from unittest.mock import Mock

    service = service_for(tmp_path)
    service.start()
    try:
        _, first = register_run(service, "observer:exact:first")
        _, second = register_run(service, "observer:exact:second")
        _, without_account = register_run(service, "observer:exact:without-account")
        first_budget = service.responsibilities.ensure_run_budget(first, producer_id="tests.observer",
            idempotency_key="observer:exact:ensure-first", hard_limits={BudgetDimension.MODEL_INVOCATIONS: 6})
        second_budget = service.responsibilities.ensure_run_budget(second, producer_id="tests.observer",
            idempotency_key="observer:exact:ensure-second", hard_limits={BudgetDimension.MODEL_INVOCATIONS: 2})
        reserved = service.responsibilities.reserve_budget(first_budget.account.account_id, first_budget.grant.grant_id,
            first, producer_id="tests.observer", idempotency_key="observer:exact:reserve",
            operation_fingerprint="a" * 64, requested={BudgetDimension.MODEL_INVOCATIONS: 1})
        settled = service.responsibilities.settle_budget(reserved.reservation.reservation_id,
            producer_id="tests.observer", idempotency_key="observer:exact:settle",
            actual={BudgetDimension.MODEL_INVOCATIONS: 1})
        before = _standalone_observer_storage_rows(service)
        forbid_command = Mock(side_effect=AssertionError("read must not create a command receipt"))
        forbid_transaction = Mock(side_effect=AssertionError("read must not start a write transaction"))
        with monkeypatch.context() as patch:
            patch.setattr(service.responsibilities, "_execute_command", forbid_command)
            patch.setattr(service._database, "transaction", forbid_transaction)
            assert service.responsibilities.get_standalone_run_budget(first) == settled.account
            assert service.responsibilities.get_standalone_run_budget(second) == second_budget.account
            assert service.responsibilities.get_standalone_run_budget(without_account) is None
            assert service.responsibilities.get_standalone_run_budget("run_" + "0" * 32) is None
            assert service.responsibilities.get_standalone_run_budget(first) == settled.account
            forbid_command.assert_not_called()
            forbid_transaction.assert_not_called()
        assert _standalone_observer_storage_rows(service) == before
        assert settled.account.consumed[BudgetDimension.MODEL_INVOCATIONS] == 1
        assert second_budget.account.consumed == {}
    finally:
        service.stop()


@pytest.mark.parametrize("ownership", ["adopted", "responsibility-linked"])
def test_standalone_budget_observer_excludes_adopted_and_responsibility_owned_allowances(tmp_path, monkeypatch, ownership) -> None:
    from unittest.mock import Mock

    service = service_for(tmp_path)
    service.start()
    try:
        _, run_id = register_run(service, f"observer:{ownership}:run")
        standalone = None
        if ownership == "adopted":
            standalone = service.responsibilities.ensure_run_budget(run_id, producer_id="tests.observer",
                idempotency_key="observer:adopt:ensure")
            assert service.responsibilities.get_standalone_run_budget(run_id) == standalone.account
        responsibility = service.responsibilities.create(producer_id="tests.observer",
            idempotency_key=f"observer:{ownership}:create", title="Synthetic observer responsibility",
            summary="Read-only observer must not infer another budget owner.",
            goal_summary="Keep original budget ownership.",
            criteria=({"criterion_id": "done", "statement": "The observation is owner-bound."},)).snapshot
        if ownership == "adopted":
            adopted = service.responsibilities.adopt_run_budget(responsibility.responsibility_id, run_id,
                expected_revision=responsibility.revision, producer_id="tests.observer",
                idempotency_key="observer:adopt:adopt")
            assert adopted.adoption is not None
            assert service.responsibilities.get_budget_account(standalone.account.account_id) == standalone.account
            assert service.responsibilities.get_budget_adoption_for_run(run_id) == adopted.adoption
        else:
            _, grant = service.responsibilities.attach_run(responsibility.responsibility_id, run_id,
                expected_revision=responsibility.revision, producer_id="tests.observer",
                idempotency_key="observer:linked:attach")
            assert service.responsibilities.get_budget_account(grant.account_id).owner_kind == BudgetOwnerKind.RESPONSIBILITY
        before = _standalone_observer_storage_rows(service)
        forbid_write = Mock(side_effect=AssertionError("observer cannot re-adopt, grant or write a receipt"))
        with monkeypatch.context() as patch:
            patch.setattr(service.responsibilities, "_execute_command", forbid_write)
            patch.setattr(service._database, "transaction", forbid_write)
            assert service.responsibilities.get_standalone_run_budget(run_id) is None
            assert service.responsibilities.get_standalone_run_budget(responsibility.responsibility_id) is None
            forbid_write.assert_not_called()
        assert _standalone_observer_storage_rows(service) == before
    finally:
        service.stop()


@pytest.mark.parametrize("run_payload", [
    {"managed_child_binding": None},
    {"managed_child_binding": {"synthetic_legacy_marker": True}},
    {"managed_child_binding": False},
    ["synthetic-non-object-run-payload"],
])
def test_standalone_budget_observer_decodes_aliased_run_payload_not_account_payload(tmp_path, monkeypatch, run_payload) -> None:
    from unittest.mock import Mock
    from core.beichen_hub.xingshi_graph.codec import PayloadCodec

    service = service_for(tmp_path)
    service.start()
    try:
        _, run_id = register_run(service, "observer:payload-alias:run")
        budget = service.responsibilities.ensure_run_budget(run_id, producer_id="tests.observer",
            idempotency_key="observer:payload-alias:ensure")
        row = dict(service._database.read_one("SELECT * FROM responsibility_budget_accounts WHERE account_id = ?",
            (budget.account.account_id,)))
        # This synthetic read adapter models a legacy/incompatible join result;
        # it writes no managed binding or authority into the fixture database.
        encoded = PayloadCodec(compression_threshold_bytes=1).encode(run_payload)
        assert encoded.codec == "json+zlib"
        row.update(run_payload_codec=encoded.codec, run_payload=encoded.payload, run_payload_sha256=encoded.sha256)
        before = _standalone_observer_storage_rows(service)
        read = Mock(return_value=row)
        forbid_write = Mock(side_effect=AssertionError("observer must remain read-only on rejected Run payload"))
        with monkeypatch.context() as patch:
            patch.setattr(service._database, "read_one", read)
            patch.setattr(service._database, "transaction", forbid_write)
            observed = service.responsibilities.get_standalone_run_budget(run_id)
            assert observed == (budget.account if run_payload == {"managed_child_binding": None} else None)
            read.assert_called_once()
            assert read.call_args.args[1] == (BudgetOwnerKind.RUN.value, run_id)
            forbid_write.assert_not_called()
        assert _standalone_observer_storage_rows(service) == before
    finally:
        service.stop()
