"""Fixed numeric budget observations for an already owner-validated Run."""
from __future__ import annotations

import hashlib

from .responsibility.contracts import (
    BudgetAccountSnapshot, BudgetDimension, BudgetOwnerKind, BudgetReservation,
    BudgetRenewalRecord,
)


_RENEWAL_REASONS = frozenset({"budget_overrun", "uncertain_effect", "no_observable_progress",
    "user_approval_required", "dimension_requires_policy", "hard_limit_exhausted",
    "observable_progress", "auto_segment_or_hard_limit",
    "settled_usage_budget_review", "unchanged_usage_review_limit"})


def _budget_operation_projection(repository, account: BudgetAccountSnapshot, run_id: str) -> dict:
    try:
        reservations, reservation_cursor = repository.list_budget_reservations(account.account_id, limit=32)
        renewals, renewal_cursor = repository.list_budget_renewals(account.account_id, limit=32)
        if len(reservations) > 32 or len(renewals) > 32 or any(
            not isinstance(row, BudgetReservation) or row.account_id != account.account_id or row.run_id != run_id
            for row in reservations
        ) or any(not isinstance(row, BudgetRenewalRecord)
            or row.request.account_id != account.account_id or row.request.run_id != run_id
            or row.request.renewal_id != row.decision.renewal_id for row in renewals):
            return {"status": "unavailable"}
        def ref(value: str) -> str:
            return hashlib.sha256(value.encode("utf-8")).hexdigest()
        def vector(value) -> dict:
            return {dimension.value: value[dimension] for dimension in BudgetDimension if dimension in value}
        return {"status": "observed", "record_limit": 32,
            "has_more_reservations": reservation_cursor is not None, "has_more_renewals": renewal_cursor is not None,
            "progress_signature_is_semantic": False,
            "reservations": [{"reservation_ref_sha256": ref(row.reservation_id),
                "operation_fingerprint": row.operation_fingerprint, "status": row.status.value,
                "requested": vector(row.requested), "actual": vector(row.actual)} for row in reservations],
            "renewals": [{"renewal_ref_sha256": ref(row.request.renewal_id),
                "outcome": row.decision.outcome.value, "requested": vector(row.request.requested),
                "approved": vector(row.decision.approved),
                "reason_codes": [reason for reason in row.decision.reason_codes if reason in _RENEWAL_REASONS],
                "reason_codes_known": all(reason in _RENEWAL_REASONS for reason in row.decision.reason_codes)} for row in renewals]}
    except Exception:
        return {"status": "unavailable"}


def conversation_budget_projection(application, run_id: str) -> dict:
    result = {'account': {'status': 'unavailable'}, 'live_policy': {'status': 'unavailable'},
        'snapshot_relation': 'same_owner_non_atomic_reads', 'estimated_tokens_are_not_billing_caps': True,
        'operations': {'status': 'unavailable'}}
    try:
        account = application.runtime_state.responsibilities.get_standalone_run_budget(run_id)
        if account is None:
            result['account'] = {'status': 'not_observed_standalone', 'all_budget_absent_claimed': False}
        elif isinstance(account, BudgetAccountSnapshot) and account.owner_kind == BudgetOwnerKind.RUN and account.owner_id == run_id:
            result['account'] = {'status': 'observed', 'owner_binding': 'exact_standalone_run',
                'revision': account.revision, 'metering_state': account.metering_state.value,
                **{name: {dimension.value: vector[dimension] for dimension in BudgetDimension if dimension in vector}
                    for name in ('hard_limits', 'granted', 'reserved', 'consumed', 'overrun')
                    for vector in (getattr(account, name),)}}
            result['operations'] = _budget_operation_projection(application.runtime_state.responsibilities, account, run_id)
    except Exception:
        pass
    try:
        settings = application.module01_runtime_settings()
        actual = application.agent_runner.config
        responsibilities = application.runtime_state.responsibilities.config
        retry = application.llm_core_runtime.runtime_config.retry
        if actual != settings.agent or responsibilities != settings.responsibility:
            return result
        selected = application.personality_model.snapshot()
        binding = selected.binding
        enabled = [channel for channel in application.llm_core_runtime.channels_config.channels if channel.enabled]
        sole_route_matches = (binding is not None and len(enabled) == 1
            and enabled[0].channel_id == binding.channel_id and len(enabled[0].models) == 1
            and enabled[0].models[0].model_id == binding.model_id)
        result['live_policy'] = {'status': 'observed', 'settings_revision': settings.revision,
            'hard_limits': {dimension.value: value for dimension, value in responsibilities.default_hard_limits.items()},
            'agent_max_active_seconds': actual.max_active_seconds,
            'agent_max_context_tokens': actual.max_context_tokens, 'reserved_output_tokens': actual.reserved_output_tokens,
            'provider_retry': {key: getattr(retry, key) for key in ('max_retries', 'max_reconnects',
                'timeout_seconds', 'total_timeout_seconds', 'timeout_is_hard_ceiling', 'timeout_is_fixed_budget')},
            'personality_status': selected.status.value,
            'personality_matches_sole_enabled_model': sole_route_matches,
            'sole_enabled_model_max_tokens': enabled[0].models[0].default_parameters.get('max_tokens')
                if sole_route_matches and type(enabled[0].models[0].default_parameters.get('max_tokens')) is int else None,
            'agent_active_boundary_is_not_inflight_provider_preemption': True}
    except Exception:
        pass
    return result
