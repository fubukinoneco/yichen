from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from enum import StrEnum
from typing import Mapping, Protocol

from .contracts import canonical_json_hash
from .contracts.common import RunId
from .errors import HubRuntimeError
from .responsibility.config import ResponsibilityConfig
from .responsibility.contracts import (
    BudgetAccountSnapshot,
    BudgetDimension,
    BudgetGrant,
    BudgetMeteringState,
    BudgetMutationResult,
    BudgetOwnerKind,
    BudgetRenewalDecision,
    BudgetRenewalOutcome,
    BudgetRenewalRequest,
    BudgetReservation,
    BudgetReservationState,
    BudgetVector,
    EvidenceReference,
    RunBudgetObservation,
)
from .responsibility.errors import (
    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
    HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
)


class ResponsibilityBudgetPort(Protocol):
    """The narrow M02 budget surface consumed by the lifecycle controller."""

    @property
    def config(self) -> ResponsibilityConfig: ...

    def ensure_run_budget(
        self,
        run_id: RunId,
        *,
        producer_id: str,
        idempotency_key: str,
        hard_limits: BudgetVector | None = None,
        metering_state: BudgetMeteringState = BudgetMeteringState.PARTIALLY_METERED,
        reason: str = "initial Run compute-segment grant",
    ) -> BudgetMutationResult: ...

    def ensure_managed_child_budget(
        self, run_id: RunId, *, owner_run_id: RunId,
        producer_id: str, idempotency_key: str,
    ) -> BudgetMutationResult: ...

    def reserve_budget(
        self,
        account_id: str,
        grant_id: str,
        run_id: RunId,
        *,
        producer_id: str,
        idempotency_key: str,
        operation_fingerprint: str,
        requested: BudgetVector,
    ) -> BudgetMutationResult: ...

    def settle_budget(
        self,
        reservation_id: str,
        *,
        producer_id: str,
        idempotency_key: str,
        actual: BudgetVector,
    ) -> BudgetMutationResult: ...

    def get_budget_reservation(self, reservation_id: str) -> BudgetReservation: ...

    def reconcile_uncertain_budget(
        self,
        reservation_id: str,
        *,
        producer_id: str,
        idempotency_key: str,
        target: BudgetReservationState,
        reconciliation_reference: EvidenceReference,
        actual: BudgetVector | None = None,
    ) -> BudgetMutationResult: ...

    def release_budget(
        self,
        reservation_id: str,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> BudgetMutationResult: ...

    def mark_budget_uncertain(
        self,
        reservation_id: str,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> BudgetMutationResult: ...

    def review_renewal(
        self,
        request: BudgetRenewalRequest,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> BudgetMutationResult: ...

    def budget_progress_signature(self, account_id: str, run_id: RunId) -> str: ...

    def observe_run_budget(self, run_id: RunId, grant: BudgetGrant) -> RunBudgetObservation | None: ...


@dataclass(frozen=True, slots=True)
class BudgetSegment:
    """A Run's budget account and the grant that anchors its reservations."""

    run_id: RunId
    account: BudgetAccountSnapshot
    grant: BudgetGrant


@dataclass(frozen=True, slots=True)
class BudgetRenewalContext:
    """Host-owned operation context, separate from task progress evidence."""

    # Only account/Run bindings are checked here. The owner reads its own
    # signature; neither these fields nor the summary can certify progress.
    progress_state: Mapping[str, object]
    progress_summary: str
    requested_at: datetime
    requires_user_approval: bool = False
    has_uncertain_effect: bool = False


class BudgetReservationOutcomeKind(StrEnum):
    RESERVED = "reserved"
    REQUIRES_USER = "requires_user"
    REJECTED = "rejected"
    FUSED = "fused"
    EXHAUSTED = "exhausted"
    CONFLICT = "conflict"


@dataclass(frozen=True, slots=True)
class BudgetReservationOutcome:
    kind: BudgetReservationOutcomeKind
    segment: BudgetSegment
    reservation: BudgetReservation | None = None
    renewal_decision: BudgetRenewalDecision | None = None
    duplicate: bool = False
    error: HubRuntimeError | None = None

    @property
    def reserved(self) -> bool:
        return self.kind == BudgetReservationOutcomeKind.RESERVED


class BudgetControllerInvariantError(RuntimeError):
    pass


def progress_signature_for_state(progress_state: Mapping[str, object]) -> str:
    """Hash caller-owned auditable state; never accept a model-reported signature."""

    return canonical_json_hash(progress_state)


def budget_operation_fingerprint(
    run_id: RunId,
    operation_kind: str,
    operation_id: str,
) -> str:
    normalized_kind = _required_text(operation_kind, field_name="operation_kind")
    normalized_id = _required_text(operation_id, field_name="operation_id")
    return canonical_json_hash(
        {
            "namespace": "beichen.lifecycle_budget.operation.v1",
            "run_id": run_id,
            "operation_kind": normalized_kind,
            "operation_id": normalized_id,
        }
    )


class RunBudgetController:
    """Reserve and reconcile one uniform soft-budget account per Run segment."""

    def __init__(
        self,
        service: ResponsibilityBudgetPort,
        *,
        producer_id: str = "beichen.lifecycle_budget",
    ) -> None:
        self._service = service
        self._producer_id = _required_text(producer_id, field_name="producer_id")

    @property
    def model_output_token_estimate(self) -> int:
        """Reserve configured output headroom without limiting provider generation."""

        return self._service.config.renewal_model_output_tokens

    def observe(self, segment: BudgetSegment) -> RunBudgetObservation | None:
        if segment.account.owner_kind != BudgetOwnerKind.RUN or segment.account.owner_id != segment.run_id:
            return None
        return self._service.observe_run_budget(segment.run_id, segment.grant)

    def ensure_segment(
        self,
        run_id: RunId,
        *,
        hard_limits: BudgetVector | None = None,
        metering_state: BudgetMeteringState = BudgetMeteringState.PARTIALLY_METERED,
        budget_owner_run_id: RunId | None = None,
    ) -> BudgetSegment:
        shared = budget_owner_run_id is not None and budget_owner_run_id != run_id
        if shared:
            if hard_limits is not None:
                raise ValueError("managed children cannot reset the original budget limits")
            result = self._service.ensure_managed_child_budget(
                run_id, owner_run_id=budget_owner_run_id,
                producer_id=self._producer_id,
                idempotency_key=self._idempotency_key("ensure-managed", run_id),
            )
        else:
            result = self._service.ensure_run_budget(
                run_id,
                producer_id=self._producer_id,
                idempotency_key=self._idempotency_key("ensure", run_id),
                hard_limits=hard_limits,
                metering_state=metering_state,
                reason="initial uniform Run compute-segment grant",
            )
        if result.grant is None:
            raise BudgetControllerInvariantError(
                "ensure_run_budget returned an account without an initial grant"
            )
        self._validate_grant(result.account, result.grant, budget_owner_run_id if shared else run_id)
        return BudgetSegment(run_id=run_id, account=result.account, grant=result.grant)

    def reserve_model_invocation(
        self,
        segment: BudgetSegment,
        *,
        operation_id: str,
        renewal: BudgetRenewalContext,
        estimated_active_milliseconds: int | None = None,
        estimated_input_tokens: int | None = None,
        estimated_output_tokens: int | None = None,
    ) -> BudgetReservationOutcome:
        requested: BudgetVector = {BudgetDimension.MODEL_INVOCATIONS: 1}
        if estimated_active_milliseconds is not None:
            requested[BudgetDimension.ACTIVE_MILLISECONDS] = _positive_int(
                estimated_active_milliseconds,
                field_name="estimated_active_milliseconds",
            )
        if estimated_input_tokens is not None:
            requested[BudgetDimension.MODEL_INPUT_TOKENS] = _positive_int(
                estimated_input_tokens,
                field_name="estimated_input_tokens",
            )
        if estimated_output_tokens is not None:
            requested[BudgetDimension.MODEL_OUTPUT_TOKENS] = _positive_int(
                estimated_output_tokens,
                field_name="estimated_output_tokens",
            )
        return self._reserve_with_one_renewal(
            segment,
            operation_kind="model_invocation",
            operation_id=operation_id,
            requested=requested,
            renewal=renewal,
        )

    def reserve_tool_batch(
        self,
        segment: BudgetSegment,
        *,
        operation_id: str,
        tool_calls: int,
        renewal: BudgetRenewalContext,
        estimated_tool_active_milliseconds: int | None = None,
    ) -> BudgetReservationOutcome:
        requested: BudgetVector = {
            BudgetDimension.TOOL_CALLS: _positive_int(
                tool_calls,
                field_name="tool_calls",
            )
        }
        if estimated_tool_active_milliseconds is not None:
            requested[BudgetDimension.TOOL_ACTIVE_MILLISECONDS] = _positive_int(
                estimated_tool_active_milliseconds,
                field_name="estimated_tool_active_milliseconds",
            )
        return self._reserve_with_one_renewal(
            segment,
            operation_kind="tool_batch",
            operation_id=operation_id,
            requested=requested,
            renewal=renewal,
        )

    def settle(
        self,
        reservation: BudgetReservation,
        *,
        actual: BudgetVector,
    ) -> BudgetMutationResult:
        return self._service.settle_budget(
            reservation.reservation_id,
            producer_id=self._producer_id,
            idempotency_key=self._idempotency_key(
                "settle", reservation.reservation_id
            ),
            actual=actual,
        )

    def settle_recovered_model_invocation(
        self,
        segment: BudgetSegment,
        reservation: BudgetReservation,
        *,
        invocation_id: str,
        actual: BudgetVector,
        evidence: EvidenceReference,
    ) -> BudgetMutationResult:
        current = self._service.get_budget_reservation(reservation.reservation_id)
        mutable_fields = {"status", "actual", "reconciliation_reference", "updated_at"}
        if (
            reservation.status != BudgetReservationState.RESERVED
            or reservation.run_id != segment.run_id
            or reservation.account_id != segment.account.account_id
            or reservation.operation_fingerprint != budget_operation_fingerprint(
                segment.run_id, "model_invocation", invocation_id,
            )
            or reservation.model_dump(exclude=mutable_fields) != current.model_dump(exclude=mutable_fields)
            or (
                current.status == BudgetReservationState.SETTLED
                and (current.actual != actual or current.reconciliation_reference not in (None, evidence))
            )
        ):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "Recovered model usage does not match its original budget reservation.",
            )

        # The budget commit can precede the result's budget-child marker.
        if current.status == BudgetReservationState.UNCERTAIN or (
            current.status == BudgetReservationState.SETTLED
            and current.reconciliation_reference is not None
        ):
            return self._service.reconcile_uncertain_budget(
                reservation.reservation_id,
                producer_id=self._producer_id,
                idempotency_key=self._idempotency_key("reconcile-model-result", reservation.reservation_id),
                target=BudgetReservationState.SETTLED,
                reconciliation_reference=evidence,
                actual=actual,
            )
        return self.settle(reservation, actual=actual)

    def mark_uncertain(
        self,
        reservation: BudgetReservation,
    ) -> BudgetMutationResult:
        return self._service.mark_budget_uncertain(
            reservation.reservation_id,
            producer_id=self._producer_id,
            idempotency_key=self._idempotency_key(
                "uncertain", reservation.reservation_id
            ),
        )

    def release(self, reservation: BudgetReservation) -> BudgetMutationResult:
        return self._service.release_budget(
            reservation.reservation_id,
            producer_id=self._producer_id,
            idempotency_key=self._idempotency_key(
                "release", reservation.reservation_id
            ),
        )

    def _reserve_with_one_renewal(
        self,
        segment: BudgetSegment,
        *,
        operation_kind: str,
        operation_id: str,
        requested: BudgetVector,
        renewal: BudgetRenewalContext,
    ) -> BudgetReservationOutcome:
        fingerprint = budget_operation_fingerprint(
            segment.run_id,
            operation_kind,
            operation_id,
        )
        reserve_key = self._idempotency_key("reserve", fingerprint)
        try:
            result = self._reserve(segment, reserve_key, fingerprint, requested)
        except HubRuntimeError as exc:
            classified = self._classified_failure(segment, exc)
            if classified is not None:
                if classified.kind != BudgetReservationOutcomeKind.EXHAUSTED:
                    return classified
            else:
                raise
        else:
            return self._reserved_outcome(segment, result)

        # A child may spend the parent's admitted allowance, not renew it into a
        # fresh compute segment. Only the original owner reviews any extension.
        if segment.account.owner_kind.value == "run" and segment.account.owner_id != segment.run_id:
            return classified

        renewal_result = self._review_renewal(
            segment,
            fingerprint=fingerprint,
            requested=requested,
            context=renewal,
        )
        if isinstance(renewal_result, BudgetReservationOutcome):
            return renewal_result

        decision = renewal_result.renewal_decision
        if decision is None:
            raise BudgetControllerInvariantError(
                "review_renewal returned no renewal decision"
            )
        renewed_segment = BudgetSegment(
            run_id=segment.run_id,
            account=renewal_result.account,
            grant=renewal_result.grant or segment.grant,
        )
        if decision.outcome not in {
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.PARTIALLY_APPROVED,
        }:
            return BudgetReservationOutcome(
                kind=_renewal_outcome_kind(decision.outcome),
                segment=renewed_segment,
                renewal_decision=decision,
                duplicate=renewal_result.duplicate,
            )
        if renewal_result.grant is None:
            raise BudgetControllerInvariantError(
                "an approved renewal returned no budget grant"
            )
        self._validate_grant(
            renewal_result.account,
            renewal_result.grant,
            segment.run_id,
        )

        try:
            retried = self._reserve(
                renewed_segment,
                reserve_key,
                fingerprint,
                requested,
            )
        except HubRuntimeError as exc:
            classified = self._classified_failure(
                renewed_segment,
                exc,
                renewal_decision=decision,
            )
            if classified is not None:
                return classified
            raise
        return self._reserved_outcome(
            renewed_segment,
            retried,
            renewal_decision=decision,
        )

    def _reserve(
        self,
        segment: BudgetSegment,
        idempotency_key: str,
        fingerprint: str,
        requested: BudgetVector,
    ) -> BudgetMutationResult:
        return self._service.reserve_budget(
            segment.account.account_id,
            segment.grant.grant_id,
            segment.run_id,
            producer_id=self._producer_id,
            idempotency_key=idempotency_key,
            operation_fingerprint=fingerprint,
            requested=requested,
        )

    def _review_renewal(
        self,
        segment: BudgetSegment,
        *,
        fingerprint: str,
        requested: BudgetVector,
        context: BudgetRenewalContext,
    ) -> BudgetMutationResult | BudgetReservationOutcome:
        summary = _required_text(context.progress_summary, field_name="progress_summary")
        declared_account = context.progress_state.get("account_id")
        if declared_account is not None and declared_account != segment.account.account_id:
            raise ValueError("progress_state account_id does not match the budget segment")
        declared_run = context.progress_state.get("run_id")
        if declared_run is not None and declared_run != segment.run_id:
            raise ValueError("progress_state run_id does not match the budget segment")
        progress_signature = self._service.budget_progress_signature(
            segment.account.account_id,
            segment.run_id,
        )
        renewal_id = f"renew_{canonical_json_hash({'fingerprint': fingerprint})[:32]}"
        request = BudgetRenewalRequest(
            renewal_id=renewal_id,
            account_id=segment.account.account_id,
            run_id=segment.run_id,
            requested=requested,
            progress_signature=progress_signature,
            progress_summary=summary,
            requires_user_approval=context.requires_user_approval,
            has_uncertain_effect=context.has_uncertain_effect,
            created_at=context.requested_at,
        )
        try:
            return self._service.review_renewal(
                request,
                producer_id=self._producer_id,
                idempotency_key=self._idempotency_key("renew", fingerprint),
            )
        except HubRuntimeError as exc:
            classified = self._classified_failure(segment, exc)
            if classified is not None:
                return classified
            raise

    @staticmethod
    def _validate_grant(
        account: BudgetAccountSnapshot,
        grant: BudgetGrant,
        run_id: RunId,
    ) -> None:
        if grant.account_id != account.account_id or grant.run_id != run_id:
            raise BudgetControllerInvariantError(
                "budget grant does not belong to the Run segment account"
            )

    @staticmethod
    def _reserved_outcome(
        segment: BudgetSegment,
        result: BudgetMutationResult,
        *,
        renewal_decision: BudgetRenewalDecision | None = None,
    ) -> BudgetReservationOutcome:
        if result.reservation is None:
            raise BudgetControllerInvariantError(
                "reserve_budget returned no reservation"
            )
        return BudgetReservationOutcome(
            kind=BudgetReservationOutcomeKind.RESERVED,
            segment=BudgetSegment(
                run_id=segment.run_id,
                account=result.account,
                grant=segment.grant,
            ),
            reservation=result.reservation,
            renewal_decision=renewal_decision,
            duplicate=result.duplicate,
        )

    @staticmethod
    def _classified_failure(
        segment: BudgetSegment,
        error: HubRuntimeError,
        *,
        renewal_decision: BudgetRenewalDecision | None = None,
    ) -> BudgetReservationOutcome | None:
        if error.code == HUB_RESPONSIBILITY_BUDGET_EXHAUSTED:
            kind = BudgetReservationOutcomeKind.EXHAUSTED
        elif error.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT:
            kind = BudgetReservationOutcomeKind.CONFLICT
        else:
            return None
        return BudgetReservationOutcome(
            kind=kind,
            segment=segment,
            renewal_decision=renewal_decision,
            error=error,
        )

    def _idempotency_key(self, operation: str, stable_id: str) -> str:
        digest = canonical_json_hash(
            {
                "namespace": "beichen.lifecycle_budget.command.v1",
                "operation": operation,
                "stable_id": stable_id,
            }
        )
        return f"lifecycle-budget:{operation}:{digest}"


def _renewal_outcome_kind(
    outcome: BudgetRenewalOutcome,
) -> BudgetReservationOutcomeKind:
    mapping = {
        BudgetRenewalOutcome.REQUIRES_USER: BudgetReservationOutcomeKind.REQUIRES_USER,
        BudgetRenewalOutcome.REJECTED: BudgetReservationOutcomeKind.REJECTED,
        BudgetRenewalOutcome.FUSED: BudgetReservationOutcomeKind.FUSED,
    }
    try:
        return mapping[outcome]
    except KeyError as exc:
        raise BudgetControllerInvariantError(
            f"unsupported non-grant renewal outcome: {outcome}"
        ) from exc


def render_run_budget_status(
    observation: RunBudgetObservation | None,
    *,
    model_headroom: int,
    model_time_reservation: int,
    model_hard_remaining: int | None,
    tool_hard_remaining: int | None,
    active_remaining_seconds: int,
    planning_window: int,
) -> str:
    if observation is None:
        return "运行预算（宿主内部状态）：当前账户或授权段无法核实，余额未知；后续操作仍须宿主审核。"
    account = observation.account
    account_available = observation.account_available
    lines = [
        f"运行预算（宿主内部状态，修订 {account.revision}，本次模型调用预留前；计量 {account.metering_state.value}）",
        "各维度：已消耗 / 已预留 / 账户已授权 / 账户可用 / 账户硬限（未设为 —）。",
    ]
    for dimension, label in (
        (BudgetDimension.MODEL_INVOCATIONS, "模型次数"),
        (BudgetDimension.TOOL_CALLS, "工具次数"),
        (BudgetDimension.MODEL_INPUT_TOKENS, "输入 token"),
        (BudgetDimension.MODEL_OUTPUT_TOKENS, "输出 token"),
        (BudgetDimension.ACTIVE_MILLISECONDS, "模型活跃毫秒"),
        (BudgetDimension.TOOL_ACTIVE_MILLISECONDS, "工具活跃毫秒"),
    ):
        values = (
            account.consumed.get(dimension, 0), account.reserved.get(dimension, 0),
            account.granted.get(dimension, 0), account_available.get(dimension, 0),
            account.hard_limits.get(dimension, "—"),
        )
        lines.append(f"{label}：" + " / ".join(map(str, values)))
    count_limits = [
        f"{label}剩 {amount}" for label, amount in (("模型", model_hard_remaining), ("工具", tool_hard_remaining))
        if amount is not None
    ]
    lines.append("另有 Run 活跃时间约剩 " + str(active_remaining_seconds) + " 秒"
                 + ("；次数硬限制：" + "、".join(count_limits) if count_limits else "；未设额外次数硬限制"))
    if observation.last_renewal is not None:
        lines.append(f"最近续额审核：{observation.last_renewal.value}。")

    planned_minimum = {
        BudgetDimension.MODEL_INVOCATIONS: 1,
        BudgetDimension.MODEL_OUTPUT_TOKENS: model_headroom,
        BudgetDimension.ACTIVE_MILLISECONDS: model_time_reservation,
    }
    if any(account_available.get(dimension, 0) < amount for dimension, amount in planned_minimum.items()):
        lines.append("本次模型预留所需的已授权余额至少有一维不足；这不等于账户硬限耗尽，也不保证续额。")
    elif account_available.get(BudgetDimension.TOOL_CALLS, 0) <= planning_window:
        lines.append("已授权工具次数余量较低；下一批工具仍须宿主核对。")
    if account.overrun or observation.uncertain_reservation:
        lines.append("账户存在超额或未核实的预留；不得假定续额成功或重复未知效果。")
    planning_minimum = {
        **planned_minimum,
        BudgetDimension.MODEL_INVOCATIONS: max(1, planning_window),
        BudgetDimension.TOOL_CALLS: max(1, planning_window),
    }
    # Grants are a finite authorization envelope, not a rolling sum of spend.
    hard_near = any(
        hard - account.granted.get(dimension, 0) + account_available.get(dimension, 0) <= amount
        for dimension, amount in planning_minimum.items()
        if (hard := account.hard_limits.get(dimension)) is not None
    )
    if (hard_near
            or any(amount is not None and amount <= planning_window for amount in (model_hard_remaining, tool_hard_remaining))
            or active_remaining_seconds * 1_000 <= model_time_reservation):
        lines.append("接近执行边界：优先用已取得的证据收尾；没有新证据时不要继续试同一路径。")
    lines.append("这是北辰本地计量和预留，不是计费余额、上下文窗口或权限。确有下一步时提交实际已披露的操作；余额不足时视为有界续额意向，尚未批准，由宿主审核。不需要对外报告预算。")
    return "\n".join(lines)


def _required_text(value: str, *, field_name: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{field_name} must be non-empty text")
    normalized = value.strip()
    if len(normalized) > 4_096:
        raise ValueError(f"{field_name} exceeds 4096 characters")
    return normalized


def _positive_int(value: int, *, field_name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        raise ValueError(f"{field_name} must be a positive integer")
    return value


__all__ = [
    "BudgetControllerInvariantError",
    "BudgetRenewalContext",
    "BudgetReservationOutcome",
    "BudgetReservationOutcomeKind",
    "BudgetSegment",
    "ResponsibilityBudgetPort",
    "RunBudgetController",
    "budget_operation_fingerprint",
    "progress_signature_for_state",
]
