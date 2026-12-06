from __future__ import annotations

from dataclasses import dataclass

from .config import ResponsibilityConfig
from .contracts import (
    BudgetAccountSnapshot,
    BudgetDimension,
    BudgetOwnerKind,
    BudgetRenewalOutcome,
    BudgetRenewalRequest,
    BudgetVector,
)


@dataclass(frozen=True, slots=True)
class BudgetPolicyResult:
    outcome: BudgetRenewalOutcome
    approved: BudgetVector
    reason_codes: tuple[str, ...]
    no_progress_windows: int


class ResponsibilityBudgetPolicy:
    """Deterministic host review for the next bounded budget request."""

    def __init__(self, config: ResponsibilityConfig) -> None:
        self._config = config
        self._renewal_defaults = {
            BudgetDimension(dimension): amount
            for dimension, amount in config.renewal_grant().items()
            if amount > 0
        }

    def review(
        self,
        *,
        account: BudgetAccountSnapshot,
        request: BudgetRenewalRequest,
        previous_progress_signature: str | None,
        has_uncertain_effect: bool,
        has_uncertain_reservation: bool,
    ) -> BudgetPolicyResult:
        responsibility_checkpoint = account.owner_kind == BudgetOwnerKind.RESPONSIBILITY
        # For a standalone Run this counter is only the accounting guard for
        # repeated grant requests with no new settlement. Task progress is
        # observed separately, regardless of when grants have to be reviewed.
        no_progress_windows = (
            account.no_progress_windows + 1
            if previous_progress_signature == request.progress_signature
            else 0
        )
        unsupported = set(request.requested) - set(self._renewal_defaults)
        if account.overrun:
            return BudgetPolicyResult(
                outcome=BudgetRenewalOutcome.FUSED,
                approved={},
                reason_codes=("budget_overrun",),
                no_progress_windows=no_progress_windows,
            )
        if has_uncertain_effect or has_uncertain_reservation:
            return BudgetPolicyResult(
                outcome=BudgetRenewalOutcome.FUSED,
                approved={},
                reason_codes=("uncertain_effect",),
                no_progress_windows=no_progress_windows,
            )
        if no_progress_windows >= self._config.no_progress_review_windows:
            return BudgetPolicyResult(
                outcome=BudgetRenewalOutcome.FUSED,
                approved={},
                reason_codes=("no_observable_progress" if responsibility_checkpoint else "unchanged_usage_review_limit",),
                no_progress_windows=no_progress_windows,
            )
        if request.requires_user_approval or unsupported:
            return BudgetPolicyResult(
                outcome=BudgetRenewalOutcome.REQUIRES_USER,
                approved={},
                reason_codes=(
                    "user_approval_required"
                    if request.requires_user_approval
                    else "dimension_requires_policy",
                ),
                no_progress_windows=no_progress_windows,
            )
        auto_requested = {
            dimension: min(amount, self._renewal_defaults[dimension])
            for dimension, amount in request.requested.items()
        }
        approved = self._clip_to_hard_limits(account, auto_requested)
        if not approved:
            outcome = BudgetRenewalOutcome.REJECTED
            reasons = ("hard_limit_exhausted",)
        elif approved == request.requested:
            outcome = BudgetRenewalOutcome.APPROVED
            reasons = ("observable_progress" if responsibility_checkpoint else "settled_usage_budget_review",)
        else:
            outcome = BudgetRenewalOutcome.PARTIALLY_APPROVED
            reasons = ("auto_segment_or_hard_limit",)
        return BudgetPolicyResult(
            outcome=outcome,
            approved=approved,
            reason_codes=reasons,
            no_progress_windows=no_progress_windows,
        )

    @staticmethod
    def _clip_to_hard_limits(
        account: BudgetAccountSnapshot,
        requested: BudgetVector,
    ) -> BudgetVector:
        approved: BudgetVector = {}
        for dimension, amount in requested.items():
            hard_limit = account.hard_limits.get(dimension)
            allowed = (
                amount
                if hard_limit is None
                else min(
                    amount,
                    max(0, hard_limit - account.granted.get(dimension, 0)),
                )
            )
            if allowed > 0:
                approved[dimension] = allowed
        return approved


__all__ = ["BudgetPolicyResult", "ResponsibilityBudgetPolicy"]
