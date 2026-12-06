from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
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
    render_run_budget_status,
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
    ("initial_output", "actual_outputs", "expected_grants"),
    [
        (3_000, (100, 100, 100), (8_000, 8_000, 8_000, 8_000)),
        (3_000, (4_000, 4_000, 5_000), (8_000, 13_000, 13_000, 18_000)),
        (5_000, (5_000, 5_000, 5_000), (5_000, 10_000, 15_000, 20_000)),
    ],
)
def test_output_headroom_renews_and_settles_without_resetting_consumption(
    tmp_path, initial_output, actual_outputs, expected_grants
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
        for index, (actual_output, expected_granted) in enumerate(zip((*actual_outputs, 100), expected_grants)):
            reserved = controller.reserve_model_invocation(
                segment,
                operation_id=f"model-{index}",
                renewal=renewal_context(f"model-{index}"),
                estimated_output_tokens=controller.model_output_token_estimate,
            )
            assert reserved.reserved
            assert reserved.reservation is not None
            assert reserved.segment.account.granted[BudgetDimension.MODEL_OUTPUT_TOKENS] == expected_granted
            assert reserved.segment.account.consumed.get(BudgetDimension.MODEL_OUTPUT_TOKENS, 0) == consumed
            reviews += granted != expected_granted
            assert len(port.renewal_requests) == reviews
            granted = expected_granted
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


def test_model_overrun_fuses_new_tool_operation_but_preserves_original_reservation(tmp_path) -> None:
    service = service_for(
        tmp_path,
        responsibility_config=ResponsibilityConfig(
            initial_model_output_tokens=100, initial_tool_calls=3,
        ),
    )
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:cross-dimension-overrun")
        controller = RunBudgetController(service.responsibilities)
        segment = controller.ensure_segment(run_id)
        original_tool = controller.reserve_tool_batch(
            segment, operation_id="original-tool", tool_calls=1,
            renewal=renewal_context("original-tool"),
        )
        model = controller.reserve_model_invocation(
            original_tool.segment, operation_id="model", renewal=renewal_context("model"),
            estimated_output_tokens=100,
        )
        assert original_tool.reservation is not None and model.reservation is not None
        settled = controller.settle(
            model.reservation,
            actual={BudgetDimension.MODEL_INVOCATIONS: 1, BudgetDimension.MODEL_OUTPUT_TOKENS: 101},
        )
        assert settled.account.overrun == {BudgetDimension.MODEL_OUTPUT_TOKENS: 1}
        assert settled.account.granted[BudgetDimension.TOOL_CALLS] == 3
        assert settled.account.reserved[BudgetDimension.TOOL_CALLS] == 1

        # Use the segment obtained before the model settled: only the owner
        # transaction can see that its otherwise sufficient allowance is fused.
        blocked = controller.reserve_tool_batch(
            segment, operation_id="new-tool", tool_calls=1,
            renewal=renewal_context("new-tool"),
        )
        assert blocked.kind == BudgetReservationOutcomeKind.FUSED
        assert blocked.reservation is None
        assert blocked.renewal_decision.reason_codes == ("budget_overrun",)
        replay = controller.reserve_tool_batch(
            segment, operation_id="original-tool", tool_calls=1,
            renewal=renewal_context("original-tool"),
        )
        assert replay.duplicate and replay.reservation == original_tool.reservation
        tool_result = controller.settle(original_tool.reservation, actual={BudgetDimension.TOOL_CALLS: 1})
        assert tool_result.reservation.status == BudgetReservationState.SETTLED
        assert tool_result.account.overrun == settled.account.overrun
    finally:
        service.stop()


def test_same_run_partial_renewals_preserve_the_a04_reservation_vectors(tmp_path) -> None:
    d = BudgetDimension
    service = service_for(tmp_path, responsibility_config=ResponsibilityConfig(
        initial_model_output_tokens=2_048,
        renewal_model_output_tokens=2_048,
        default_hard_limits={
            d.MODEL_INVOCATIONS: 8, d.MODEL_INPUT_TOKENS: 400_000, d.MODEL_OUTPUT_TOKENS: 16_384,
            d.ACTIVE_MILLISECONDS: 485_000, d.TOOL_CALLS: 16, d.RETRIES: 0, d.PROACTIVE_CONTACTS: 0,
        },
    ))
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:a04-partial")
        controller = RunBudgetController(service.responsibilities)
        initial = controller.ensure_segment(run_id)

        def reserve_model(segment, ordinal, input_tokens=16_494):
            return controller.reserve_model_invocation(
                segment, operation_id=f"model:{ordinal}", renewal=renewal_context(f"model:{ordinal}"),
                estimated_input_tokens=input_tokens, estimated_output_tokens=2_048,
                estimated_active_milliseconds=305_000,
            )

        first = reserve_model(initial, 1, input_tokens=13_057)
        assert first.reserved and first.reservation is not None
        first_actual = {d.MODEL_INVOCATIONS: 1, d.MODEL_INPUT_TOKENS: 10_134,
                        d.MODEL_OUTPUT_TOKENS: 475, d.ACTIVE_MILLISECONDS: 12_940}
        controller.settle(first.reservation, actual=first_actual)
        reads = controller.reserve_tool_batch(
            first.segment, operation_id="two-read-tools", tool_calls=2,
            estimated_tool_active_milliseconds=60_000, renewal=renewal_context("discover"),
        )
        assert reads.reserved and reads.reservation is not None
        read_actual = {d.TOOL_CALLS: 2, d.TOOL_ACTIVE_MILLISECONDS: 2}
        controller.settle(reads.reservation, actual=read_actual)

        second = reserve_model(reads.segment, 2)
        assert second.renewal_decision is not None
        assert second.renewal_decision.outcome == BudgetRenewalOutcome.PARTIALLY_APPROVED
        assert second.renewal_decision.approved == {d.MODEL_OUTPUT_TOKENS: 2_048}
        assert second.reserved and second.reservation is not None
        assert second.reservation.grant_id == second.segment.grant.grant_id
        assert second.segment.grant.renewal_id == second.renewal_decision.renewal_id
        assert second.segment.account.consumed == {**first_actual, **read_actual}
        replay = reserve_model(second.segment, 2)
        assert replay.duplicate and replay.reservation == second.reservation
        assert replay.segment.account.reserved == second.reservation.requested

        # Tools still use the original allowance after an output-only grant.
        tools = controller.reserve_tool_batch(
            second.segment, operation_id="remaining-tools", tool_calls=14,
            renewal=renewal_context("remaining-tools"),
        )
        assert tools.reserved and tools.reservation is not None
        assert tools.renewal_decision is None
        controller.settle(tools.reservation, actual={d.TOOL_CALLS: 14})
        blocked = controller.reserve_tool_batch(
            tools.segment, operation_id="beyond-tool-hard-limit", tool_calls=1,
            renewal=renewal_context("beyond-tool-hard-limit"),
        )
        assert blocked.kind == BudgetReservationOutcomeKind.REJECTED and blocked.reservation is None

        next_actual = {d.MODEL_INVOCATIONS: 1, d.MODEL_INPUT_TOKENS: 16_494,
                       d.MODEL_OUTPUT_TOKENS: 2_048, d.ACTIVE_MILLISECONDS: 12_940}
        segment = second.segment
        for ordinal in range(2, 9):
            admitted = second if ordinal == 2 else reserve_model(segment, ordinal)
            assert admitted.reserved and admitted.reservation is not None
            assert admitted.renewal_decision is not None
            assert admitted.renewal_decision.approved == {d.MODEL_OUTPUT_TOKENS: 2_048}
            settled = controller.settle(admitted.reservation, actual=next_actual)
            segment = admitted.segment
        assert settled.account.consumed[d.MODEL_INVOCATIONS] == 8
        assert settled.account.consumed[d.MODEL_OUTPUT_TOKENS] == 475 + 7 * 2_048
        assert settled.account.consumed[d.TOOL_CALLS] == 16
        assert not settled.account.reserved and not settled.account.overrun
        exhausted = reserve_model(segment, 9)
        assert exhausted.kind == BudgetReservationOutcomeKind.REJECTED and exhausted.reservation is None

        grants, _ = service.responsibilities.list_budget_grants(initial.account.account_id)
        assert len(grants) == 8 and initial.grant in grants
        reservations, _ = service.responsibilities.list_budget_reservations(initial.account.account_id)
        assert len(reservations) == 10
        assert all(item.run_id == run_id and item.status == BudgetReservationState.SETTLED for item in reservations)
    finally:
        service.stop()


def test_same_run_carryover_cannot_reuse_inflight_or_uncertain_allowance(tmp_path) -> None:
    d = BudgetDimension
    service = service_for(tmp_path, responsibility_config=ResponsibilityConfig(
        initial_model_output_tokens=100,
        renewal_model_output_tokens=100,
        default_hard_limits={d.MODEL_INVOCATIONS: 8, d.TOOL_CALLS: 3},
    ))
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:carryover-unknown")
        controller = RunBudgetController(service.responsibilities)
        initial = controller.ensure_segment(run_id)
        first = controller.reserve_model_invocation(
            initial, operation_id="first", estimated_output_tokens=100, renewal=renewal_context("first"),
        )
        assert first.reservation is not None
        controller.settle(first.reservation, actual={d.MODEL_INVOCATIONS: 1, d.MODEL_OUTPUT_TOKENS: 20})
        renewed = controller.reserve_model_invocation(
            first.segment, operation_id="renewed", estimated_output_tokens=100, renewal=renewal_context("renewed"),
        )
        assert renewed.reservation is not None and renewed.segment.grant.amounts == {d.MODEL_OUTPUT_TOKENS: 100}

        gate = Barrier(2)

        def reserve_two_tools(ordinal):
            gate.wait(timeout=5)
            return controller.reserve_tool_batch(
                renewed.segment, operation_id=f"two-tools:{ordinal}", tool_calls=2,
                renewal=renewal_context("two-tools"),
            )

        with ThreadPoolExecutor(2) as pool:
            outcomes = list(pool.map(reserve_two_tools, (1, 2)))
        assert {item.kind for item in outcomes} == {
            BudgetReservationOutcomeKind.RESERVED, BudgetReservationOutcomeKind.REJECTED,
        }
        admitted = next(item for item in outcomes if item.reserved)
        assert admitted.reservation is not None
        uncertain = controller.mark_uncertain(admitted.reservation)
        assert uncertain.reservation.status == BudgetReservationState.UNCERTAIN
        assert uncertain.account.reserved == {**renewed.reservation.requested, d.TOOL_CALLS: 2}
        assert uncertain.account.consumed == {d.MODEL_INVOCATIONS: 1, d.MODEL_OUTPUT_TOKENS: 20}

        # One tool slot is left, but uncertainty cannot newly open carryover.
        blocked = controller.reserve_tool_batch(
            renewed.segment, operation_id="needs-carryover", tool_calls=1, renewal=renewal_context("unknown"),
        )
        assert blocked.kind == BudgetReservationOutcomeKind.FUSED
        assert blocked.renewal_decision.reason_codes == ("uncertain_effect",)
        assert blocked.segment.account.reserved == uncertain.account.reserved
        with pytest.raises(HubRuntimeError) as rejected:
            controller.release(admitted.reservation)
        assert rejected.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT

        # Do not widen the existing uncertainty rule into a global stop.
        from_original_grant = controller.reserve_tool_batch(
            initial, operation_id="within-original", tool_calls=1, renewal=renewal_context("within-original"),
        )
        assert from_original_grant.reserved and from_original_grant.renewal_decision is None
        assert from_original_grant.segment.account.reserved[d.TOOL_CALLS] == 3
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


def test_model_observation_reads_exact_grant_and_current_account_without_mutation(tmp_path) -> None:
    service = service_for(tmp_path, responsibility_config=constrained_config())
    service.start()
    try:
        run_id = register_run(service, "lifecycle-budget:observe")
        other_id = register_run(service, "lifecycle-budget:other")
        controller = RunBudgetController(service.responsibilities)
        initial = controller.ensure_segment(run_id)
        other = controller.ensure_segment(other_id)
        admitted = controller.reserve_model_invocation(
            initial, operation_id="first", estimated_output_tokens=2_000, renewal=renewal_context("first"),
        )
        assert admitted.reservation is not None
        # The observer must not trust the cached account snapshot in `initial`.
        observed = controller.observe(initial)
        assert observed is not None
        assert observed.account.revision == admitted.segment.account.revision
        assert observed.account.reserved[BudgetDimension.MODEL_OUTPUT_TOKENS] == 2_000
        assert observed.grant_available[BudgetDimension.TOOL_CALLS] == 1
        assert service.responsibilities.observe_run_budget(other_id, initial.grant) is None
        assert service.responsibilities.observe_run_budget(run_id, other.grant) is None

        controller.settle(admitted.reservation, actual={
            BudgetDimension.MODEL_INVOCATIONS: 1, BudgetDimension.MODEL_OUTPUT_TOKENS: 500,
        })
        renewed = controller.reserve_model_invocation(
            admitted.segment, operation_id="second", estimated_output_tokens=2_000, renewal=renewal_context("second"),
        )
        assert renewed.reservation is not None
        replay = controller.reserve_model_invocation(
            renewed.segment, operation_id="second", estimated_output_tokens=2_000, renewal=renewal_context("second"),
        )
        assert replay.duplicate and replay.reservation == renewed.reservation
        assert replay.segment.account == renewed.segment.account
        observed = controller.observe(renewed.segment)
        assert observed is not None
        assert observed.last_renewal == BudgetRenewalOutcome.APPROVED
        assert observed.account.consumed[BudgetDimension.MODEL_OUTPUT_TOKENS] == 500
        assert observed.account_available[BudgetDimension.TOOL_CALLS] == 1
        assert BudgetDimension.TOOL_CALLS not in observed.grant_available
        assert not observed.uncertain_reservation
        assert service.responsibilities.get_budget_account(initial.account.account_id) == observed.account

        status = render_run_budget_status(
            observed, model_headroom=2_000, model_time_reservation=1_000,
            model_hard_remaining=None, tool_hard_remaining=2, active_remaining_seconds=500, planning_window=3,
        )
        assert "工具次数：0 / 0 / 1 / 1 / —" in status
        assert "接近执行边界" in status
        assert "尚未批准" in status
        uncertain = controller.mark_uncertain(renewed.reservation)
        observed = controller.observe(renewed.segment)
        assert observed is not None and observed.uncertain_reservation
        assert observed.account == uncertain.account
    finally:
        service.stop()
