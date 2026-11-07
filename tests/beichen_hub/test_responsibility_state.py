from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from datetime import timedelta
from threading import Barrier

import pytest
from pydantic import ValidationError

from core.beichen_hub import (
    HubRunStatus,
    HubRuntimeError,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import utc_now
from core.beichen_hub.responsibility.contracts import (
    BlockedProposal,
    CompletionProposal,
    CriterionProgress,
    CriterionSatisfaction,
    EffectReference,
    EffectState,
    ResponsibilityStatus,
    ResponsibilityWaitKind,
    StableObjectReference,
    SuccessCriterion,
    EvidenceReference,
)
from core.beichen_hub.responsibility.errors import (
    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
    HUB_RESPONSIBILITY_CONFLICT,
    HUB_RESPONSIBILITY_IDEMPOTENCY_CONFLICT,
    HUB_RESPONSIBILITY_INVALID_TRANSITION,
    HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
    HUB_RESPONSIBILITY_RUN_CONFLICT,
    HUB_RESPONSIBILITY_WAIT_MISMATCH,
)

from .runtime_factories import message_event


def service_for(
    tmp_path,
    *,
    responsibility_config=None,
) -> RuntimeStateService:
    return RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path)),
        responsibility_config=responsibility_config,
    )


def reference(reference_id: str = "source-1") -> StableObjectReference:
    return StableObjectReference(
        owner_module="tests.beichen_hub",
        reference_kind="fixture",
        reference_id=reference_id,
    )


def evidence(reference_id: str = "evidence-1") -> EvidenceReference:
    return EvidenceReference(
        owner_module="tests.beichen_hub",
        reference_kind="artifact",
        reference_id=reference_id,
        content_sha256="0" * 64,
        reader_capability="tests.read_fixture",
    )


def criterion(
    criterion_id: str = "done",
    *,
    user_acceptance_required: bool = False,
) -> SuccessCriterion:
    return SuccessCriterion(
        criterion_id=criterion_id,
        statement=f"The {criterion_id} condition is satisfied.",
        evidence_required=True,
        user_acceptance_required=user_acceptance_required,
    )


def create_responsibility(
    service: RuntimeStateService,
    *,
    key: str = "responsibility:create",
    title: str = "Test responsibility",
    criteria: tuple[SuccessCriterion, ...] = (criterion(),),
):
    result = service.responsibilities.create(
        producer_id="tests.state",
        idempotency_key=key,
        title=title,
        summary="A bounded responsibility used by the state tests.",
        goal_summary="Satisfy the test goal.",
        criteria=criteria,
    )
    assert result.snapshot is not None
    return result.snapshot


def register_run(
    service: RuntimeStateService,
    key: str,
):
    event = message_event(key)
    result = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    return event, result.run_id


def terminalize_run(
    service: RuntimeStateService,
    run_id: str,
    status: HubRunStatus,
) -> None:
    lease_id = f"{run_id}:test-lease"
    claimed = service.run_repository.claim_for_execution(
        run_id,
        generation=1,
        lease_id=lease_id,
    )
    if status == HubRunStatus.FAILED:
        state = claimed.state.transition(
            status,
            failure_code="TEST-FAILED",
            failure_message="The test Run failed.",
        )
    elif status == HubRunStatus.CANCELLED:
        state = claimed.state.transition(
            status,
            cancellation_reason="The test Run was cancelled.",
        )
    else:
        state = claimed.state.transition(status)
    service.run_repository.replace_state(
        run_id,
        expected_revision=claimed.state.revision,
        state=state,
        generation=1,
        lease_id=lease_id,
    )


def attach_and_checkpoint(
    service: RuntimeStateService,
    snapshot,
    *,
    key: str,
    summary: str = "The Run made bounded progress.",
):
    _, run_id = register_run(service, f"{key}:run")
    linked, grant = service.responsibilities.attach_run(
        snapshot.responsibility_id,
        run_id,
        expected_revision=snapshot.revision,
        producer_id="tests.state",
        idempotency_key=f"{key}:attach",
    )
    checkpoint_result, checkpoint = service.responsibilities.record_checkpoint(
        snapshot.responsibility_id,
        expected_revision=linked.snapshot.revision,
        producer_id="tests.state",
        idempotency_key=f"{key}:checkpoint",
        summary=summary,
        run_id=run_id,
        progress=("one bounded step",),
        criterion_progress=(
            CriterionProgress(
                criterion_id="done",
                summary="The test criterion has observable progress.",
            ),
        ),
        next_steps=("inspect the next bounded step",),
    )
    assert checkpoint_result.snapshot is not None
    return checkpoint_result.snapshot, run_id, checkpoint, grant


def test_create_restart_idempotency_and_conflict_audit(tmp_path) -> None:
    first = service_for(tmp_path)
    first.start()
    created = create_responsibility(first, key="create:stable")
    first.stop()

    second = service_for(tmp_path)
    second.start()
    try:
        duplicate = second.responsibilities.create(
            producer_id="tests.state",
            idempotency_key="create:stable",
            title="Test responsibility",
            summary="A bounded responsibility used by the state tests.",
            goal_summary="Satisfy the test goal.",
            criteria=(criterion(),),
        )
        assert duplicate.duplicate is True
        assert duplicate.snapshot is not None
        assert duplicate.snapshot.responsibility_id == created.responsibility_id
        assert duplicate.receipt.command_id.startswith("rcmd_")

        with pytest.raises(HubRuntimeError) as captured:
            second.responsibilities.create(
                producer_id="tests.state",
                idempotency_key="create:stable",
                title="A conflicting title",
                summary="A bounded responsibility used by the state tests.",
                goal_summary="Satisfy the test goal.",
                criteria=(criterion(),),
            )
        assert captured.value.code == HUB_RESPONSIBILITY_IDEMPOTENCY_CONFLICT
        assert captured.value.details["conflict_id"].startswith("rconf_")

        conflicts = second.responsibilities.list_conflicts(limit=10)
        assert len(conflicts) == 1
        assert conflicts[0].producer_id == "tests.state"
        assert conflicts[0].idempotency_key == "create:stable"
        assert conflicts[0].original_hash != conflicts[0].attempted_hash
    finally:
        second.stop()


def test_responsibility_revision_cas_allows_reread_and_retry(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, key="cas:create")
        paused = service.responsibilities.pause(
            created.responsibility_id,
            expected_revision=created.revision,
            producer_id="tests.state",
            idempotency_key="cas:pause",
            reason="pause from the first writer",
        )
        assert paused.snapshot is not None
        assert paused.snapshot.revision == created.revision + 1

        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.resume(
                created.responsibility_id,
                expected_revision=created.revision,
                producer_id="tests.state.second-writer",
                idempotency_key="cas:stale-resume",
                reason="stale writer retry",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_CONFLICT
        assert captured.value.retryable is True

        resumed = service.responsibilities.resume(
            created.responsibility_id,
            expected_revision=paused.snapshot.revision,
            producer_id="tests.state.second-writer",
            idempotency_key="cas:fresh-resume",
            reason="reread and retry",
        )
        assert resumed.snapshot is not None
        assert resumed.snapshot.status == ResponsibilityStatus.ACTIVE
        assert resumed.snapshot.revision == paused.snapshot.revision + 1
    finally:
        service.stop()


def test_concurrent_writers_isolate_responsibilities_and_cas_same_owner(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        first = create_responsibility(service, key="concurrent:first")
        second = create_responsibility(service, key="concurrent:second")
        start = Barrier(2)

        def pause(snapshot, key):
            start.wait()
            return service.responsibilities.pause(
                snapshot.responsibility_id,
                expected_revision=snapshot.revision,
                producer_id="tests.concurrent",
                idempotency_key=key,
                reason="independent concurrent pause",
            )

        with ThreadPoolExecutor(max_workers=2) as executor:
            results = tuple(
                future.result()
                for future in (
                    executor.submit(pause, first, "concurrent:first:pause"),
                    executor.submit(pause, second, "concurrent:second:pause"),
                )
            )
        assert all(result.snapshot.status == ResponsibilityStatus.PAUSED for result in results)

        resumed = service.responsibilities.resume(
            first.responsibility_id,
            expected_revision=results[0].snapshot.revision,
            producer_id="tests.concurrent",
            idempotency_key="concurrent:first:resume",
            reason="prepare same-owner CAS",
        ).snapshot
        same_owner_start = Barrier(2)

        def competing_pause(key):
            same_owner_start.wait()
            try:
                return service.responsibilities.pause(
                    resumed.responsibility_id,
                    expected_revision=resumed.revision,
                    producer_id="tests.concurrent",
                    idempotency_key=key,
                    reason="same-owner competing pause",
                )
            except HubRuntimeError as exc:
                return exc

        with ThreadPoolExecutor(max_workers=2) as executor:
            outcomes = tuple(
                future.result()
                for future in (
                    executor.submit(competing_pause, "concurrent:same:a"),
                    executor.submit(competing_pause, "concurrent:same:b"),
                )
            )
        assert sum(not isinstance(item, HubRuntimeError) for item in outcomes) == 1
        conflict = next(item for item in outcomes if isinstance(item, HubRuntimeError))
        assert conflict.code == HUB_RESPONSIBILITY_CONFLICT
        assert conflict.retryable is True
    finally:
        service.stop()


def test_goal_revisions_preserve_history_and_require_authorization_to_weaken(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(
            service,
            key="goal:create",
            criteria=(criterion("one"), criterion("two")),
        )
        original = service.responsibilities.get_goal(created.responsibility_id, 1)

        strengthened = service.responsibilities.revise_goal(
            created.responsibility_id,
            expected_revision=created.revision,
            producer_id="tests.state",
            idempotency_key="goal:add-condition",
            summary="The test goal now has an additional condition.",
            criteria=(criterion("one"), criterion("two"), criterion("three")),
            change_reason="A new condition was approved for the test.",
        )
        assert strengthened.snapshot is not None
        assert strengthened.snapshot.goal_revision == 2
        assert service.responsibilities.get_goal(
            created.responsibility_id, 1
        ) == original
        assert tuple(
            item.criterion_id
            for item in service.responsibilities.get_goal(
                created.responsibility_id, 2
            ).criteria
        ) == ("one", "two", "three")

        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.revise_goal(
                created.responsibility_id,
                expected_revision=strengthened.snapshot.revision,
                producer_id="tests.state",
                idempotency_key="goal:remove-without-auth",
                summary="The test goal was silently weakened.",
                criteria=(criterion("one"),),
                change_reason="This must not be accepted without authorization.",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_INVALID_TRANSITION

        authorized = service.responsibilities.revise_goal(
            created.responsibility_id,
            expected_revision=strengthened.snapshot.revision,
            producer_id="tests.state",
            idempotency_key="goal:remove-with-auth",
            summary="The authorized test goal is narrower.",
            criteria=(criterion("one"),),
            change_reason="The user approved removal of the other conditions.",
            authorization_reference=reference("user-approval"),
        )
        assert authorized.snapshot is not None
        assert authorized.snapshot.goal_revision == 3
        assert service.responsibilities.get_goal(
            created.responsibility_id, 2
        ).criteria[-1].criterion_id == "three"
        assert service.responsibilities.get_goal(
            created.responsibility_id, 3
        ).authorization_reference == reference("user-approval")
    finally:
        service.stop()


def test_checkpoints_are_idempotent_sequential_and_bounded(tmp_path) -> None:
    from core.beichen_hub.responsibility.config import ResponsibilityConfig

    service = service_for(
        tmp_path,
        responsibility_config=ResponsibilityConfig(max_checkpoint_items=2),
    )
    service.start()
    try:
        created = create_responsibility(service, key="checkpoint:create")
        linked, run_id, _, _ = attach_and_checkpoint(
            service, created, key="checkpoint:first"
        )
        first = service.responsibilities.get_checkpoint(linked.latest_checkpoint_id)
        duplicate_result, duplicate_checkpoint = service.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=created.revision + 1,
            producer_id="tests.state",
            idempotency_key="checkpoint:first:checkpoint",
            summary="The Run made bounded progress.",
            run_id=run_id,
            progress=("one bounded step",),
            criterion_progress=(
                CriterionProgress(
                    criterion_id="done",
                    summary="The test criterion has observable progress.",
                ),
            ),
            next_steps=("inspect the next bounded step",),
        )
        assert duplicate_result.duplicate is True
        assert duplicate_checkpoint.checkpoint_id == first.checkpoint_id
        assert duplicate_result.snapshot is not None
        assert duplicate_result.snapshot.revision == linked.revision

        next_result, next_checkpoint = service.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=linked.revision,
            producer_id="tests.state",
            idempotency_key="checkpoint:second",
            summary="The second bounded checkpoint.",
            run_id=run_id,
            progress=("the next step",),
        )
        assert next_result.snapshot is not None
        assert next_checkpoint.sequence == first.sequence + 1

        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=next_result.snapshot.revision,
                producer_id="tests.state",
                idempotency_key="checkpoint:too-many-items",
                summary="This checkpoint exceeds its item bound.",
                run_id=run_id,
                progress=("one", "two", "three"),
            )
        assert captured.value.code == HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE
        checkpoints, cursor = service.responsibilities.list_checkpoints(
            created.responsibility_id,
            limit=10,
        )
        assert cursor is None
        assert tuple(item.sequence for item in checkpoints) == (1, 2)
    finally:
        service.stop()


@pytest.mark.parametrize(
    "terminal_status",
    (
        HubRunStatus.COMPLETED,
        HubRunStatus.FAILED,
        HubRunStatus.TIMED_OUT,
        HubRunStatus.CANCELLED,
    ),
)
def test_run_terminal_states_close_only_the_run(
    tmp_path,
    terminal_status: HubRunStatus,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(
            service,
            key=f"terminal:{terminal_status.value}:create",
        )
        checkpointed, run_id, checkpoint, _ = attach_and_checkpoint(
            service,
            created,
            key=f"terminal:{terminal_status.value}",
        )
        terminalize_run(service, run_id, terminal_status)
        closed = service.responsibilities.close_run(
            created.responsibility_id,
            run_id,
            expected_revision=checkpointed.revision,
            producer_id="tests.state",
            idempotency_key=f"terminal:{terminal_status.value}:close",
            terminal_status=terminal_status.value,
            end_checkpoint_id=checkpoint.checkpoint_id,
        )
        assert closed.snapshot is not None
        assert closed.snapshot.status == ResponsibilityStatus.PAUSED
        assert closed.snapshot.active_run_id is None
        assert service.responsibilities.get_run_closure(run_id).terminal_status == (
            terminal_status.value
        )
    finally:
        service.stop()


def test_sequential_run_links_allow_one_active_run_without_auto_completion(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(service, key="runs:sequential:create")
        first_snapshot, first_run, first_checkpoint, _ = attach_and_checkpoint(
            service,
            created,
            key="runs:sequential:first",
        )
        _, second_run = register_run(service, "runs:sequential:second:run")
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.attach_run(
                created.responsibility_id,
                second_run,
                expected_revision=first_snapshot.revision,
                producer_id="tests.state",
                idempotency_key="runs:sequential:second:early-attach",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_RUN_CONFLICT

        terminalize_run(service, first_run, HubRunStatus.COMPLETED)
        first_closed = service.responsibilities.close_run(
            created.responsibility_id,
            first_run,
            expected_revision=first_snapshot.revision,
            producer_id="tests.state",
            idempotency_key="runs:sequential:first:close",
            terminal_status=HubRunStatus.COMPLETED.value,
            end_checkpoint_id=first_checkpoint.checkpoint_id,
        )
        assert first_closed.snapshot is not None

        first_resumed = service.responsibilities.resume(
            created.responsibility_id,
            expected_revision=first_closed.snapshot.revision,
            producer_id="tests.state",
            idempotency_key="runs:sequential:first:resume",
            reason="The next bounded Run is ready.",
        )

        second_linked, second_grant = service.responsibilities.attach_run(
            created.responsibility_id,
            second_run,
            expected_revision=first_resumed.snapshot.revision,
            producer_id="tests.state",
            idempotency_key="runs:sequential:second:attach",
        )
        second_checkpoint_result, second_checkpoint = (
            service.responsibilities.record_checkpoint(
                created.responsibility_id,
                expected_revision=second_linked.snapshot.revision,
                producer_id="tests.state",
                idempotency_key="runs:sequential:second:checkpoint",
                summary="The second Run made bounded progress.",
                run_id=second_run,
            )
        )
        assert second_checkpoint_result.snapshot is not None
        terminalize_run(service, second_run, HubRunStatus.FAILED)
        final = service.responsibilities.close_run(
            created.responsibility_id,
            second_run,
            expected_revision=second_checkpoint_result.snapshot.revision,
            producer_id="tests.state",
            idempotency_key="runs:sequential:second:close",
            terminal_status=HubRunStatus.FAILED.value,
            end_checkpoint_id=second_checkpoint.checkpoint_id,
        )
        assert final.snapshot is not None
        assert final.snapshot.status == ResponsibilityStatus.PAUSED
        assert final.snapshot.active_run_id is None
        links, cursor = service.responsibilities.list_run_links(
            created.responsibility_id,
            limit=10,
        )
        assert cursor is None
        assert {link.run_id for link in links} == {first_run, second_run}
        assert {link.grant_id for link in links} >= {
            second_grant.grant_id,
        }
    finally:
        service.stop()


@pytest.mark.parametrize(
    "wait_kind",
    (
        ResponsibilityWaitKind.USER,
        ResponsibilityWaitKind.TIME,
        ResponsibilityWaitKind.EXTERNAL,
    ),
)
def test_waits_require_exact_receipts_and_make_late_callbacks_deterministic(
    tmp_path,
    wait_kind: ResponsibilityWaitKind,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        created = create_responsibility(
            service,
            key=f"wait:{wait_kind.value}:create",
        )
        checkpoint_result, checkpoint = service.responsibilities.record_checkpoint(
            created.responsibility_id,
            expected_revision=created.revision,
            producer_id="tests.state",
            idempotency_key=f"wait:{wait_kind.value}:checkpoint",
            summary="The responsibility is waiting from a durable checkpoint.",
        )
        assert checkpoint_result.snapshot is not None
        not_before = (
            utc_now() - timedelta(seconds=1)
            if wait_kind == ResponsibilityWaitKind.TIME
            else None
        )
        entered, wait = service.responsibilities.enter_wait(
            created.responsibility_id,
            expected_revision=checkpoint_result.snapshot.revision,
            producer_id="tests.state",
            idempotency_key=f"wait:{wait_kind.value}:enter",
            kind=wait_kind,
            owner_module="tests.beichen_hub",
            expected_receipt_kind="test.receipt",
            resume_summary="Resume after the exact test receipt.",
            checkpoint_id=checkpoint.checkpoint_id,
            not_before=not_before,
            expires_at=utc_now() + timedelta(hours=1),
        )
        assert wait.kind == wait_kind
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.close_wait(
                created.responsibility_id,
                wait.wait_id,
                expected_revision=entered.snapshot.revision,
                producer_id="tests.state",
                idempotency_key=f"wait:{wait_kind.value}:wrong-receipt",
                receipt_kind="wrong.receipt",
                receipt_reference=evidence(f"wrong-{wait_kind.value}"),
            )
        assert captured.value.code == HUB_RESPONSIBILITY_WAIT_MISMATCH

        closed = service.responsibilities.close_wait(
            created.responsibility_id,
            wait.wait_id,
            expected_revision=entered.snapshot.revision,
            producer_id="tests.state",
            idempotency_key=f"wait:{wait_kind.value}:close",
            receipt_kind="test.receipt",
            receipt_reference=evidence(f"correct-{wait_kind.value}"),
        )
        assert closed.snapshot is not None
        assert closed.snapshot.status == ResponsibilityStatus.ACTIVE
        replay = service.responsibilities.close_wait(
            created.responsibility_id,
            wait.wait_id,
            expected_revision=entered.snapshot.revision,
            producer_id="tests.state",
            idempotency_key=f"wait:{wait_kind.value}:close",
            receipt_kind="test.receipt",
            receipt_reference=evidence(f"correct-{wait_kind.value}"),
        )
        assert replay.duplicate is True
        assert replay.snapshot == closed.snapshot

        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.close_wait(
                created.responsibility_id,
                wait.wait_id,
                expected_revision=closed.snapshot.revision,
                producer_id="tests.state",
                idempotency_key=f"wait:{wait_kind.value}:late",
                receipt_kind="test.receipt",
                receipt_reference=evidence(f"late-{wait_kind.value}"),
            )
        assert captured.value.code == HUB_RESPONSIBILITY_WAIT_MISMATCH
    finally:
        service.stop()


def test_blocked_proposals_need_attempts_evidence_recovery_and_user_explanation():
    base = {
        "responsibility_id": "respbl_" + "0" * 32,
        "expected_revision": 1,
        "checkpoint_id": "chk_" + "0" * 32,
        "blocker": "The test blocker.",
        "attempted_paths": ("The test path.",),
        "evidence_references": (evidence(),),
        "resume_condition": "A new test input is available.",
        "user_explanation": "The test needs user help.",
    }
    for missing in (
        "blocker",
        "attempted_paths",
        "evidence_references",
        "resume_condition",
        "user_explanation",
    ):
        payload = dict(base)
        payload.pop(missing)
        with pytest.raises(ValidationError):
            BlockedProposal.model_validate(payload)


def test_blocked_and_completed_validation_require_evidence_and_closed_effects(
    tmp_path,
) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        blocked = create_responsibility(service, key="blocked:create")
        blocked_checkpoint_result, blocked_checkpoint = (
            service.responsibilities.record_checkpoint(
                blocked.responsibility_id,
                expected_revision=blocked.revision,
                producer_id="tests.state",
                idempotency_key="blocked:checkpoint",
                summary="The blocker is recorded.",
                evidence_references=(evidence("blocked"),),
            )
        )
        blocked_result = service.responsibilities.mark_blocked(
            BlockedProposal(
                responsibility_id=blocked.responsibility_id,
                expected_revision=blocked_checkpoint_result.snapshot.revision,
                checkpoint_id=blocked_checkpoint.checkpoint_id,
                blocker="The external test fixture is unavailable.",
                attempted_paths=("Tried the fixture path.",),
                evidence_references=(evidence("blocked"),),
                resume_condition="The fixture becomes available.",
                user_explanation="The user needs to provide the fixture.",
            ),
            producer_id="tests.state",
            idempotency_key="blocked:mark",
        )
        assert blocked_result.snapshot is not None
        assert blocked_result.snapshot.status == ResponsibilityStatus.BLOCKED
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.resume(
                blocked.responsibility_id,
                expected_revision=blocked_result.snapshot.revision,
                producer_id="tests.state",
                idempotency_key="blocked:resume-without-evidence",
                reason="No change evidence was supplied.",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_INVALID_TRANSITION
        resumed = service.responsibilities.resume(
            blocked.responsibility_id,
            expected_revision=blocked_result.snapshot.revision,
            producer_id="tests.state",
            idempotency_key="blocked:resume-with-evidence",
            reason="The fixture is now available.",
            evidence_reference=evidence("resume"),
        )
        assert resumed.snapshot is not None
        assert resumed.snapshot.status == ResponsibilityStatus.ACTIVE

        completed = create_responsibility(
            service,
            key="complete:create",
            criteria=(criterion("done"), criterion("accepted", user_acceptance_required=True)),
        )
        checkpoint_result, checkpoint = service.responsibilities.record_checkpoint(
            completed.responsibility_id,
            expected_revision=completed.revision,
                producer_id="tests.state",
                idempotency_key="complete:checkpoint",
                summary="The completion evidence checkpoint.",
                evidence_references=(
                    evidence("done-valid"),
                    evidence("accepted-valid"),
                    evidence("user-acceptance"),
                ),
            )
        assert checkpoint_result.snapshot is not None
        missing_criterion = CompletionProposal(
            responsibility_id=completed.responsibility_id,
            expected_revision=checkpoint_result.snapshot.revision,
            checkpoint_id=checkpoint.checkpoint_id,
            goal_revision=completed.goal_revision,
            satisfactions=(
                CriterionSatisfaction(
                    criterion_id="done",
                    summary="Done is evidenced.",
                    evidence_references=(evidence("done"),),
                ),
            ),
            summary="This omits a current criterion.",
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.complete(
                missing_criterion,
                producer_id="tests.state",
                idempotency_key="complete:missing-criterion",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_COMPLETION_REJECTED

        no_evidence = CompletionProposal(
            responsibility_id=completed.responsibility_id,
            expected_revision=checkpoint_result.snapshot.revision,
            checkpoint_id=checkpoint.checkpoint_id,
            goal_revision=completed.goal_revision,
            satisfactions=(
                CriterionSatisfaction(criterion_id="done", summary="No evidence."),
                CriterionSatisfaction(
                    criterion_id="accepted",
                    summary="No evidence or acceptance.",
                ),
            ),
            summary="This has no criterion evidence.",
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.complete(
                no_evidence,
                producer_id="tests.state",
                idempotency_key="complete:no-evidence",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_COMPLETION_REJECTED

        valid = CompletionProposal(
            responsibility_id=completed.responsibility_id,
            expected_revision=checkpoint_result.snapshot.revision,
            checkpoint_id=checkpoint.checkpoint_id,
            goal_revision=completed.goal_revision,
            satisfactions=(
                CriterionSatisfaction(
                    criterion_id="done",
                    summary="Done is evidenced.",
                    evidence_references=(evidence("done-valid"),),
                ),
                CriterionSatisfaction(
                    criterion_id="accepted",
                    summary="Acceptance is evidenced.",
                    evidence_references=(evidence("accepted-valid"),),
                    user_acceptance_reference=evidence("user-acceptance"),
                ),
            ),
            summary="All current criteria are covered.",
        )
        completed_result = service.responsibilities.complete(
            valid,
            producer_id="tests.state",
            idempotency_key="complete:valid",
        )
        assert completed_result.snapshot is not None
        assert completed_result.snapshot.status == ResponsibilityStatus.COMPLETED

        uncertain = create_responsibility(service, key="complete:uncertain:create")
        uncertain_checkpoint_result, uncertain_checkpoint = (
            service.responsibilities.record_checkpoint(
                uncertain.responsibility_id,
                expected_revision=uncertain.revision,
                producer_id="tests.state",
                idempotency_key="complete:uncertain:checkpoint",
                summary="An uncertain effect is recorded.",
                effects=(
                    EffectReference(
                        effect=reference("external-effect"),
                        state=EffectState.UNCERTAIN,
                    ),
                ),
            )
        )
        uncertain_proposal = CompletionProposal(
            responsibility_id=uncertain.responsibility_id,
            expected_revision=uncertain_checkpoint_result.snapshot.revision,
            checkpoint_id=uncertain_checkpoint.checkpoint_id,
            goal_revision=uncertain.goal_revision,
            satisfactions=(
                CriterionSatisfaction(
                    criterion_id="done",
                    summary="The criterion is otherwise evidenced.",
                    evidence_references=(evidence("uncertain-done"),),
                ),
            ),
            summary="Unknown effects must prevent completion.",
        )
        with pytest.raises(HubRuntimeError) as captured:
            service.responsibilities.complete(
                uncertain_proposal,
                producer_id="tests.state",
                idempotency_key="complete:uncertain:reject",
            )
        assert captured.value.code == HUB_RESPONSIBILITY_COMPLETION_REJECTED
    finally:
        service.stop()
