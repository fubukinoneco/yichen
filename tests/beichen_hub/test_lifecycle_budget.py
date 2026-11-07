from __future__ import annotations

from typing import Any

import pytest

from core.beichen_hub import (
    HubRuntimeError,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.contracts import utc_now
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.lifecycle_budget import (
    BudgetRenewalContext,
    BudgetReservationOutcomeKind,
    BudgetSegment,
    RunBudgetController,
    budget_operation_fingerprint,
    progress_signature_for_state,
)
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import (
    BudgetDimension,
    BudgetOwnerKind,
    BudgetRenewalOutcome,
    BudgetRenewalRequest,
    BudgetReservationState,
)
from core.beichen_hub.responsibility.errors import (
    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
    HUB_RESPONSIBILITY_CORRUPTED,
)

from .runtime_factories import message_event


class RecordingBudgetPort:
    def __init__(self, delegate: Any) -> None:
        self.delegate = delegate
        self.calls: list[tuple[str, tuple[Any, ...], dict[str, Any]]] = []
        self.renewal_requests: list[BudgetRenewalRequest] = []
        self.reserve_error: HubRuntimeError | None = None
        self.adoption_calls = 0

    @property
    def config(self) -> ResponsibilityConfig:
        return self.delegate.config

    def _record(self, name: str, args: tuple[Any, ...], kwargs: dict[str, Any]) -> None:
        self.calls.append((name, args, kwargs))

    def ensure_run_budget(self, *args: Any, **kwargs: Any):
        self._record("ensure_run_budget", args, kwargs)
        return self.delegate.ensure_run_budget(*args, **kwargs)

    def reserve_budget(self, *args: Any, **kwargs: Any):
        self._record("reserve_budget", args, kwargs)
        if self.reserve_error is not None:
            raise self.reserve_error
        return self.delegate.reserve_budget(*args, **kwargs)

    def settle_budget(self, *args: Any, **kwargs: Any):
        self._record("settle_budget", args, kwargs)
        return self.delegate.settle_budget(*args, **kwargs)

    def release_budget(self, *args: Any, **kwargs: Any):
        self._record("release_budget", args, kwargs)
        return self.delegate.release_budget(*args, **kwargs)

    def mark_budget_uncertain(self, *args: Any, **kwargs: Any):
        self._record("mark_budget_uncertain", args, kwargs)
        return self.delegate.mark_budget_uncertain(*args, **kwargs)

    def review_renewal(self, request: Any, **kwargs: Any):
        self._record("review_renewal", (request,), kwargs)
        self.renewal_requests.append(request)
        return self.delegate.review_renewal(request, **kwargs)

    def budget_progress_signature(self, *args: Any, **kwargs: Any):
        self._record("budget_progress_signature", args, kwargs)
        return self.delegate.budget_progress_signature(*args, **kwargs)

    def adopt_run_budget(self, *args: Any, **kwargs: Any):
        self.adoption_calls += 1
        raise AssertionError("the lifecycle controller must not adopt Run budgets")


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
        lease_id=f"{result.run_id}:lifecycle-budget-lease",
    )
    return result.run_id


def renewal_context(
    label: str,
    *,
    progress_state: dict[str, object] | None = None,
    requires_user_approval: bool = False,
) -> BudgetRenewalContext:
    return BudgetRenewalContext(
        progress_state=progress_state
        or {
            "checkpoint_revision": 3,
            "completed_operations": [label],
            "source_watermark": {"journal": 17, "runtime": 9},
        },
        progress_summary=f"Completed the auditable {label} boundary.",
        requested_at=utc_now(),
        requires_user_approval=requires_user_approval,
    )


def segment_progress_state(
    *,
    account_id: str,
    run_id: str,
    consumed: dict[BudgetDimension, int],
    settled: list[tuple[str, dict[BudgetDimension, int]]],
) -> dict[str, object]:
    return {
        "account_id": account_id,
        "run_id": run_id,
        "consumed": consumed,
        "settled_operations": [
            {"fingerprint": fingerprint, "actual": actual}
            for fingerprint, actual in sorted(settled)
        ],
    }


def constrained_config() -> ResponsibilityConfig:
    return ResponsibilityConfig(
        initial_model_invocations=1,
        initial_tool_calls=1,
        initial_active_milliseconds=1_000,
        renewal_model_invocations=1,
        renewal_tool_calls=1,
        renewal_active_milliseconds=1_000,
    )


@pytest.mark.parametrize(
    ("initial_output", "actual_outputs"),
    [(3_000, (100, 100, 100)), (3_000, (4_000, 4_000, 5_000)), (5_000, (5_000, 5_000, 5_000))],
)
def test_output_headroom_renews_and_settles_without_resetting_consumption(
    tmp_path, initial_output, actual_outputs
) -> None:
    service = service_for(
        tmp_path,
        responsibility_config=ResponsibilityConfig(
            initial_model_output_tokens=initial_output,
            renewal_model_output_tokens=5_000,
        ),
    )
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:unknown-output")
        port = RecordingBudgetPort(service.responsibilities)
        controller = RunBudgetController(port)
        segment = controller.ensure_segment(run_id)
        granted, consumed, reviews = initial_output, 0, 0
        for index, actual_output in enumerate(actual_outputs):
            # Both account and current-grant availability are enforced. A renewal
            # grants one requested invocation, not a reset of the initial segment.
            if index > 0 or initial_output < 5_000:
                granted += 5_000
                reviews += 1
            reserved = controller.reserve_model_invocation(
                segment,
                operation_id=f"model-{index}",
                renewal=renewal_context(f"model-{index}"),
                estimated_output_tokens=controller.model_output_token_estimate,
            )
            assert reserved.reserved
            assert reserved.reservation is not None
            assert reserved.segment.account.granted[BudgetDimension.MODEL_OUTPUT_TOKENS] == granted
            assert reserved.segment.account.consumed.get(BudgetDimension.MODEL_OUTPUT_TOKENS, 0) == consumed
            assert len(port.renewal_requests) == reviews
            settled = controller.settle(
                reserved.reservation,
                actual={
                    BudgetDimension.MODEL_INVOCATIONS: 1,
                    BudgetDimension.MODEL_OUTPUT_TOKENS: actual_output,
                },
            )
            consumed += actual_output
            assert settled.account.consumed[BudgetDimension.MODEL_OUTPUT_TOKENS] == consumed
            assert settled.account.overrun == {}
            segment = BudgetSegment(
                run_id=run_id, account=settled.account, grant=reserved.segment.grant
            )
        if initial_output == 5_000:
            assert granted == consumed
        # The current grant is spent; the next turn follows the normal review.
        next_turn = controller.reserve_model_invocation(
            segment,
            operation_id="after-last-settlement",
            renewal=renewal_context("after-last-settlement"),
            estimated_output_tokens=controller.model_output_token_estimate,
        )
        assert next_turn.reserved
        assert next_turn.segment.account.consumed[BudgetDimension.MODEL_OUTPUT_TOKENS] == consumed
        assert next_turn.segment.account.granted[BudgetDimension.MODEL_OUTPUT_TOKENS] == (
            granted + 5_000
        )
        assert len(port.renewal_requests) == reviews + 1
        assert all(
            request.requested[BudgetDimension.MODEL_OUTPUT_TOKENS] == 5_000
            for request in port.renewal_requests
        )
    finally:
        service.stop()


def test_output_larger_than_authorized_headroom_still_fuses(tmp_path) -> None:
    service = service_for(
        tmp_path,
        responsibility_config=ResponsibilityConfig(
            initial_model_output_tokens=3_000,
            renewal_model_output_tokens=5_000,
        ),
    )
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:output-overrun")
        controller = RunBudgetController(service.responsibilities)
        reserved = controller.reserve_model_invocation(
            controller.ensure_segment(run_id),
            operation_id="first",
            renewal=renewal_context("first"),
            estimated_output_tokens=controller.model_output_token_estimate,
        )
        assert reserved.reservation is not None
        settled = controller.settle(
            reserved.reservation,
            actual={BudgetDimension.MODEL_INVOCATIONS: 1, BudgetDimension.MODEL_OUTPUT_TOKENS: 9_000},
        )
        assert settled.account.overrun == {BudgetDimension.MODEL_OUTPUT_TOKENS: 1_000}
        next_turn = controller.reserve_model_invocation(
            BudgetSegment(run_id=run_id, account=settled.account, grant=reserved.segment.grant),
            operation_id="second",
            renewal=renewal_context("second"),
            estimated_output_tokens=controller.model_output_token_estimate,
        )
        assert next_turn.kind == BudgetReservationOutcomeKind.FUSED
        assert next_turn.renewal_decision.reason_codes == ("budget_overrun",)
    finally:
        service.stop()


def test_initial_grant_settle_release_and_stable_identities(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:initial")
        port = RecordingBudgetPort(service.responsibilities)
        controller = RunBudgetController(port)
        segment = controller.ensure_segment(run_id)

        assert segment.account.owner_kind == BudgetOwnerKind.RUN
        assert segment.account.owner_id == run_id
        assert segment.grant.run_id == run_id

        context = renewal_context("initial-model")
        reserved = controller.reserve_model_invocation(
            segment,
            operation_id="step-1:model-1",
            renewal=context,
            estimated_active_milliseconds=100,
            estimated_input_tokens=800,
            estimated_output_tokens=200,
        )
        assert reserved.kind == BudgetReservationOutcomeKind.RESERVED
        assert reserved.reservation is not None
        assert reserved.reservation.requested == {
            BudgetDimension.MODEL_INVOCATIONS: 1,
            BudgetDimension.MODEL_INPUT_TOKENS: 800,
            BudgetDimension.MODEL_OUTPUT_TOKENS: 200,
            BudgetDimension.ACTIVE_MILLISECONDS: 100,
        }
        settled = controller.settle(
            reserved.reservation,
            actual={
                BudgetDimension.MODEL_INVOCATIONS: 1,
                BudgetDimension.ACTIVE_MILLISECONDS: 80,
            },
        )
        assert settled.reservation is not None
        assert settled.reservation.status == BudgetReservationState.SETTLED
        assert settled.account.consumed[BudgetDimension.MODEL_INVOCATIONS] == 1
        assert settled.account.consumed[BudgetDimension.ACTIVE_MILLISECONDS] == 80

        releasable = controller.reserve_tool_batch(
            reserved.segment,
            operation_id="step-1:unused-tools",
            tool_calls=1,
            estimated_tool_active_milliseconds=300,
            renewal=renewal_context("unused-tools"),
        )
        assert releasable.reservation is not None
        assert releasable.reservation.requested == {
            BudgetDimension.TOOL_CALLS: 1,
            BudgetDimension.TOOL_ACTIVE_MILLISECONDS: 300,
        }
        released = controller.release(releasable.reservation)
        assert released.reservation is not None
        assert released.reservation.status == BudgetReservationState.RELEASED

        progress_a = {"revision": 2, "watermarks": {"b": 2, "a": 1}}
        progress_b = {"watermarks": {"a": 1, "b": 2}, "revision": 2}
        assert progress_signature_for_state(progress_a) == progress_signature_for_state(
            progress_b
        )
        assert budget_operation_fingerprint(
            run_id, "model_invocation", "step-1:model-1"
        ) == budget_operation_fingerprint(
            run_id, "model_invocation", "step-1:model-1"
        )
        assert port.adoption_calls == 0
    finally:
        service.stop()


def test_exhaustion_reviews_once_and_retries_full_or_partial_grant_once(
    tmp_path,
) -> None:
    service = service_for(tmp_path, responsibility_config=constrained_config())
    service.start()
    try:
        port = RecordingBudgetPort(service.responsibilities)
        controller = RunBudgetController(port)

        approved_run = register_run(service, "lifecycle-budget:approved")
        approved_segment = controller.ensure_segment(approved_run)
        first = controller.reserve_model_invocation(
            approved_segment,
            operation_id="approved:first",
            renewal=renewal_context("approved-first"),
        )
        assert first.reservation is not None
        first_settlement = controller.settle(
            first.reservation,
            actual={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        approved_context = renewal_context(
            "approved-second",
            progress_state=segment_progress_state(
                account_id=approved_segment.account.account_id,
                run_id=approved_run,
                consumed=first_settlement.account.consumed,
                settled=[
                    (
                        budget_operation_fingerprint(
                            approved_run,
                            "model_invocation",
                            "approved:first",
                        ),
                        {BudgetDimension.MODEL_INVOCATIONS: 1},
                    )
                ],
            ),
        )
        approved = controller.reserve_model_invocation(
            first.segment,
            operation_id="approved:second",
            renewal=approved_context,
        )
        assert approved.kind == BudgetReservationOutcomeKind.RESERVED
        assert approved.reservation is not None
        assert approved.renewal_decision is not None
        assert approved.renewal_decision.outcome == BudgetRenewalOutcome.APPROVED
        assert approved.segment.grant.renewal_id == approved.renewal_decision.renewal_id

        request = port.renewal_requests[-1]
        assert request.account_id == approved_segment.account.account_id
        assert request.run_id == approved_run
        assert request.requested == {BudgetDimension.MODEL_INVOCATIONS: 1}
        assert request.progress_signature == progress_signature_for_state(
            approved_context.progress_state
        )
        assert request.progress_summary == approved_context.progress_summary

        partial_run = register_run(service, "lifecycle-budget:partial")
        partial_segment = controller.ensure_segment(partial_run)
        consumed = controller.reserve_tool_batch(
            partial_segment,
            operation_id="partial:first",
            tool_calls=1,
            renewal=renewal_context("partial-first"),
        )
        assert consumed.reservation is not None
        partial_settlement = controller.settle(
            consumed.reservation,
            actual={BudgetDimension.TOOL_CALLS: 1},
        )
        reserve_calls_before = sum(name == "reserve_budget" for name, _, _ in port.calls)
        partial = controller.reserve_tool_batch(
            consumed.segment,
            operation_id="partial:second",
            tool_calls=2,
            renewal=renewal_context(
                "partial-second",
                progress_state=segment_progress_state(
                    account_id=partial_segment.account.account_id,
                    run_id=partial_run,
                    consumed=partial_settlement.account.consumed,
                    settled=[
                        (
                            budget_operation_fingerprint(
                                partial_run,
                                "tool_batch",
                                "partial:first",
                            ),
                            {BudgetDimension.TOOL_CALLS: 1},
                        )
                    ],
                ),
            ),
        )
        reserve_calls_after = sum(name == "reserve_budget" for name, _, _ in port.calls)
        assert partial.kind == BudgetReservationOutcomeKind.EXHAUSTED
        assert partial.renewal_decision is not None
        assert partial.renewal_decision.outcome == BudgetRenewalOutcome.PARTIALLY_APPROVED
        assert partial.renewal_decision.approved == {BudgetDimension.TOOL_CALLS: 1}
        assert reserve_calls_after - reserve_calls_before == 2
        assert port.adoption_calls == 0
    finally:
        service.stop()


def test_requires_user_rejected_and_fused_are_typed_outcomes(tmp_path) -> None:
    service = service_for(tmp_path, responsibility_config=constrained_config())
    service.start()
    try:
        port = RecordingBudgetPort(service.responsibilities)
        controller = RunBudgetController(port)

        user_run = register_run(service, "lifecycle-budget:user")
        user_segment = controller.ensure_segment(user_run)
        used = controller.reserve_model_invocation(
            user_segment,
            operation_id="user:first",
            renewal=renewal_context("user-first"),
        )
        assert used.reservation is not None
        user_settlement = controller.settle(
            used.reservation,
            actual={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        requires_user = controller.reserve_model_invocation(
            used.segment,
            operation_id="user:second",
            renewal=renewal_context(
                "user-second",
                progress_state=segment_progress_state(
                    account_id=user_segment.account.account_id,
                    run_id=user_run,
                    consumed=user_settlement.account.consumed,
                    settled=[
                        (
                            budget_operation_fingerprint(
                                user_run,
                                "model_invocation",
                                "user:first",
                            ),
                            {BudgetDimension.MODEL_INVOCATIONS: 1},
                        )
                    ],
                ),
                requires_user_approval=True,
            ),
        )
        assert requires_user.kind == BudgetReservationOutcomeKind.REQUIRES_USER
        assert requires_user.reservation is None
        assert requires_user.renewal_decision is not None
        assert requires_user.renewal_decision.outcome == BudgetRenewalOutcome.REQUIRES_USER

        rejected_run = register_run(service, "lifecycle-budget:rejected")
        rejected_segment = controller.ensure_segment(
            rejected_run,
            hard_limits={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        used = controller.reserve_model_invocation(
            rejected_segment,
            operation_id="rejected:first",
            renewal=renewal_context("rejected-first"),
        )
        assert used.reservation is not None
        rejected_settlement = controller.settle(
            used.reservation,
            actual={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        rejected = controller.reserve_model_invocation(
            used.segment,
            operation_id="rejected:second",
            renewal=renewal_context(
                "rejected-second",
                progress_state=segment_progress_state(
                    account_id=rejected_segment.account.account_id,
                    run_id=rejected_run,
                    consumed=rejected_settlement.account.consumed,
                    settled=[
                        (
                            budget_operation_fingerprint(
                                rejected_run,
                                "model_invocation",
                                "rejected:first",
                            ),
                            {BudgetDimension.MODEL_INVOCATIONS: 1},
                        )
                    ],
                ),
            ),
        )
        assert rejected.kind == BudgetReservationOutcomeKind.REJECTED
        assert rejected.renewal_decision is not None
        assert rejected.renewal_decision.outcome == BudgetRenewalOutcome.REJECTED

        fused_run = register_run(service, "lifecycle-budget:fused")
        fused_segment = controller.ensure_segment(fused_run)
        model = controller.reserve_model_invocation(
            fused_segment,
            operation_id="fused:model",
            renewal=renewal_context("fused-model"),
        )
        assert model.reservation is not None
        fused_settlement = controller.settle(
            model.reservation,
            actual={BudgetDimension.MODEL_INVOCATIONS: 1},
        )
        tool = controller.reserve_tool_batch(
            model.segment,
            operation_id="fused:tool",
            tool_calls=1,
            renewal=renewal_context("fused-tool"),
        )
        assert tool.reservation is not None
        uncertain = controller.mark_uncertain(tool.reservation)
        assert uncertain.reservation is not None
        assert uncertain.reservation.status == BudgetReservationState.UNCERTAIN
        release_calls_before = sum(name == "release_budget" for name, _, _ in port.calls)

        fused = controller.reserve_model_invocation(
            tool.segment,
            operation_id="fused:second-model",
            renewal=renewal_context(
                "fused-second-model",
                progress_state=segment_progress_state(
                    account_id=fused_segment.account.account_id,
                    run_id=fused_run,
                    consumed=fused_settlement.account.consumed,
                    settled=[
                        (
                            budget_operation_fingerprint(
                                fused_run,
                                "model_invocation",
                                "fused:model",
                            ),
                            {BudgetDimension.MODEL_INVOCATIONS: 1},
                        )
                    ],
                ),
            ),
        )
        assert fused.kind == BudgetReservationOutcomeKind.FUSED
        assert fused.renewal_decision is not None
        assert fused.renewal_decision.outcome == BudgetRenewalOutcome.FUSED
        assert uncertain.account.reserved[BudgetDimension.TOOL_CALLS] == 1
        assert sum(name == "release_budget" for name, _, _ in port.calls) == (
            release_calls_before
        )
        assert port.adoption_calls == 0
    finally:
        service.stop()


def test_repeated_operation_is_idempotent_and_budget_errors_are_narrow(tmp_path) -> None:
    service = service_for(tmp_path)
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:idempotent")
        port = RecordingBudgetPort(service.responsibilities)
        controller = RunBudgetController(port)
        segment = controller.ensure_segment(run_id)
        context = renewal_context("idempotent")

        first = controller.reserve_model_invocation(
            segment,
            operation_id="same-operation",
            renewal=context,
        )
        replay = controller.reserve_model_invocation(
            first.segment,
            operation_id="same-operation",
            renewal=context,
        )
        assert first.reservation is not None
        assert replay.reservation is not None
        assert replay.reservation.reservation_id == first.reservation.reservation_id
        assert replay.duplicate is True
        assert replay.segment.account.reserved[BudgetDimension.MODEL_INVOCATIONS] == 1
        reserve_calls = [entry for entry in port.calls if entry[0] == "reserve_budget"]
        assert reserve_calls[-1][2]["idempotency_key"] == reserve_calls[-2][2][
            "idempotency_key"
        ]
        assert reserve_calls[-1][2]["operation_fingerprint"] == reserve_calls[-2][2][
            "operation_fingerprint"
        ]

        port.reserve_error = HubRuntimeError(
            HUB_RESPONSIBILITY_BUDGET_CONFLICT,
            "explicit budget conflict",
        )
        conflict = controller.reserve_tool_batch(
            replay.segment,
            operation_id="explicit-conflict",
            tool_calls=1,
            renewal=renewal_context("explicit-conflict"),
        )
        assert conflict.kind == BudgetReservationOutcomeKind.CONFLICT
        assert conflict.error is port.reserve_error

        port.reserve_error = HubRuntimeError(
            HUB_RESPONSIBILITY_CORRUPTED,
            "damaged budget storage",
        )
        with pytest.raises(HubRuntimeError) as captured:
            controller.reserve_tool_batch(
                replay.segment,
                operation_id="storage-damage",
                tool_calls=1,
                renewal=renewal_context("storage-damage"),
            )
        assert captured.value is port.reserve_error
        assert port.adoption_calls == 0
    finally:
        service.stop()
