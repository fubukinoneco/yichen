"""Current budget values for the task owner, without a ledger or replay.

These reducers do not authorize effects. The task owner publishes their result
together with an attempt transition under its version check. Transport/tool
adapters remain responsible for authenticating measurements before settlement.
"""

from __future__ import annotations

from dataclasses import dataclass, field, replace
from enum import StrEnum

from .budget import (
    B06ConflictError,
    BudgetLimitVector,
    BudgetMode,
    BudgetPolicySnapshot,
    ReservationKind,
    SettlementDisposition,
    _add,
    _known_remaining_limits,
    _less_equal,
    _minimum,
    _budget_vector_to_limits,
    _step_input_capacity,
    _subtract,
    _usage_delta,
)
from .contracts import BudgetDecision, BudgetVector
from .progress import ProgressDisposition, ProgressFailureClass
from .measurements import (
    EFFECT_ONLY_BUDGET_DIMENSIONS,
    FRAMEWORK_BUDGET_DIMENSIONS,
    BudgetMeasurement,
    MeasuredBudgetVector,
    MeasurementState,
    RemainingBudgetVector,
)


class RuntimeBudgetConflict(B06ConflictError):
    """An invalid current-state transition, never a replay request."""


class BudgetEffectKind(StrEnum):
    PROVIDER = "provider"
    TOOL = "tool"
    CHILD = "child"


class RuntimeReservationStatus(StrEnum):
    RESERVED = "reserved"
    DISPATCHED = "dispatched"
    UNKNOWN = "unknown"


@dataclass(frozen=True, slots=True)
class RuntimeBudgetReservation:
    reservation_number: int
    attempt_ref: str
    kind: ReservationKind
    effect_kind: BudgetEffectKind
    reserved: BudgetLimitVector
    accounted: BudgetLimitVector
    retained: BudgetLimitVector
    status: RuntimeReservationStatus = RuntimeReservationStatus.RESERVED
    was_dispatched: bool = False
    not_executed: bool = False
    last_usage: MeasuredBudgetVector | None = None
    unknown_dimensions: tuple[str, ...] = ()
    measurement_ref: str | None = None
    child_reply_ref: str | None = None
    reply_usage_accounted: BudgetLimitVector = field(default_factory=BudgetLimitVector.zero)


@dataclass(frozen=True, slots=True)
class RuntimeBudgetState:
    policy: BudgetPolicySnapshot
    soft_remaining: BudgetLimitVector
    consumed: BudgetLimitVector
    remaining: RemainingBudgetVector
    reservations: tuple[RuntimeBudgetReservation, ...] = ()
    mode: BudgetMode = BudgetMode.ACTIVE
    fuse_dimensions: tuple[str, ...] = ()
    next_reservation_number: int = 1
    child_reply_grants: tuple[str, ...] = ()
    used_child_reply_grants: tuple[str, ...] = ()
    provider_reply_usage: BudgetLimitVector = field(default_factory=BudgetLimitVector.zero)

    @classmethod
    def initial(cls, policy: BudgetPolicySnapshot) -> RuntimeBudgetState:
        if type(policy) is not BudgetPolicySnapshot:
            raise TypeError("Runtime budget requires an accepted policy snapshot")
        return cls(
            policy=policy,
            soft_remaining=policy.initial_soft_tranche,
            consumed=BudgetLimitVector.zero(),
            remaining=RemainingBudgetVector(
                **{
                    name: BudgetMeasurement.known(getattr(policy.hard_limits, name))
                    for name in FRAMEWORK_BUDGET_DIMENSIONS
                }
            ),
        )

    def reservation(self, number: int) -> RuntimeBudgetReservation:
        if type(number) is not int or number < 1:
            raise ValueError("Reservation number must be a positive integer")
        for item in self.reservations:
            if item.reservation_number == number:
                return item
        raise RuntimeBudgetConflict("Budget reservation is absent or already settled")


@dataclass(frozen=True, slots=True)
class RuntimeBudgetGrant:
    state: RuntimeBudgetState
    decision: BudgetDecision
    reservation: RuntimeBudgetReservation | None
    granted_input_tokens: int = 0


@dataclass(frozen=True, slots=True)
class RuntimeBudgetSettlement:
    state: RuntimeBudgetState
    reservation_number: int
    attempt_ref: str
    disposition: SettlementDisposition
    cumulative_usage: MeasuredBudgetVector
    measurement_ref: str
    released: BudgetLimitVector
    unresolved: bool


@dataclass(frozen=True, slots=True)
class RuntimeProgressFacts:
    """Controller-observed business progress, without a replay envelope."""

    failure_class: ProgressFailureClass = ProgressFailureClass.NONE
    disposition: ProgressDisposition = ProgressDisposition.NO_PROGRESS
    marginal_value_bps: int = 0
    child_allocation_authorized: bool = False

    def __post_init__(self):
        if (type(self.failure_class) is not ProgressFailureClass
                or type(self.disposition) is not ProgressDisposition
                or type(self.marginal_value_bps) is not int
                or not 0 <= self.marginal_value_bps <= 10_000
                or type(self.child_allocation_authorized) is not bool):
            raise ValueError("Progress facts must be typed controller observations")


@dataclass(frozen=True, slots=True)
class RuntimeContinuation:
    state: RuntimeBudgetState
    decision: BudgetDecision | str
    reason: str


def ensure_runtime_capacity(state: RuntimeBudgetState, *, required: BudgetLimitVector) -> RuntimeBudgetState:
    """Authorize only an actual operation's missing soft capacity, once.

    A controller-observed soft shortfall is the existing justified-retry case.
    No model-authored progress score or per-turn continuation record is needed.
    Hard limits, outstanding liabilities and management tranche caps still bind.
    """
    if type(required) is not BudgetLimitVector:
        raise TypeError("Capacity requires an accepted operation reservation")
    if state.mode is not BudgetMode.ACTIVE or _less_equal(required, state.soft_remaining):
        return state
    root = _known_remaining_limits(state.remaining)
    if root is None or not _less_equal(required, root):
        return state
    missing = _subtract(required, state.soft_remaining, clamp=True)
    grant = _minimum(missing, state.policy.maximum_continuation_tranche)
    if grant.is_zero():
        return state
    return replace(state, soft_remaining=_add(state.soft_remaining, grant))


def continue_runtime_budget(
    state: RuntimeBudgetState, *, requested: BudgetVector, facts: RuntimeProgressFacts,
) -> RuntimeContinuation:
    """Preserve continuation/closure rules without scanning settled attempts.

    The owner consumes the associated progress command once. This reducer does
    not authenticate model claims and cannot authorize a physical effect.
    """
    if type(requested) is not BudgetVector or type(facts) is not RuntimeProgressFacts:
        raise TypeError("Continuation needs accepted budget and progress values")
    if any(item.kind is ReservationKind.STEP for item in state.reservations):
        raise RuntimeBudgetConflict("Provider accounting must finish before continuation")
    if state.mode is BudgetMode.CLOSURE_ONLY:
        raise RuntimeBudgetConflict("Bounded closure cannot be renewed")
    if state.mode is BudgetMode.FUSED:
        return RuntimeContinuation(state, BudgetDecision.EMERGENCY_FUSED, "budget_fused")
    root = _known_remaining_limits(state.remaining)
    fatal = facts.failure_class in {
        ProgressFailureClass.CREDENTIAL, ProgressFailureClass.POLICY_REJECTED,
        ProgressFailureClass.PERMANENT, ProgressFailureClass.PROTOCOL,
        ProgressFailureClass.CANCELLED, ProgressFailureClass.OUTCOME_UNKNOWN,
    }
    if (not fatal and requested.is_zero() and root is not None
            and _step_input_capacity(effective_input_tokens=1,
                template=state.policy.maximum_step_attempt_reservation,
                soft=state.soft_remaining, root=root) > 0):
        return RuntimeContinuation(state, "retained", "current_soft_capacity")
    desired = _budget_vector_to_limits(requested)
    grant = (BudgetLimitVector.zero() if root is None else
             _minimum(desired, state.policy.maximum_continuation_tranche, root))
    valuable = not fatal and (
        facts.child_allocation_authorized
        or facts.marginal_value_bps >= state.policy.minimum_marginal_value_bps
        or facts.disposition is ProgressDisposition.JUSTIFIED_RETRY)
    if valuable and not grant.is_zero():
        return RuntimeContinuation(
            replace(state, soft_remaining=_add(state.soft_remaining, grant)),
            BudgetDecision.APPROVED if grant == desired else BudgetDecision.REDUCED,
            "observed_progress")
    closure = (BudgetLimitVector.zero() if root is None else
               _minimum(state.policy.closure_tranche, root))
    if not closure.is_zero():
        return RuntimeContinuation(
            replace(state, mode=BudgetMode.CLOSURE_ONLY, soft_remaining=closure),
            BudgetDecision.REFUSED, "bounded_closure_only")
    return RuntimeContinuation(
        replace(state, mode=BudgetMode.FUSED), BudgetDecision.EMERGENCY_FUSED,
        "closure_capacity_unavailable")


def _child_lease_limits(vector: BudgetLimitVector) -> BudgetLimitVector:
    if vector.main_lease_ms == 0:
        return vector
    return vector.model_copy(update={
        "main_lease_ms": 0,
        "child_lease_ms": max(vector.main_lease_ms, vector.child_lease_ms),
    })


def current_child_tranche_limits(vector: BudgetVector) -> BudgetLimitVector:
    """Current-task reservations retain every actual tool profile dimension."""
    return _child_lease_limits(BudgetLimitVector(**{
        name: getattr(vector, name) for name in FRAMEWORK_BUDGET_DIMENSIONS
    }))


def current_provider_reservation(policy: BudgetPolicySnapshot, *, correction: bool) -> BudgetLimitVector:
    """One dispatch incurs exactly zero or one controller-owned repair attempt."""
    if type(correction) is not bool:
        raise TypeError("Provider correction intent must be a boolean")
    if int(correction) > policy.maximum_step_attempt_reservation.protocol_corrections:
        raise RuntimeBudgetConflict("Provider policy does not authorize a correction")
    return policy.maximum_step_attempt_reservation.model_copy(update={"protocol_corrections": int(correction)})


def grant_runtime_child_reply(state: RuntimeBudgetState, *, assignment_id: str) -> RuntimeBudgetState:
    """Called only by the owner accepting a registered child's terminal delivery."""
    if not isinstance(assignment_id, str) or not assignment_id:
        raise ValueError("A child reply grant needs its accepted assignment identity")
    if assignment_id in state.child_reply_grants:
        return state
    return replace(state, child_reply_grants=(*state.child_reply_grants, assignment_id))


def fixed_current_child_tranche(
    policy: BudgetPolicySnapshot, *, allowed_tool_refs: tuple[str, ...],
) -> BudgetVector:
    """Freeze one model/tool/model cycle, still charged to the parent's capacity."""
    step = _child_lease_limits(policy.maximum_step_attempt_reservation)
    cycle = _add(step, step)
    profiles = tuple(_child_lease_limits(item.reservation) for item in policy.tool_attempt_profiles
                     if item.descriptor_ref in allowed_tool_refs)
    profiles = tuple(item for item in profiles if _less_equal(_add(cycle, item), policy.hard_limits))
    peak = BudgetLimitVector(**{
        name: max((getattr(item, name) for item in profiles), default=0)
        for name in FRAMEWORK_BUDGET_DIMENSIONS
    })
    total = _add(cycle, peak)
    return BudgetVector(**{name: getattr(total, name) for name in FRAMEWORK_BUDGET_DIMENSIONS})


def derive_child_policy(
    parent_policy: BudgetPolicySnapshot, requested_tranche: BudgetVector, *,
    allowed_tool_refs: tuple[str, ...],
) -> BudgetPolicySnapshot:
    """Bound a child's entire lifetime by the parent's accepted reservation."""
    hard = current_child_tranche_limits(requested_tranche)
    if hard.is_zero() or not _less_equal(hard, parent_policy.hard_limits):
        raise RuntimeBudgetConflict("Child tranche exceeds its parent policy")
    initial = _minimum(_child_lease_limits(parent_policy.initial_soft_tranche), hard)
    continuation = _minimum(_child_lease_limits(parent_policy.maximum_continuation_tranche), hard)
    step = _minimum(_child_lease_limits(parent_policy.maximum_step_attempt_reservation), hard)
    closure = _minimum(_child_lease_limits(parent_policy.closure_tranche), hard)
    if initial.is_zero() or step.is_zero() or closure.is_zero():
        raise RuntimeBudgetConflict("Child tranche cannot fund a model lifecycle")
    profiles = tuple(item for item in parent_policy.tool_attempt_profiles
                     if item.descriptor_ref in allowed_tool_refs
                     and _less_equal(item.reservation, initial)
                     and _less_equal(item.reservation, continuation))
    return BudgetPolicySnapshot.create(
        policy_ref=parent_policy.policy_ref,
        settings_revision=parent_policy.settings_revision,
        admission_task_settings_sha256=parent_policy.admission_task_settings_sha256,
        hard_limits=hard, initial_soft_tranche=initial,
        maximum_step_attempt_reservation=step,
        maximum_continuation_tranche=continuation, closure_tranche=closure,
        minimum_marginal_value_bps=parent_policy.minimum_marginal_value_bps,
        soft_warning_remaining_bps=parent_policy.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=parent_policy.fuse_on_unknown_dimensions,
        management_tool_registry_sha256=(parent_policy.management_tool_registry_sha256
                                        if profiles else None),
        tool_attempt_profiles=profiles,
    )


_NOT_EXECUTED = frozenset(
    {
        SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED,
        SettlementDisposition.FAILED_NOT_EXECUTED,
        SettlementDisposition.CANCELLED_NOT_EXECUTED,
    }
)


def _refresh(
    state: RuntimeBudgetState,
    *,
    reservations: tuple[RuntimeBudgetReservation, ...],
    consumed: BudgetLimitVector | None = None,
    soft_remaining: BudgetLimitVector | None = None,
    overage: tuple[str, ...] = (),
    provider_reply_usage: BudgetLimitVector | None = None,
) -> RuntimeBudgetState:
    consumed = state.consumed if consumed is None else consumed
    provider_reply_usage = state.provider_reply_usage if provider_reply_usage is None else provider_reply_usage
    ordinary_consumed = _subtract(consumed, provider_reply_usage)
    totals = {name: getattr(ordinary_consumed, name) for name in FRAMEWORK_BUDGET_DIMENSIONS}
    unknown: set[str] = set()
    for item in reservations:
        if item.child_reply_ref is None:
            for name in FRAMEWORK_BUDGET_DIMENSIONS:
                totals[name] += getattr(item.retained, name)
        # A dispatched tool's unknown cost remains covered by its reservation.
        # It does not make unrelated provider/child capacity unknown.
        if not (
            item.effect_kind is BudgetEffectKind.TOOL
            and item.was_dispatched
        ):
            unknown.update(item.unknown_dimensions)
    remaining = RemainingBudgetVector(
        **{
            name: (
                BudgetMeasurement.unknown()
                if name in unknown
                else BudgetMeasurement.known(
                    max(0, getattr(state.policy.hard_limits, name) - totals[name])
                )
            )
            for name in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    triggered = tuple(
        name
        for name in FRAMEWORK_BUDGET_DIMENSIONS
        if (
            totals[name] > getattr(state.policy.hard_limits, name)
            or name in overage
            or (name in unknown and name in state.policy.fuse_on_unknown_dimensions)
        )
    )
    return replace(
        state,
        reservations=reservations,
        consumed=consumed,
        provider_reply_usage=provider_reply_usage,
        soft_remaining=(
            state.soft_remaining if soft_remaining is None else soft_remaining
        ),
        remaining=remaining,
        mode=BudgetMode.FUSED if triggered else state.mode,
        fuse_dimensions=tuple(dict.fromkeys((*state.fuse_dimensions, *triggered))),
    )


def reserve_runtime_budget(
    state: RuntimeBudgetState,
    *,
    attempt_ref: str,
    kind: ReservationKind,
    effect_kind: BudgetEffectKind,
    requested: BudgetLimitVector,
    effective_input_tokens: int = 0,
    protocol_correction: bool | None = None,
    allow_child_reply: bool = False,
) -> RuntimeBudgetGrant:
    """Reserve once for a real operation; the owner supplies command identity."""
    if not isinstance(attempt_ref, str) or not attempt_ref:
        raise ValueError("Budget reservation needs an attempt reference")
    if type(kind) is not ReservationKind or type(effect_kind) is not BudgetEffectKind:
        raise TypeError("Budget reservation kinds must be typed")
    if type(requested) is not BudgetLimitVector:
        raise TypeError("Budget reservation requires an accepted limit vector")
    if allow_child_reply and effect_kind is not BudgetEffectKind.PROVIDER:
        raise RuntimeBudgetConflict("Child reply grants authorize only a provider dispatch")
    expected_kind = {
        BudgetEffectKind.PROVIDER: ReservationKind.STEP,
        BudgetEffectKind.TOOL: ReservationKind.ATTEMPT,
        BudgetEffectKind.CHILD: ReservationKind.CHILD_TRANCHE,
    }[effect_kind]
    if kind is not expected_kind:
        raise RuntimeBudgetConflict("Budget kind and physical effect disagree")
    if any(item.attempt_ref == attempt_ref for item in state.reservations):
        raise RuntimeBudgetConflict("Attempt already has a current reservation")
    if kind is ReservationKind.STEP:
        if type(effective_input_tokens) is not int or effective_input_tokens <= 0:
            raise ValueError("Provider context limit must be a positive integer")
        expected = (state.policy.maximum_step_attempt_reservation if protocol_correction is None
                    else current_provider_reservation(state.policy, correction=protocol_correction))
        if requested != expected:
            raise RuntimeBudgetConflict("Provider reservation differs from policy")
        if any(item.kind is ReservationKind.STEP for item in state.reservations):
            raise RuntimeBudgetConflict("Earlier provider reservation is unresolved")
    elif requested.is_zero():
        raise RuntimeBudgetConflict("Tool/child reservation must be non-zero")
    known = _known_remaining_limits(state.remaining)
    if state.mode is BudgetMode.FUSED:
        return RuntimeBudgetGrant(state, BudgetDecision.EMERGENCY_FUSED, None)
    ordinary_available = not (
        state.mode is not BudgetMode.ACTIVE
        or known is None
        or not _less_equal(requested, known)
        or not _less_equal(requested, state.soft_remaining)
    )
    reply_ref = None
    if not ordinary_available and allow_child_reply and known is not None and not any(
        item.status is RuntimeReservationStatus.UNKNOWN
        and not (item.effect_kind is BudgetEffectKind.TOOL and item.was_dispatched)
        for item in state.reservations
    ):
        held_refs = {item.child_reply_ref for item in state.reservations}
        reply_ref = next((ref for ref in state.child_reply_grants
                          if ref not in state.used_child_reply_grants and ref not in held_refs), None)
    if not ordinary_available and reply_ref is None:
        return RuntimeBudgetGrant(state, BudgetDecision.REFUSED, None)
    tokens = (
        _step_input_capacity(
            effective_input_tokens=effective_input_tokens,
            template=requested,
            soft=requested if reply_ref is not None else state.soft_remaining,
            root=requested if reply_ref is not None else known,
        )
        if kind is ReservationKind.STEP
        else 0
    )
    item = RuntimeBudgetReservation(
        reservation_number=state.next_reservation_number,
        attempt_ref=attempt_ref,
        kind=kind,
        effect_kind=effect_kind,
        reserved=requested,
        accounted=BudgetLimitVector.zero(),
        retained=requested,
        child_reply_ref=reply_ref,
    )
    candidate = _refresh(
        state,
        reservations=(*state.reservations, item),
        soft_remaining=(state.soft_remaining if reply_ref is not None else _subtract(state.soft_remaining, requested)),
    )
    return RuntimeBudgetGrant(
        replace(candidate, next_reservation_number=state.next_reservation_number + 1),
        BudgetDecision.APPROVED,
        item,
        tokens,
    )


def dispatch_runtime_budget(
    state: RuntimeBudgetState, *, reservation_number: int, attempt_ref: str
) -> RuntimeBudgetState:
    if type(attempt_ref) is not str or not attempt_ref:
        raise ValueError("Dispatch requires an attempt reference")
    item = state.reservation(reservation_number)
    if item.attempt_ref != attempt_ref or item.status is not RuntimeReservationStatus.RESERVED:
        raise RuntimeBudgetConflict("Reservation does not own a fresh dispatch")
    if (state.mode is not BudgetMode.ACTIVE and not (
        state.mode is BudgetMode.CLOSURE_ONLY and item.child_reply_ref is not None
    )) or any(
        row.status is RuntimeReservationStatus.UNKNOWN
        and not (row.effect_kind is BudgetEffectKind.TOOL and row.was_dispatched)
        for row in state.reservations
    ):
        raise RuntimeBudgetConflict("Budget barrier prohibits a fresh dispatch")
    updated = replace(item, status=RuntimeReservationStatus.DISPATCHED, was_dispatched=True)
    return replace(
        state,
        reservations=tuple(updated if row is item else row for row in state.reservations),
        used_child_reply_grants=(*state.used_child_reply_grants, item.child_reply_ref)
        if item.child_reply_ref is not None else state.used_child_reply_grants,
    )


def settle_runtime_budget(
    state: RuntimeBudgetState,
    *,
    reservation_number: int,
    attempt_ref: str,
    usage: MeasuredBudgetVector,
    measurement_ref: str,
    disposition: SettlementDisposition,
    not_started_evidence_ref: str | None = None,
    reconciliation_of: str | None = None,
    provider_reply_usage: BudgetLimitVector | None = None,
) -> RuntimeBudgetSettlement:
    """Settle accepted adapter evidence; never substitute missing usage with zero."""
    if type(attempt_ref) is not str or not attempt_ref:
        raise ValueError("Settlement requires an attempt reference")
    for name, reference in (("not-started evidence", not_started_evidence_ref),
                            ("reconciliation", reconciliation_of)):
        if reference is not None and (type(reference) is not str or not reference):
            raise ValueError(f"{name} reference must be nonempty text")
    item = state.reservation(reservation_number)
    if item.attempt_ref != attempt_ref:
        raise RuntimeBudgetConflict("Usage belongs to another attempt")
    if type(usage) is not MeasuredBudgetVector or type(disposition) is not SettlementDisposition:
        raise TypeError("Settlement requires typed measurements and disposition")
    if not isinstance(measurement_ref, str) or not measurement_ref:
        raise ValueError("Settlement needs its business measurement reference")
    if any(
        getattr(usage, name).state is MeasurementState.UNREPORTED
        for name in FRAMEWORK_BUDGET_DIMENSIONS
    ):
        raise RuntimeBudgetConflict("Framework usage must be known or explicitly unknown")
    if disposition is SettlementDisposition.RECONCILED:
        if (
            item.status is not RuntimeReservationStatus.UNKNOWN
            or reconciliation_of != item.measurement_ref
        ):
            raise RuntimeBudgetConflict("Reconciliation does not own prior liability")
    elif item.status is RuntimeReservationStatus.UNKNOWN:
        raise RuntimeBudgetConflict("Unknown responsibility requires explicit reconciliation")
    elif reconciliation_of is not None:
        raise RuntimeBudgetConflict("Ordinary settlement is not a reconciliation")
    not_executed = disposition in _NOT_EXECUTED or item.not_executed
    if not_executed:
        if (disposition in _NOT_EXECUTED and item.was_dispatched
                and not not_started_evidence_ref):
            raise RuntimeBudgetConflict("Dispatched attempt lacks not-started evidence")
        if any(
            getattr(usage, name).state is not MeasurementState.KNOWN
            or getattr(usage, name).value != 0
            for name in EFFECT_ONLY_BUDGET_DIMENSIONS
        ):
            raise RuntimeBudgetConflict("Not-executed result claims effect-only usage")
    elif not item.was_dispatched:
        raise RuntimeBudgetConflict("Executed/unknown result requires a dispatch")
    delta, unknown = _usage_delta(item.last_usage, usage)
    accounted = _add(item.accounted, delta)
    if provider_reply_usage is not None and (item.kind is not ReservationKind.CHILD_TRANCHE
                                            or type(provider_reply_usage) is not BudgetLimitVector):
        raise RuntimeBudgetConflict("Only child settlement carries trusted descendant reply usage")
    reply_usage = (_minimum(accounted, item.reserved) if item.child_reply_ref is not None else
                   provider_reply_usage if provider_reply_usage is not None else item.reply_usage_accounted)
    if not _less_equal(item.reply_usage_accounted, reply_usage) or not _less_equal(reply_usage, accounted):
        raise RuntimeBudgetConflict("Child reply usage is not monotonic measured consumption")
    reply_delta = _subtract(reply_usage, item.reply_usage_accounted)
    ordinary_accounted = _subtract(accounted, reply_usage)
    retained = _subtract(item.reserved, accounted if item.child_reply_ref is not None else ordinary_accounted, clamp=True)
    unresolved = disposition is SettlementDisposition.OUTCOME_UNKNOWN or bool(unknown)
    released = BudgetLimitVector.zero() if unresolved else retained
    prior_charge = item.accounted if item.child_reply_ref is not None else _subtract(item.accounted, item.reply_usage_accounted)
    current_charge = accounted if item.child_reply_ref is not None else ordinary_accounted
    prior_overage = _subtract(prior_charge, item.reserved, clamp=True)
    current_overage = _subtract(current_charge, item.reserved, clamp=True)
    extra_overage = _subtract(current_overage, prior_overage)
    soft = (state.soft_remaining if item.child_reply_ref is not None else
            _add(_subtract(state.soft_remaining, extra_overage, clamp=True), released))
    updated = replace(
        item,
        accounted=accounted,
        retained=retained,
        last_usage=usage,
        unknown_dimensions=unknown,
        measurement_ref=measurement_ref,
        status=RuntimeReservationStatus.UNKNOWN,
        not_executed=not_executed,
        reply_usage_accounted=reply_usage,
    )
    reservations = tuple(
        updated if row is item else row
        for row in state.reservations
        if row is not item or unresolved
    )
    overage = (
        tuple(name for name in FRAMEWORK_BUDGET_DIMENSIONS if getattr(current_overage, name) > 0)
        if item.kind is ReservationKind.ATTEMPT or item.child_reply_ref is not None
        else ()
    )
    return RuntimeBudgetSettlement(
        state=_refresh(
            state,
            reservations=reservations,
            consumed=_add(state.consumed, delta),
            soft_remaining=soft,
            overage=overage,
            provider_reply_usage=_add(state.provider_reply_usage, reply_delta),
        ),
        reservation_number=reservation_number,
        attempt_ref=attempt_ref,
        disposition=disposition,
        cumulative_usage=usage,
        measurement_ref=measurement_ref,
        released=released,
        unresolved=unresolved,
    )


def runtime_child_capacity(
    state: RuntimeBudgetState, *, tranche: BudgetVector, maximum_count: int
) -> int:
    """Disclose allocatable capacity only, not the management maximum."""
    if state.mode is not BudgetMode.ACTIVE:
        return 0
    if type(tranche) is not BudgetVector or type(maximum_count) is not int or maximum_count < 0:
        raise TypeError("Child allocation capacity requires typed budget authority")
    root = _known_remaining_limits(state.remaining)
    if root is None or maximum_count == 0:
        return 0
    one = current_child_tranche_limits(tranche)
    capacities = tuple(getattr(root, name) // value
                       for name in FRAMEWORK_BUDGET_DIMENSIONS
                       if (value := getattr(one, name)) > 0)
    if not capacities:
        return 0
    soft = state.soft_remaining
    count = 0
    # Each proposed child follows the coordinator's own claim/refill operation.
    # This is a projection only; real grants still require the owner's version.
    for _ in range(min((maximum_count, *capacities))):
        missing = _subtract(one, soft, clamp=True)
        available = _add(soft, _minimum(missing, state.policy.maximum_continuation_tranche))
        if not _less_equal(one, available):
            break
        soft = _subtract(available, one)
        count += 1
    return count
