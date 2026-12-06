from __future__ import annotations

import json
import inspect
from pathlib import Path

import pytest
from pydantic import ValidationError

import core.yichen_llm_workbench.v2.lifecycle as lifecycle_module
from core.yichen_llm_workbench.v2.budget import (
    B05ContinuationReviewBindingVerifier,
    BudgetLimitVector,
    framework_only_step_reservation_limits,
)
from core.yichen_llm_workbench.v2.consultation import ConsultationCrossDomainGate
from core.yichen_llm_workbench.v2.config import MIN_CONTEXT_WINDOW_TOKENS
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    ArtifactRef,
    BudgetDecision,
    BudgetVector,
    ChildAllocationProposal,
    ContinuationProposal,
    PlanRevision,
    ProposalFailureClass,
    StepOutcome,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    DomainEventRecord,
    DomainEventView,
    EffectLeaseFence,
    EffectStartAuthorityRegistration,
    EffectStartSinkClaim,
    EffectStartVerificationContext,
    LifecycleAuthorizationError,
    ProviderEffectStartRequest,
)
from core.yichen_llm_workbench.v2.main_agent import (
    B05DomainVerifier,
    b05_event_registry,
)
from core.yichen_llm_workbench.v2.planning import (
    B05ConflictError,
    B05CorruptionError,
    B05EventCodec,
    B05ProposalError,
    ProgressProposal,
    basis_from_view,
)
from core.yichen_llm_workbench.v2.steps import (
    CapabilityDisclosureSnapshot,
    CompactStepPreparedEventData,
    ContinuationBudgetRequest,
    ContextProjectionRequest,
    B05_PROVIDER_EFFECT_AUTHORITY_REF,
    B05_TOOL_EFFECT_AUTHORITY_REF,
    FinalContextProjection,
    FrozenRouteSnapshot,
    IncompleteStepGrantSnapshot,
    IncompleteStepGrantState,
    ProviderExecutionResult,
    ProviderReconcileResult,
    ProviderReconcileState,
    ProgressBudgetDecision,
    ProviderEffectIntentVerifier,
    ReferencedStepPreparedEventData,
    StepBudgetGrant,
    StepBudgetRequest,
    StepBudgetSettlementBinding,
    StepClosureVerification,
    StepController,
    StepToolDisclosureIntent,
    StepProgressPolicyDecision,
    STEP_PREPARED_BODY_CODEC,
    STEP_PREPARED_EVENT,
    STEP_PREPARED_REFERENCE_BODY_REF,
    STEP_PROJECTION_PREPARED_MEDIA_TYPE,
    STEP_PROJECTION_PREPARED_EVENT,
    STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF,
    StepPreparedEventData,
    StepProjectionPreparedEventData,
    StepProjectionPreparedAuthorityRef,
    StepProjectionPreparedRecord,
    ToolExecutionResult,
    ToolEffectIntentVerifier,
    ToolInvocationRequest,
    ToolReconcileResult,
    _completed_support_tool_fact,
    calculate_effective_context_limit,
    step_projection_artifact_refs,
    step_budget_request_from_projection_prepared,
)
from core.yichen_llm_workbench.v2.store import TaskExecutionStore
from tests.yichen_llm_workbench.v2.test_planning import (
    NOW,
    _b05_stack,
    _refresh_fence,
)


TEST_STEP_B05_AUTHORITY_REF = "test:workbench:v2:b05-step-controller"


class _Route:
    def __init__(self, order: list[str]) -> None:
        self.order = order

    def freeze_route(self, **_kwargs) -> FrozenRouteSnapshot:
        self.order.append("route")
        return FrozenRouteSnapshot(
            route_topology_revision=7,
            settings_revision=11,
            admission_task_settings_sha256="4" * 64,
            model_option_ref="model:test",
            reasoning_option_ref="reasoning:high",
            provider_ref="provider:test",
            private_route_fingerprint="1" * 64,
            credential_ref="credential.workbench.channel." + "a" * 32,
            credential_generation=3,
            configured_target_context_tokens=MIN_CONTEXT_WINDOW_TOKENS,
            capability=CapabilityDisclosureSnapshot(
                capability_envelope_sha256="2" * 64,
                tool_catalog_sha256="3" * 64,
                disclosed_tool_refs=("tool:test",),
                disclosure_revision=5,
            ),
        )


class _Context:
    def __init__(self, order: list[str], artifact_store=None) -> None:
        self.order = order
        self.artifact_store = artifact_store

    def build_final_projection(
        self, request: ContextProjectionRequest
    ) -> FinalContextProjection:
        self.order.append("projection")
        return FinalContextProjection(
            request_sha256=canonical_sha256(request),
            source_authority_ref="b07:test-context",
            projection_schema_ref="schema:test-prompt",
            projection_schema_sha256="a" * 64,
            execution_id=request.execution_id,
            generation=request.generation,
            b04_head_sequence=request.b04_head_sequence,
            b04_head_transaction_sha256=request.b04_head_transaction_sha256,
            plan_revision_id=request.plan_revision_id,
            plan_sha256=request.plan_sha256,
            registered_projection_ref="projection:test",
            registered_projection_sha256="4" * 64,
            immutable_serialized_prompt_ref=f"artifact:{'5' * 64}",
            exact_serialized_bytes_sha256="5" * 64,
            exact_serialized_size_bytes=1_024,
            context_revision=13,
            compaction_revision=2,
            context_sha256="6" * 64,
            compaction_sha256="7" * 64,
        )

    def build_step_projection_prepared(
        self,
        request: ContextProjectionRequest,
        *,
        route: FrozenRouteSnapshot,
    ) -> StepProjectionPreparedEventData:
        projection = self.build_final_projection(request)
        prompt_artifact = ArtifactRef(
            artifact_ref=projection.immutable_serialized_prompt_ref,
            sha256=projection.exact_serialized_bytes_sha256,
            media_type="application/vnd.yichen.provider-prompt+json",
            size_bytes=projection.exact_serialized_size_bytes,
        )
        record = StepProjectionPreparedRecord.create(
            projection_request=request,
            projection=projection,
            route=route,
            effective_context=calculate_effective_context_limit(route),
            canonical_prompt_artifact=prompt_artifact,
        )
        encoded = canonical_json_bytes(record)
        digest = canonical_sha256(record)
        authority_artifact = (
            self.artifact_store.put_artifact(
                request.execution_id, encoded,
                media_type=STEP_PROJECTION_PREPARED_MEDIA_TYPE,
            )
            if self.artifact_store is not None else ArtifactRef(
                artifact_ref=f"artifact:{digest}", sha256=digest,
                media_type=STEP_PROJECTION_PREPARED_MEDIA_TYPE, size_bytes=len(encoded),
            )
        )
        return StepProjectionPreparedEventData(
            prepared=record,
            authority_artifact=authority_artifact,
        )


def _grant(request: StepBudgetRequest) -> StepBudgetGrant:
    reservation_id = "budget-reservation-1"
    reservation_sha256 = canonical_sha256({"reservation_id": reservation_id})
    payload = {
        "schema_version": "1.0",
        "grant_id": "budget-grant-1",
        "request_sha256": canonical_sha256(request),
        "request_predecessor": {
            "schema_version": "1.0",
            "execution_id": request.execution_id,
            "generation": request.generation,
            "b04_head_sequence": request.b04_head_sequence,
            "b04_head_transaction_sha256": request.b04_head_transaction_sha256,
            "session_id": request.session_id,
            "lease_id": request.lease_id,
            "lease_deadline_unix_ms": request.lease_deadline_unix_ms,
            "plan_revision_id": request.plan_revision_id,
            "plan_sha256": request.plan_sha256,
            "active_plan_item_id": request.active_plan_item_id,
        },
        "projection_prepared_authority": (
            request.projection_prepared_authority.model_dump(mode="json")
        ),
        "final_projection_ref": request.final_projection_ref,
        "final_projection_sha256": request.final_projection_sha256,
        "exact_serialized_bytes_sha256": request.exact_serialized_bytes_sha256,
        "exact_serialized_size_bytes": request.exact_serialized_size_bytes,
        "effective_input_limit_tokens": request.effective_input_limit_tokens,
        "granted_input_tokens": request.effective_input_limit_tokens,
        "decision": BudgetDecision.APPROVED,
        "reservation_id": reservation_id,
        "reservation_sha256": reservation_sha256,
        "reservation_limits": framework_only_step_reservation_limits(
            BudgetLimitVector.from_overrides(
                wall_time_ms=10_000,
                active_time_ms=8_000,
                tool_cost_units=100,
                search_queries=8,
                page_reads=16,
                site_rate_units=16,
                model_retries=4,
                tool_retries=4,
                protocol_corrections=4,
                main_lease_ms=10_000,
                child_lease_ms=0,
                artifact_bytes=100_000,
                model_projection_bytes=50_000,
                ui_projection_bytes=20_000,
                step_working_set_bytes=100_000,
                database_write_bytes=50_000,
            )
        ).model_dump(mode="json"),
        "governor_sequence": 7,
        "settings_revision": 11,
        "root_remaining_sha256": "d" * 64,
        "decision_sha256": "e" * 64,
        "grant_sha256": "0" * 64,
    }
    payload["grant_sha256"] = canonical_sha256(
        {key: value for key, value in payload.items() if key != "grant_sha256"}
    )
    return StepBudgetGrant.model_validate(payload)


class _Budget:
    def __init__(self, order: list[str]) -> None:
        self.order = order
        self.grants: dict[str, StepBudgetGrant] = {}

    def durable_step_grant(
        self,
        *,
        execution_id,
        generation,
        plan_revision_id,
        active_plan_item_id,
        projection_prepared_ref=None,
    ):
        return next(
            (
                item
                for item in self.grants.values()
                if item.request_predecessor.execution_id == execution_id
                and item.request_predecessor.generation == generation
                and item.request_predecessor.plan_revision_id == plan_revision_id
                and item.request_predecessor.active_plan_item_id == active_plan_item_id
                and (
                    projection_prepared_ref is None
                    or item.projection_prepared_authority.projection_prepared_ref
                    == projection_prepared_ref
                )
            ),
            None,
        )

    def grant_step(self, request: StepBudgetRequest) -> StepBudgetGrant:
        request_sha256 = canonical_sha256(request)
        grant = self.grants.get(request_sha256)
        if grant is None:
            self.order.append("grant")
            grant = _grant(request)
            self.grants[request_sha256] = grant
        return grant

    def incomplete_step_grant(self, **kwargs):
        grant = self.durable_step_grant(**kwargs)
        if grant is None or grant.reservation_id is None:
            return None
        return IncompleteStepGrantSnapshot(
            grant=grant,
            state=IncompleteStepGrantState.ACTIVE,
            route_settings_revision=grant.settings_revision,
            route_admission_task_settings_sha256="4" * 64,
        )


class _AdvancingBudget(_Budget):
    def __init__(
        self,
        order,
        *,
        lifecycle,
        leases,
        advance_on_calls: frozenset[int],
        lose_after_call: int | None = None,
    ) -> None:
        super().__init__(order)
        self._lifecycle = lifecycle
        self._leases = leases
        self._advance_on_calls = advance_on_calls
        self._lose_after_call = lose_after_call
        self.call_count = 0

    def grant_step(self, request: StepBudgetRequest) -> StepBudgetGrant:
        grant = super().grant_step(request)
        self.call_count += 1
        if self.call_count in self._advance_on_calls:
            view = self._lifecycle.read_lifecycle_view(request.execution_id)
            session = view.current_session
            assert session is not None and session.lease_id is not None
            self._leases.renew(
                request.execution_id,
                expected_ledger_sequence=view.head_sequence,
                generation=view.generation,
                lease_id=session.lease_id,
                lease_owner_ref=session.lease_owner_ref,
                command_id=f"budget-head-{self.call_count}",
                observed_wall_clock_unix_ms=NOW,
            )
        if self.call_count == self._lose_after_call:
            raise RuntimeError("simulated B06 response loss after durable grant")
        return grant


class _Provider:
    def __init__(self, *, crash_after_effect_once: bool = False) -> None:
        self.crash_after_effect_once = crash_after_effect_once
        self.result: ProviderExecutionResult | None = None
        self.dispatch_count = 0

    def reconcile(self, *, prepared, attempt_id: str) -> ProviderReconcileResult:
        del prepared
        if self.result is None:
            return ProviderReconcileResult(state=ProviderReconcileState.NOT_STARTED)
        return ProviderReconcileResult(
            state=ProviderReconcileState.COMPLETED,
            result=self.result,
        )

    def dispatch_claimed(
        self, *, prepared, attempt_id: str, claim
    ) -> ProviderExecutionResult:
        assert claim.idempotency_key == attempt_id
        self.dispatch_count += 1
        self.result = ProviderExecutionResult(
            attempt_id=attempt_id,
            request_sha256=prepared.provider_request_sha256,
            state="completed",
            receipt_ref="provider-receipt-1",
            result_sha256="8" * 64,
        )
        if self.crash_after_effect_once:
            self.crash_after_effect_once = False
            raise RuntimeError("crash after provider effect before B05 result commit")
        return self.result


class _Revocation:
    def __init__(self, *, revoked: bool = False) -> None:
        self.revoked = revoked

    def assert_provider_dispatch_allowed(self, **_kwargs) -> None:
        if self.revoked:
            raise PermissionError("credential revoked")

    def assert_tool_dispatch_allowed(self, **_kwargs) -> None:
        if self.revoked:
            raise PermissionError("tool revoked")


class _Tool:
    def __init__(self, *, crash_after_effect_once: bool = False) -> None:
        self.crash_after_effect_once = crash_after_effect_once
        self.result: ToolExecutionResult | None = None
        self.dispatch_count = 0

    def reconcile(self, *, attempt_id: str) -> ToolReconcileResult:
        if self.result is None:
            return ToolReconcileResult(state=ProviderReconcileState.NOT_STARTED)
        assert self.result.attempt_id == attempt_id
        return ToolReconcileResult(
            state=ProviderReconcileState.OUTCOME_UNKNOWN,
            result=self.result,
        )

    def dispatch_claimed(
        self, *, request, attempt_id: str, claim
    ) -> ToolExecutionResult:
        assert claim.idempotency_key == attempt_id
        self.dispatch_count += 1
        self.result = ToolExecutionResult(
            attempt_id=attempt_id,
            request_sha256=canonical_sha256(request),
            state="outcome_unknown",
            receipt_ref="tool-responsibility-receipt-1",
        )
        if self.crash_after_effect_once:
            self.crash_after_effect_once = False
            raise RuntimeError("crash after tool dispatch before B05 result commit")
        return self.result


class _EffectSink:
    def __init__(self, kind: str) -> None:
        self.kind = kind
        self.claim_count = 0
        self.attempt_ids: list[str] = []
        self._claims: dict[str, EffectStartSinkClaim] = {}
        self.fail_before_claim_once = False

    def ensure_started_once(self, claim_request):
        request = claim_request.request
        attempt_id = request.idempotency_key
        if attempt_id not in self._claims:
            if self.fail_before_claim_once:
                self.fail_before_claim_once = False
                raise RuntimeError("injected crash after authorization")
            self.claim_count += 1
            self.attempt_ids.append(attempt_id)
            receipt = {
                "attempt_id": attempt_id,
                "request_sha256": claim_request.request_sha256,
            }
            self._claims[attempt_id] = EffectStartSinkClaim(
                authority_ref=request.authority_ref,
                kind=request.kind,
                task_execution_id=request.task_execution_id,
                idempotency_key=attempt_id,
                authorization_payload_sha256=(
                    claim_request.authorization_payload_sha256
                ),
                authorized_head_transaction_sha256=(
                    claim_request.authorized_head_transaction_sha256
                ),
                authorized_sequence=claim_request.authorized_sequence,
                authorized_generation=claim_request.authorized_generation,
                trusted_now_unix_ms=claim_request.trusted_now_unix_ms,
                authorization_deadline_unix_ms=(
                    claim_request.authorization_deadline_unix_ms
                ),
                request_sha256=claim_request.request_sha256,
                sink_claim_ref=f"claim-{self.kind}-{attempt_id[-12:]}",
                sink_claim_receipt=receipt,
                sink_claim_sha256=canonical_sha256(receipt),
                started_at_unix_ms=claim_request.trusted_now_unix_ms,
            )
        return self._claims[attempt_id]


def _effect_stack(
    tmp_path: Path,
    *,
    barrier_verifiers=None,
    wall_clock=None,
    origin=None,
):
    provider_sink = _EffectSink("provider")
    tool_sink = _EffectSink("tool")
    clock_override = {} if wall_clock is None else {"wall_clock": wall_clock}

    stack = _b05_stack(
        tmp_path,
        origin=origin,
        barrier_verifiers=barrier_verifiers,
        effect_start_authorities=lambda codec: {
            B05_PROVIDER_EFFECT_AUTHORITY_REF: EffectStartAuthorityRegistration(
                authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
                kind="provider",
                intent_verifier=(
                    provider_verifier := ProviderEffectIntentVerifier(codec=codec)
                ),
                sink=provider_sink,
                domain_event_types=provider_verifier.domain_event_types,
            ),
            B05_TOOL_EFFECT_AUTHORITY_REF: EffectStartAuthorityRegistration(
                authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
                kind="tool",
                intent_verifier=(
                    tool_verifier := ToolEffectIntentVerifier(codec=codec)
                ),
                sink=tool_sink,
                domain_event_types=tool_verifier.domain_event_types,
            ),
        },
        **clock_override,
    )
    return stack, provider_sink, tool_sink


def _evidence() -> ArtifactRef:
    return ArtifactRef(
        artifact_ref="artifact-step-evidence-1",
        sha256="e" * 64,
        media_type="application/json",
        size_bytes=128,
    )


class _ClosureVerifier:
    def verify_closure(
        self, *, prepared, provider_cursor, tool_cursors, outcome, proposal
    ):
        values = {
            "schema_version": "1.0",
            "verifier_ref": "b07:test-step-evidence",
            "execution_id": prepared.activation.execution_id,
            "step_id": prepared.step.step_id,
            "frozen_step_sha256": prepared.frozen_snapshot_sha256,
            "proposal_sha256": canonical_sha256(proposal),
            "outcome": outcome,
            "provider_receipt_ref": provider_cursor.receipt_ref,
            "tool_receipt_refs": tuple(item.receipt_ref for item in tool_cursors),
            "verified_evidence_refs": proposal.evidence_refs,
            "verified_unresolved_item_refs": proposal.unresolved_item_refs,
        }
        return StepClosureVerification(
            **values,
            verification_sha256=canonical_sha256(
                {
                    **values,
                    "outcome": outcome.value,
                    "tool_receipt_refs": list(values["tool_receipt_refs"]),
                    "verified_evidence_refs": [
                        item.model_dump(mode="json")
                        for item in values["verified_evidence_refs"]
                    ],
                    "verified_unresolved_item_refs": list(
                        values["verified_unresolved_item_refs"]
                    ),
                }
            ),
        )


class _ProgressPolicy:
    def __init__(
        self,
        *,
        controller_item_state: str = "ready",
        failure_class: ProposalFailureClass = ProposalFailureClass.NONE,
        approved_child_allocations: tuple[ChildAllocationProposal, ...] = (),
    ) -> None:
        self.controller_item_state = controller_item_state
        self.failure_class = failure_class
        self.approved_child_allocations = approved_child_allocations

    def decide_progress(self, *, plan, prepared, outcome, proposal, verification):
        del prepared
        values = {
            "schema_version": "1.0",
            "policy_ref": "policy:test-step-progress",
            "plan_sha256": canonical_sha256(plan),
            "proposal_sha256": canonical_sha256(proposal),
            "verification_sha256": verification.verification_sha256,
            "outcome": outcome,
            "controller_item_state": self.controller_item_state,
            "failure_class": self.failure_class,
            "normalized_next_actions": proposal.next_actions,
            "normalized_stop_conditions": proposal.stop_conditions,
            "normalized_requested_tranche": proposal.requested_tranche,
            "approved_child_allocations": self.approved_child_allocations,
            "progress_assessment_ref": "progress-assessment-step-1",
            "progress_assessment_sha256": "b" * 64,
        }
        return StepProgressPolicyDecision(
            **values,
            decision_sha256=canonical_sha256(
                {
                    **values,
                    "outcome": outcome.value,
                    "failure_class": self.failure_class.value,
                    "normalized_next_actions": list(proposal.next_actions),
                    "normalized_stop_conditions": list(proposal.stop_conditions),
                    "normalized_requested_tranche": (
                        proposal.requested_tranche.model_dump(mode="json")
                    ),
                    "approved_child_allocations": [
                        item.model_dump(mode="json")
                        for item in self.approved_child_allocations
                    ],
                    "progress_assessment_ref": "progress-assessment-step-1",
                    "progress_assessment_sha256": "b" * 64,
                }
            ),
        )


class _ProgressBudget:
    def __init__(
        self,
        decision: BudgetDecision = BudgetDecision.APPROVED,
        *,
        lifecycle=None,
        leases=None,
        advance_on_review: bool = False,
        lose_after_decision_once: bool = False,
    ) -> None:
        self.decision = decision
        self.decisions: dict[str, ProgressBudgetDecision] = {}
        self._lifecycle = lifecycle
        self._leases = leases
        self._advance_on_review = advance_on_review
        self._lose_after_decision_once = lose_after_decision_once

    def bind_step_settlement(
        self,
        *,
        execution_id,
        step_id,
        plan_item_id,
        reservation_id,
        progress_assessment_ref,
        progress_assessment_sha256,
    ):
        values = {
            "schema_version": "1.0",
            "authority_ref": "b06:test-continuation",
            "execution_id": execution_id,
            "step_id": step_id,
            "plan_item_id": plan_item_id,
            "reservation_id": reservation_id,
            "reservation_sha256": canonical_sha256({"reservation_id": reservation_id}),
            "progress_assessment_ref": progress_assessment_ref,
            "progress_assessment_sha256": progress_assessment_sha256,
            "settlement_ref": f"budget-settlement-{step_id}",
            "settlement_sha256": canonical_sha256(
                {"settlement": step_id, "reservation": reservation_id}
            ),
        }
        return StepBudgetSettlementBinding(
            **values,
            binding_sha256=canonical_sha256(values),
        )

    def review_continuation(
        self, request: ContinuationBudgetRequest
    ) -> ProgressBudgetDecision:
        proposal_id = request.continuation.proposal_id
        existing = self.decisions.get(proposal_id)
        if existing is not None:
            if existing.request != request:
                raise B05ConflictError("continuation replay payload changed")
            return existing
        values = {
            "schema_version": "1.0",
            "authority_ref": "b06:test-continuation",
            "request": request,
            "request_sha256": canonical_sha256(request),
            "continuation_sha256": canonical_sha256(request.continuation),
            "decision": self.decision,
            "continuation_authorized": self.decision
            in {BudgetDecision.APPROVED, BudgetDecision.REDUCED},
            "step_closure_authorized": True,
            "closure_step_id": request.step_id,
            "progress_assessment_ref": (request.settlement.progress_assessment_ref),
            "progress_assessment_sha256": (
                request.settlement.progress_assessment_sha256
            ),
            "decision_ref": f"budget-decision-{proposal_id}",
            "settlement_ref": request.settlement.settlement_ref,
            "settlement_sha256": request.settlement.settlement_sha256,
            "granted_tranche_sha256": "c" * 64,
            "closure_tranche_sha256": "d" * 64,
            "governor_sequence": 12,
            "settings_revision": 11,
            "root_remaining_sha256": "e" * 64,
            "decision_sha256": "f" * 64,
        }
        response_values = {
            **values,
            "request": request.model_dump(mode="json"),
            "decision": self.decision.value,
        }
        result = ProgressBudgetDecision(
            **values,
            response_sha256=canonical_sha256(response_values),
        )
        self.decisions[proposal_id] = result
        if self._advance_on_review:
            assert self._lifecycle is not None and self._leases is not None
            view = self._lifecycle.read_lifecycle_view(request.execution_id)
            session = view.current_session
            assert session is not None and session.lease_id is not None
            self._leases.renew(
                request.execution_id,
                expected_ledger_sequence=view.head_sequence,
                generation=view.generation,
                lease_id=session.lease_id,
                lease_owner_ref=session.lease_owner_ref,
                command_id=f"continuation-head-{proposal_id}",
                observed_wall_clock_unix_ms=NOW,
            )
        if self._lose_after_decision_once:
            self._lose_after_decision_once = False
            raise RuntimeError("simulated B06 continuation response loss")
        return result

    def durable_continuation_decision(self, execution_id, proposal_id):
        decision = self.decisions.get(proposal_id)
        if decision is not None and decision.request.execution_id != execution_id:
            return None
        return decision


def _progress(
    *,
    next_actions: tuple[str, ...] = ("Advance dependency-eligible work.",),
    stop_conditions: tuple[str, ...] = (
        "Stop when all acceptance evidence is verified.",
    ),
) -> ProgressProposal:
    return ProgressProposal(
        summary="Verified the active PlanItem against durable provider evidence.",
        evidence_refs=(_evidence(),),
        unresolved_item_refs=(),
        requested_tranche=BudgetVector(wall_time_ms=1),
        failure_class=ProposalFailureClass.NONE,
        next_actions=next_actions,
        stop_conditions=stop_conditions,
    )


def _child_allocation() -> ChildAllocationProposal:
    return ChildAllocationProposal(
        candidate_ref="candidate:child-setup",
        objective="Complete one bounded Child objective.",
        completion_contract=AcceptanceContract(
            summary="Return one durable Child result.",
            criteria=("Commit the result before resource release.",),
        ),
        proposed_model_option_ref="model:child",
        selection_reason="The controller-approved Plan selected this candidate.",
        requested_tranche=BudgetVector(wall_time_ms=10),
    )


def _child_setup_progress(
    allocation: ChildAllocationProposal,
) -> ProgressProposal:
    return ProgressProposal(
        summary="Allocate the controller-approved Child assignment.",
        evidence_refs=(),
        unresolved_item_refs=(),
        requested_tranche=BudgetVector(wall_time_ms=1),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Await the durable Child result.",),
        stop_conditions=("Stop after the Child result is reviewed.",),
        child_allocations=(allocation,),
    )


def _active_plan(stack) -> tuple[PlanRevision, object]:
    (
        execution_id,
        _admission,
        lifecycle,
        _leases,
        _scheduler,
        fence,
        _codec,
        planning,
    ) = stack
    first = planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-plan",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    active = planning.activate_plan_item(
        execution_id,
        plan_item_ref=first.items[0].item_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="active-plan",
        occurred_at_unix_ms=NOW,
    )
    return active, _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)


def _provider_completed_step(stack, controller, active, fence, *, prefix: str):
    (
        execution_id,
        _admission,
        lifecycle,
        _leases,
        _scheduler,
        _old,
        _codec,
        _planning,
    ) = stack
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"{prefix}-prepare",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"{prefix}-intent",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.reconcile_or_dispatch_provider(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"{prefix}-result",
        occurred_at_unix_ms=NOW,
    )
    return prepared, _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)


def _step_controller(
    stack,
    *,
    provider=None,
    tool=None,
    revocation=None,
    effect_start=None,
    closure_verifier=None,
    progress_policy=None,
    progress_budget=None,
    budget=None,
    order=None,
):
    (
        _execution_id,
        admission,
        lifecycle,
        leases,
        _scheduler,
        _fence,
        codec,
        _planning,
    ) = stack
    order = [] if order is None else order
    lifecycle._domain_mutation_verifiers[TEST_STEP_B05_AUTHORITY_REF] = (
        B05DomainVerifier.for_unit_tests(
            reader=lifecycle,
            codec=codec,
            authority_ref=TEST_STEP_B05_AUTHORITY_REF,
        )
    )
    return StepController(
        admission=admission,
        domain_reader=lifecycle,
        writer=leases,
        codec=codec,
        route_port=_Route(order),
        context_port=_Context(order, lifecycle.task_store),
        budget_port=budget or _Budget(order),
        provider_executor=provider,
        tool_port=tool,
        effect_start_authority=effect_start,
        revocation_port=revocation,
        closure_verifier=closure_verifier,
        progress_policy=progress_policy,
        progress_budget=progress_budget,
        cross_domain_gate=ConsultationCrossDomainGate(
            reader=lifecycle,
            codec=codec,
        ),
        authority_ref=TEST_STEP_B05_AUTHORITY_REF,
    )


def test_effective_limit_uses_the_exact_workbench_width() -> None:
    route = _Route([]).freeze_route()
    effective = calculate_effective_context_limit(route)
    assert effective.selected_context_limit_tokens == MIN_CONTEXT_WINDOW_TOKENS
    assert effective.effective_input_limit_tokens == MIN_CONTEXT_WINDOW_TOKENS
    assert effective.provider_neutral_estimator_ref.endswith("utf8-bytes-div3.v1")


def test_none_configured_target_is_materialized_once_for_b07_step_and_b06() -> None:
    route = FrozenRouteSnapshot.model_validate(
        {
            "route_topology_revision": 1,
            "settings_revision": 1,
            "admission_task_settings_sha256": "4" * 64,
            "model_option_ref": "model:test",
            "reasoning_option_ref": "reasoning:test",
            "provider_ref": "provider:test",
            "private_route_fingerprint": "1" * 64,
            "credential_ref": "credential.workbench.channel." + "a" * 32,
            "credential_generation": 1,
            "configured_target_context_tokens": None,
            "capability": {
                "capability_envelope_sha256": "2" * 64,
                "tool_catalog_sha256": "3" * 64,
                "disclosed_tool_refs": (),
                "disclosure_revision": 1,
            },
        }
    )
    request = ContextProjectionRequest(
        execution_id="task-default-target",
        generation=1,
        b04_head_sequence=4,
        b04_head_transaction_sha256="4" * 64,
        session_id="session-1",
        lease_id="lease-1",
        lease_deadline_unix_ms=NOW + 60_000,
        plan_revision_id="plan-1",
        plan_revision=1,
        plan_sha256="5" * 64,
        active_plan_item_id="item-1",
        admission_request_sha256="6" * 64,
        goal_sha256="7" * 64,
        acceptance_contract_sha256="8" * 64,
        capability_envelope_sha256=route.capability.capability_envelope_sha256,
        tool_catalog_sha256=route.capability.tool_catalog_sha256,
        provider_ref=route.provider_ref,
        model_option_ref=route.model_option_ref,
        reasoning_option_ref=route.reasoning_option_ref,
    )
    prepared = _Context([]).build_step_projection_prepared(
        request,
        route=route,
    )
    authority = StepProjectionPreparedAuthorityRef(
        projection_prepared_ref=prepared.prepared.projection_prepared_ref,
        record_sha256=prepared.prepared.record_sha256,
        authority_artifact=prepared.authority_artifact,
        committed_b04_sequence=5,
        committed_b04_transaction_sha256="9" * 64,
        event_sha256="a" * 64,
    )
    b06_request = step_budget_request_from_projection_prepared(
        prepared,
        authority,
        b04_head_sequence=5,
        b04_head_transaction_sha256="9" * 64,
    )
    b06_grant = _grant(b06_request)

    assert route.configured_target_context_tokens == 256_000
    assert prepared.prepared.route.configured_target_context_tokens == 256_000
    assert prepared.prepared.effective_context.selected_context_limit_tokens == 256_000
    assert prepared.prepared.effective_context.effective_input_limit_tokens == 256_000
    assert b06_request.effective_input_limit_tokens == 256_000
    assert b06_grant.effective_input_limit_tokens == 256_000
    assert b06_grant.granted_input_tokens == 256_000


def test_frozen_route_credential_ref_and_generation_are_an_exact_pair() -> None:
    base = {
        "route_topology_revision": 1,
        "settings_revision": 1,
        "admission_task_settings_sha256": "4" * 64,
        "model_option_ref": "model:local",
        "reasoning_option_ref": "reasoning:local",
        "provider_ref": "provider:local",
        "private_route_fingerprint": "1" * 64,
        "configured_target_context_tokens": 32_000,
        "capability": {
            "capability_envelope_sha256": "2" * 64,
            "tool_catalog_sha256": "3" * 64,
            "disclosed_tool_refs": (),
            "disclosure_revision": 1,
        },
    }
    local = FrozenRouteSnapshot.model_validate(base)
    assert local.credential_ref is None
    assert local.credential_generation == 0

    with pytest.raises(ValidationError, match="requires an exact route credential_ref"):
        FrozenRouteSnapshot.model_validate(
            {**base, "credential_generation": 1}
        )
    with pytest.raises(ValidationError, match="require a positive"):
        FrozenRouteSnapshot.model_validate(
            {
                **base,
                "credential_ref": "credential.workbench.channel." + "a" * 32,
                "credential_generation": 0,
            }
        )
    bound = FrozenRouteSnapshot.model_validate(
        {
            **base,
            "credential_ref": "credential.workbench.channel." + "a" * 32,
            "credential_generation": 1,
        }
    )
    assert bound.credential_generation == 1


def test_prepare_order_freezes_exact_facts_and_enforces_one_open_step(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    order: list[str] = []
    controller = _step_controller(stack, order=order)
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-step",
        occurred_at_unix_ms=NOW,
    )
    assert order == ["route", "projection", "grant"]
    assert prepared.route.credential_generation == 3
    assert prepared.effective_context.effective_input_limit_tokens == (
        MIN_CONTEXT_WINDOW_TOKENS
    )
    assert "approved" not in StepBudgetGrant.model_fields
    assert {
        "decision",
        "reservation_id",
        "reservation_sha256",
        "reservation_limits",
        "governor_sequence",
        "settings_revision",
        "root_remaining_sha256",
        "decision_sha256",
        "grant_sha256",
    } <= set(StepBudgetGrant.model_fields)
    prepare_parameters = inspect.signature(controller.prepare_step).parameters
    assert set(prepare_parameters) == {
        "execution_id",
        "plan_item_ref",
        "lease_fence",
        "lease_owner_ref",
        "command_id",
            "occurred_at_unix_ms",
            "tool_disclosure_intent",
            "child_allocation_guidance",
        }
    assert (
        prepare_parameters["tool_disclosure_intent"].default
        is StepToolDisclosureIntent.GENERIC
    )

    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    with pytest.raises(B05ConflictError, match="open Step"):
        controller.prepare_step(
            execution_id,
            plan_item_ref=prepared.activation.active_plan_item_id,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="prepare-another",
            occurred_at_unix_ms=NOW,
        )


def test_prepare_recovers_exact_reservation_after_budget_response_loss(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    active_item_id = next(
        item.item_id for item in active.items if item.state.value == "active"
    )
    order: list[str] = []
    budget = _AdvancingBudget(
        order,
        lifecycle=lifecycle,
        leases=leases,
        advance_on_calls=frozenset({1}),
        lose_after_call=1,
    )
    controller = _step_controller(stack, order=order, budget=budget)

    with pytest.raises(RuntimeError, match="response loss"):
        controller.prepare_step(
            execution_id,
            plan_item_ref=active_item_id,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="prepare-response-loss",
            occurred_at_unix_ms=NOW,
        )
    post_grant = lifecycle.read_lifecycle_view(execution_id)
    assert post_grant.head_sequence > fence.ledger_sequence
    recovered = controller.prepare_step(
        execution_id,
        plan_item_ref=active_item_id,
        lease_fence=_refresh_fence(post_grant, fence),
        lease_owner_ref="worker-1",
        command_id="prepare-response-loss",
        occurred_at_unix_ms=NOW,
    )

    assert len(budget.grants) == 1
    assert recovered.budget_grant.reservation_id == "budget-reservation-1"
    assert (
        recovered.activation.b04_head_sequence
        > recovered.budget_request.b04_head_sequence
    )
    assert recovered.budget_grant.request_sha256 == canonical_sha256(
        recovered.budget_request
    )


def test_prepare_accepts_post_grant_lease_renewal(tmp_path: Path) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    order: list[str] = []
    budget = _AdvancingBudget(
        order,
        lifecycle=lifecycle,
        leases=leases,
        advance_on_calls=frozenset({1}),
    )
    controller = _step_controller(stack, order=order, budget=budget)

    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-post-grant-renewal",
        occurred_at_unix_ms=NOW,
    )
    assert prepared.activation.b04_head_sequence > fence.ledger_sequence
    assert any(
        item.envelope.event_type == "b05.step.prepared"
        for item in codec.read_fold(lifecycle, execution_id).decoded_events
    )


def test_step_prepared_persists_projection_reference_and_hydrates_deterministically(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    controller = _step_controller(stack)
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-compact-persisted-body",
        occurred_at_unix_ms=NOW,
    )

    record = next(
        item
        for item in lifecycle.read_domain_events(execution_id).events
        if item.event_type == STEP_PREPARED_EVENT
    )
    body = record.payload["body"]
    assert body["body_ref"] == STEP_PREPARED_REFERENCE_BODY_REF
    assert body["schema_version"] == "2.0"
    assert record.artifact_refs == ()
    projection_record = next(
        item for item in lifecycle.read_domain_events(execution_id).events
        if item.event_type == STEP_PROJECTION_PREPARED_EVENT
    )
    assert projection_record.payload["body"]["body_ref"] == (
        STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF
    )
    assert "prepared" not in projection_record.payload["body"]
    assert projection_record.artifact_refs == (prepared.projection_prepared.authority_artifact,)
    expected_refs = tuple(
        ref.artifact_ref for ref in step_projection_artifact_refs(prepared.projection_prepared)
    )
    assert tuple(body["artifact_ref_ids"]) == expected_refs
    assert tuple(projection_record.payload["body"]["artifact_ref_ids"]) == expected_refs
    task_projection = lifecycle.task_store.canonical_projections(execution_id)[0]
    assert all(
        item.artifact_refs == expected_refs
        for item in task_projection.timeline
        if item.event_type in {STEP_PREPARED_EVENT, STEP_PROJECTION_PREPARED_EVENT}
    )
    assert lifecycle.task_store.read_artifact(
        execution_id, prepared.projection_prepared.authority_artifact,
    ) == canonical_json_bytes(prepared.projection_prepared.prepared)
    reference_snapshot = body["prepared"]
    assert {
        "route",
        "projection_request",
        "projection",
        "effective_context",
        "projection_prepared",
    }.isdisjoint(reference_snapshot)
    legacy_body = StepPreparedEventData(prepared=prepared).model_dump(mode="json")
    compact_body = CompactStepPreparedEventData.from_runtime(
        StepPreparedEventData(prepared=prepared)
    ).model_dump(mode="json")
    assert len(canonical_json_bytes(body)) < len(canonical_json_bytes(legacy_body))
    assert len(canonical_json_bytes(body)) < len(canonical_json_bytes(compact_body))

    warm_state = codec.read_fold(lifecycle, execution_id)
    cold_stream = DomainEventView.model_validate_json(canonical_json_bytes(
        lifecycle.read_domain_events(execution_id)
    ))
    cold_state = B05EventCodec(b05_event_registry()).fold(
        cold_stream, artifact_store=lifecycle.task_store,
    )
    restarted_state = B05EventCodec(b05_event_registry()).fold(
        cold_stream, artifact_store=TaskExecutionStore(tmp_path),
    )
    hydrated = tuple(
        next(
            item.body.prepared
            for item in state.decoded_events
            if item.record.event_type == STEP_PREPARED_EVENT
        )
        for state in (warm_state, cold_state, restarted_state)
    )
    assert hydrated == (prepared, prepared, prepared)
    for state in (cold_state, restarted_state):
        authority = next(
            item.body for item in state.decoded_events
            if item.record.event_type == STEP_PROJECTION_PREPARED_EVENT
        )
        snapshot = next(
            item.body.prepared for item in state.decoded_events
            if item.record.event_type == STEP_PREPARED_EVENT
        )
        assert snapshot.projection_prepared is authority
        assert snapshot.projection is authority.prepared.projection


def test_reference_step_prepared_encode_reuses_accepted_children(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, _lifecycle, _leases, _scheduler, fence, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    prepared = _step_controller(stack).prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-compact-no-revalidation",
        occurred_at_unix_ms=NOW,
    )
    accepted = StepPreparedEventData(prepared=prepared)
    wire = STEP_PREPARED_BODY_CODEC.encode_body(accepted)
    assert isinstance(wire, ReferencedStepPreparedEventData)
    assert wire.prepared.activation is prepared.activation
    assert wire.prepared.step is prepared.step
    assert (
        wire.prepared.projection_prepared_authority
        is prepared.projection_prepared_authority
    )
    assert wire.prepared.budget_request is prepared.budget_request
    assert wire.prepared.budget_grant is prepared.budget_grant


def test_step_prepared_reference_codec_reads_historic_full_body_exactly(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    controller = _step_controller(stack)
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-historic-full-body",
        occurred_at_unix_ms=NOW,
    )
    view = lifecycle.read_lifecycle_view(execution_id)
    fence = _refresh_fence(view, fence)
    state = codec.read_fold(lifecycle, execution_id)
    legacy_registry = dict(b05_event_registry())
    legacy_registry[STEP_PREPARED_EVENT] = StepPreparedEventData
    legacy_codec = B05EventCodec(legacy_registry)
    legacy_body = StepPreparedEventData(prepared=prepared)
    fact = legacy_codec.make_fact(
        event_type=STEP_PREPARED_EVENT,
        body=legacy_body,
        command_id="historic-full-step-prepared",
        command_payload_sha256=canonical_sha256({"legacy": "prepared"}),
        basis=basis_from_view(view, fence),
        previous_state=state,
        artifact_refs=step_projection_artifact_refs(prepared.projection_prepared),
    )
    stored_record = next(
        item
        for item in lifecycle.read_domain_events(execution_id).events
        if item.event_type == STEP_PREPARED_EVENT
    )
    record_wire = stored_record.model_dump(mode="json")
    record_wire["payload"] = fact.model_dump(mode="json")["payload"]
    record_wire["payload_sha256"] = canonical_sha256(record_wire["payload"])
    record_wire["artifact_refs"] = [ref.model_dump(mode="json") for ref in fact.artifact_refs]
    record = DomainEventRecord.model_validate_json(
        json.dumps(record_wire, ensure_ascii=False)
    )
    assert "body_ref" not in record.payload["body"]
    assert canonical_json_bytes(record.payload) == canonical_json_bytes(fact.payload)

    decoded = codec.decode_record(record)
    assert decoded.body == legacy_body
    assert decoded.body.prepared.frozen_snapshot_sha256 == (
        prepared.frozen_snapshot_sha256
    )


def test_step_prepared_reference_codec_reads_historic_compact_body(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    prepared = _step_controller(stack).prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-historic-compact-body",
        occurred_at_unix_ms=NOW,
    )
    record = next(
        item
        for item in lifecycle.read_domain_events(execution_id).events
        if item.event_type == STEP_PREPARED_EVENT
    )
    compact = CompactStepPreparedEventData.from_runtime(
        StepPreparedEventData(prepared=prepared)
    ).model_dump(mode="json")
    payload = json.loads(canonical_json_bytes(record.payload))
    payload["body"] = compact
    payload["body_sha256"] = canonical_sha256(compact)
    payload["event_sha256"] = canonical_sha256(
        {key: value for key, value in payload.items() if key != "event_sha256"}
    )
    historic = record.model_copy(
        update={"payload": payload, "payload_sha256": canonical_sha256(payload)}
    )

    decoded = codec.decode_record(historic)
    assert decoded.body == StepPreparedEventData(prepared=prepared)


def test_step_prepared_reference_rejects_invalid_projection_predecessors(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    _step_controller(stack).prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-reference-predecessor-rejection",
        occurred_at_unix_ms=NOW,
    )
    stream = lifecycle.read_domain_events(execution_id)
    state = codec.fold(stream)
    projection = next(
        item
        for item in state.decoded_events
        if item.record.event_type == "b05.step.projection_prepared"
    )
    prepared_record = next(
        item for item in stream.events if item.event_type == STEP_PREPARED_EVENT
    )
    foreign_projection = type(projection).model_construct(
        record=projection.record.model_copy(
            update={"event_type": "b05.step.projection_intent"}
        ),
        envelope=projection.envelope,
        body=projection.body,
    )
    mismatched_projection = type(projection).model_construct(
        record=projection.record.model_copy(
            update={"transaction_sha256": "0" * 64}
        ),
        envelope=projection.envelope,
        body=projection.body,
    )

    cases = (
        ("missing", prepared_record, ()),
        ("foreign type", prepared_record, ((foreign_projection,),)),
        (
            "not earlier",
            prepared_record.model_copy(
                update={
                    "transaction_sequence": projection.record.transaction_sequence
                }
            ),
            ((projection,),),
        ),
        ("authority conflicts", prepared_record, ((mismatched_projection,),)),
        ("ambiguous", prepared_record, ((projection,), (projection,))),
    )
    for expected, record, sources in cases:
        with pytest.raises(B05CorruptionError) as caught:
            codec.decode_record(record, prior_event_sources=sources)
        assert expected in str(caught.value.__cause__)


def test_reference_step_prepared_rejects_self_consistent_nested_tampering(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    controller = _step_controller(stack)
    controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-compact-tamper",
        occurred_at_unix_ms=NOW,
    )
    record = next(
        item
        for item in lifecycle.read_domain_events(execution_id).events
        if item.event_type == STEP_PREPARED_EVENT
    )
    projection = next(
        item
        for item in codec.fold(
            lifecycle.read_domain_events(execution_id)
        ).decoded_events
        if item.record.event_type == "b05.step.projection_prepared"
    )
    payload = json.loads(canonical_json_bytes(record.payload))
    body = payload["body"]
    assert body["body_ref"] == STEP_PREPARED_REFERENCE_BODY_REF
    body["prepared"]["step"]["created_at_unix_ms"] = NOW + 1
    payload["body_sha256"] = canonical_sha256(body)
    payload["event_sha256"] = canonical_sha256(
        {key: value for key, value in payload.items() if key != "event_sha256"}
    )
    forged = record.model_copy(
        update={
            "payload": payload,
            "payload_sha256": canonical_sha256(payload),
        }
    )

    with pytest.raises(B05CorruptionError, match="invalid registered B05 event body"):
        codec.decode_record(forged, prior_event_sources=((projection,),))


def test_provider_intent_recovers_same_attempt_after_dispatch_crash(
    tmp_path: Path,
) -> None:
    stack, provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    provider = _Provider(crash_after_effect_once=True)
    controller = _step_controller(
        stack,
        provider=provider,
        revocation=_Revocation(),
        effect_start=leases,
    )
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-step",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    intent = controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="provider-intent",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    recovery = controller.recover_step(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="recover-provider-step",
        occurred_at_unix_ms=NOW,
    )
    assert recovery.recovery_session_id == fence.session_id
    assert recovery.recovery_generation == fence.generation
    assert prepared.step.session_id == prepared.activation.session_id
    assert prepared.step.generation == prepared.activation.generation
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    with pytest.raises(RuntimeError, match="crash after provider effect"):
        controller.reconcile_or_dispatch_provider(
            prepared,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="provider-result-crashed",
            occurred_at_unix_ms=NOW,
        )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    result = controller.reconcile_or_dispatch_provider(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="provider-result-recovered",
        occurred_at_unix_ms=NOW,
    )
    assert result.attempt_id == intent.attempt_id
    assert result.outcome_known
    assert provider.dispatch_count == 1
    assert provider_sink.claim_count == 1


def test_revocation_blocks_dispatch_without_mutating_frozen_step(
    tmp_path: Path,
) -> None:
    stack, provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    provider = _Provider()
    controller = _step_controller(
        stack,
        provider=provider,
        revocation=_Revocation(revoked=True),
        effect_start=leases,
    )
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-step",
        occurred_at_unix_ms=NOW,
    )
    frozen_digest = prepared.frozen_snapshot_sha256
    stale = fence
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    with pytest.raises(B05ConflictError):
        controller.provider_intent(
            prepared,
            lease_fence=stale,
            lease_owner_ref="worker-1",
            command_id="old-lease-intent",
            occurred_at_unix_ms=NOW,
        )
    controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="provider-intent",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    with pytest.raises(PermissionError, match="revoked"):
        controller.reconcile_or_dispatch_provider(
            prepared,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="provider-result",
            occurred_at_unix_ms=NOW,
        )
    assert prepared.frozen_snapshot_sha256 == frozen_digest
    assert prepared.route.credential_generation == 3
    assert provider.dispatch_count == 0
    assert provider_sink.claim_count == 0


def test_old_lease_is_rejected_before_effect_claim_or_provider_dispatch(
    tmp_path: Path,
) -> None:
    stack, provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    provider = _Provider()
    revocation = _Revocation()
    controller = _step_controller(
        stack,
        provider=provider,
        revocation=revocation,
        effect_start=leases,
    )
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-step",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="provider-intent",
        occurred_at_unix_ms=NOW,
    )
    stale = fence
    with pytest.raises(B05ConflictError, match="current B04 lease authority"):
        controller.reconcile_or_dispatch_provider(
            prepared,
            lease_fence=stale,
            lease_owner_ref="worker-1",
            command_id="provider-result-with-old-head",
            occurred_at_unix_ms=NOW,
        )
    assert provider_sink.claim_count == 0
    assert provider.dispatch_count == 0


def test_effect_start_verifier_rejects_missing_durable_provider_intent(
    tmp_path: Path,
) -> None:
    stack, provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    controller = _step_controller(stack)
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-without-provider-intent",
        occurred_at_unix_ms=NOW,
    )
    view = lifecycle.read_lifecycle_view(execution_id)
    fence = _refresh_fence(view, fence)
    forged = ProviderEffectStartRequest(
        authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
        task_execution_id=execution_id,
        command_id="forged-provider-effect-start",
        idempotency_key="forged-provider-attempt",
        expected_head_sequence=view.head_sequence,
        expected_head_transaction_sha256=view.head_transaction_sha256,
        expected_generation=view.generation,
        subject_ref=prepared.step.step_id,
        intent_ref="forged-provider-attempt",
        intent_sha256="f" * 64,
        start_deadline_unix_ms=fence.lease_deadline_unix_ms,
        lease_fence=EffectLeaseFence.model_validate(fence.model_dump(mode="json")),
        lease_owner_ref="worker-1",
        artifact_refs=prepared.projection.artifact_refs,
    )
    with pytest.raises(LifecycleAuthorizationError, match="verifier rejected"):
        leases.start_if_current(forged)
    assert provider_sink.claim_count == 0


def _prepared_provider_effect_request(stack):
    execution_id, _admission, lifecycle, _leases, _scheduler, _old, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    controller = _step_controller(stack)
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-warm-effect-verifier",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    cursor = controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="intent-warm-effect-verifier",
        occurred_at_unix_ms=NOW,
    )
    view = lifecycle.read_lifecycle_view(execution_id)
    fence = _refresh_fence(view, fence)
    request = ProviderEffectStartRequest(
        authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
        task_execution_id=execution_id,
        command_id="start-warm-effect-verifier",
        idempotency_key=cursor.attempt_id,
        expected_head_sequence=view.head_sequence,
        expected_head_transaction_sha256=view.head_transaction_sha256,
        expected_generation=view.generation,
        subject_ref=prepared.step.step_id,
        intent_ref=cursor.attempt_id,
        intent_sha256=canonical_sha256(cursor),
        start_deadline_unix_ms=fence.lease_deadline_unix_ms,
        lease_fence=EffectLeaseFence.model_validate(fence.model_dump(mode="json")),
        lease_owner_ref="worker-1",
        artifact_refs=prepared.projection.artifact_refs,
    )
    verifier = lifecycle._effect_start_authorities[
        B05_PROVIDER_EFFECT_AUTHORITY_REF
    ].intent_verifier
    verifier._reader = lifecycle
    domain = lifecycle.read_domain_events(
        execution_id,
        event_types=verifier.domain_event_types,
    )
    context = EffectStartVerificationContext(
        lifecycle_view=view,
        domain_events=domain,
        head_sequence=view.head_sequence,
        head_transaction_sha256=view.head_transaction_sha256,
        generation=view.generation,
    )
    return lifecycle, codec, verifier, request, context


def test_formal_effect_callback_reuses_fold_without_public_reader_reentry(
    tmp_path: Path,
    monkeypatch,
) -> None:
    stack, provider_sink, _tool_sink = _effect_stack(tmp_path)
    _execution_id, _admission, _lifecycle, leases, *_rest = stack
    lifecycle, codec, verifier, request, context = _prepared_provider_effect_request(
        stack
    )
    codec.fold_read_stream(lifecycle, context.domain_events)
    warm_calls = []
    original_fold = codec.fold_read_stream
    original_domain = lifecycle.read_domain_events
    original_lifecycle = lifecycle.read_lifecycle_view

    def guarded_domain(*args, **kwargs):
        assert not getattr(lifecycle_module._EFFECT_START_CALLBACK_STATE, "active", False)
        return original_domain(*args, **kwargs)

    def guarded_lifecycle(*args, **kwargs):
        assert not getattr(lifecycle_module._EFFECT_START_CALLBACK_STATE, "active", False)
        return original_lifecycle(*args, **kwargs)

    def observed_fold(reader, stream):
        if getattr(lifecycle_module._EFFECT_START_CALLBACK_STATE, "active", False):
            warm_calls.append((reader, stream))
        return original_fold(reader, stream)

    monkeypatch.setattr(lifecycle, "read_domain_events", guarded_domain)
    monkeypatch.setattr(lifecycle, "read_lifecycle_view", guarded_lifecycle)
    monkeypatch.setattr(codec, "fold_read_stream", observed_fold)

    receipt = leases.start_if_current(request)

    assert receipt.idempotency_key == request.idempotency_key
    assert provider_sink.claim_count == 1
    assert len(warm_calls) == 1
    assert warm_calls[0][0] is lifecycle
    assert verifier._reader is lifecycle


def test_warm_effect_fold_rejects_forged_context_and_foreign_reader(
    tmp_path: Path,
    monkeypatch,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    lifecycle, codec, verifier, request, context = _prepared_provider_effect_request(
        stack
    )
    codec.fold_read_stream(lifecycle, context.domain_events)
    forged = context.model_copy(
        update={
            "domain_events": context.domain_events.model_copy(update={"events": ()}),
        }
    )
    assert verifier(request, forged) is False

    foreign_reader = object()
    foreign = ProviderEffectIntentVerifier(codec=codec, reader=foreign_reader)

    def reject_warm(*_args, **_kwargs):
        pytest.fail("foreign reader entered the protected warm fold")

    monkeypatch.setattr(codec, "fold_read_stream", reject_warm)
    with lifecycle_module._effect_start_callback_scope(
        owner=lifecycle,
        verification_context=forged,
    ):
        assert foreign(request, forged) is False


def test_authorized_provider_start_recovers_exact_request_after_sink_crash(
    tmp_path: Path,
) -> None:
    stack, provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    provider = _Provider()
    revocation = _Revocation()
    controller = _step_controller(
        stack,
        provider=provider,
        revocation=revocation,
        effect_start=leases,
    )
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-for-authorization-crash",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="intent-for-authorization-crash",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    provider_sink.fail_before_claim_once = True
    with pytest.raises(RuntimeError, match="after authorization"):
        controller.reconcile_or_dispatch_provider(
            prepared,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="result-before-authorization-recovery",
            occurred_at_unix_ms=NOW,
        )
    authorized = lifecycle.read_lifecycle_view(execution_id)
    assert len(authorized.open_effect_start_authorizations) == 1
    assert provider_sink.claim_count == 0 and provider.dispatch_count == 0
    revocation.revoked = True
    fence = _refresh_fence(authorized, fence)
    result = controller.reconcile_or_dispatch_provider(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="result-after-authorization-recovery",
        occurred_at_unix_ms=NOW,
    )
    assert result.outcome_known
    assert provider_sink.claim_count == 1 and provider.dispatch_count == 1
    assert (
        lifecycle.read_lifecycle_view(execution_id).open_effect_start_authorizations
        == ()
    )


def test_close_step_atomically_commits_verified_progress_and_new_plan(
    tmp_path: Path,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    provider = _Provider()
    progress_budget = _ProgressBudget(
        lifecycle=lifecycle,
        leases=leases,
        advance_on_review=True,
    )
    controller = _step_controller(
        stack,
        provider=provider,
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(),
        progress_budget=progress_budget,
    )
    active_item_id = next(
        item.item_id for item in active.items if item.state.value == "active"
    )
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=active_item_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-step",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="provider-intent",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.reconcile_or_dispatch_provider(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="provider-result",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_progress(next_actions=(), stop_conditions=()),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="close-step",
        occurred_at_unix_ms=NOW,
    )
    assert closed.step.outcome is StepOutcome.COMPLETED
    assert (
        next(
            item for item in closed.plan.items if item.item_id == active_item_id
        ).state.value
        == "ready"
    )
    assert closed.progress.controller_item_state == "ready"
    assert closed.progress.continuation.next_actions == ()
    assert closed.progress.continuation.stop_conditions == ()
    assert (
        closed.progress.predecessor_plan_revision_id
        == closed.progress.continuation.plan_revision_id
        == active.plan_revision_id
    )
    assert closed.progress.new_plan_revision_id == closed.plan.plan_revision_id
    with pytest.raises(ValidationError):
        closed.progress.model_copy(
            update={
                "predecessor_plan_revision_id": closed.plan.plan_revision_id,
                "continuation": closed.progress.continuation.model_copy(
                    update={"plan_revision_id": closed.plan.plan_revision_id}
                ),
            }
        )
    assert (
        progress_budget.decisions[
            closed.progress.continuation.proposal_id
        ].request.predecessor_plan_revision_id
        != closed.plan.plan_revision_id
    )
    assert (
        lifecycle.read_lifecycle_view(
            execution_id
        ).task_execution.current_plan_revision_id
        == closed.plan.plan_revision_id
    )
    state = codec.read_fold(lifecycle, execution_id)
    assert state.decoded_events[-3].envelope.event_type == "b05.step.closed"
    assert state.decoded_events[-2].envelope.event_type == "b05.progress.committed"
    assert state.decoded_events[-1].envelope.event_type == "b05.plan.committed"


def test_autonomous_terminal_close_completes_the_single_loop_sentinel(
    tmp_path: Path,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    assert len(active.items) == 1
    assert active.items[0].item_id.startswith("agent-loop-item-")
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(controller_item_state="ready"),
        progress_budget=_ProgressBudget(),
    )
    prepared, fence = _provider_completed_step(
        stack,
        controller,
        active,
        fence,
        prefix="autonomous-terminal",
    )

    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_progress(next_actions=(), stop_conditions=()),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="close-autonomous-terminal",
        occurred_at_unix_ms=NOW,
        terminal_completion=True,
    )

    assert closed.progress.controller_item_state == "completed"
    assert closed.plan.items[0].state.value == "completed"
    assert (
        lifecycle.read_lifecycle_view(execution_id)
        .task_execution.current_plan_revision_id
        == closed.plan.plan_revision_id
    )


def test_close_step_accepts_controller_approved_child_setup_without_evidence(
    tmp_path: Path,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    allocation = _child_allocation()
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(
            approved_child_allocations=(allocation,),
        ),
        progress_budget=_ProgressBudget(),
    )
    prepared, fence = _provider_completed_step(
        stack,
        controller,
        active,
        fence,
        prefix="child-setup",
    )

    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_child_setup_progress(allocation),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="close-child-setup",
        occurred_at_unix_ms=NOW,
    )

    assert closed.progress.controller_item_state == "ready"
    assert closed.progress.continuation.new_evidence == ()
    assert closed.progress.continuation.child_allocations == (allocation,)
    assert (
        next(
            item
            for item in closed.plan.items
            if item.item_id == prepared.activation.active_plan_item_id
        ).state.value
        == "ready"
    )


def test_close_step_still_rejects_unverified_non_allocation_completion(
    tmp_path: Path,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    _execution_id, _admission, _lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(controller_item_state="completed"),
        progress_budget=_ProgressBudget(),
    )
    prepared, fence = _provider_completed_step(
        stack,
        controller,
        active,
        fence,
        prefix="unverified-completion",
    )
    proposal = ProgressProposal(
        summary="Claim completion without durable evidence.",
        requested_tranche=BudgetVector(wall_time_ms=1),
    )

    with pytest.raises(B05ProposalError, match="requires verified durable evidence"):
        controller.close_step(
            prepared,
            outcome=StepOutcome.COMPLETED,
            proposal=proposal,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="close-unverified-completion",
            occurred_at_unix_ms=NOW,
        )


@pytest.mark.parametrize(
    (
        "goal_coverage_item_ids",
        "active_plan_item_id",
        "outcome",
        "failure_class",
        "tool_receipt_refs",
        "expected",
    ),
    [
        (
            ("item-final",),
            "item-support",
            StepOutcome.COMPLETED,
            ProposalFailureClass.NONE,
            ("tool-receipt-1",),
            True,
        ),
        (
            ("item-final",),
            "item-final",
            StepOutcome.COMPLETED,
            ProposalFailureClass.NONE,
            ("tool-receipt-1",),
            False,
        ),
        (
            ("item-final",),
            "item-support",
            StepOutcome.FAILED,
            ProposalFailureClass.TOOL_UNAVAILABLE,
            ("tool-receipt-1",),
            False,
        ),
        (
            ("item-final",),
            "item-support",
            StepOutcome.COMPLETED,
            ProposalFailureClass.NONE,
            (),
            False,
        ),
    ],
)
def test_completed_guard_recognizes_only_non_goal_successful_tool_support(
    goal_coverage_item_ids: tuple[str, ...],
    active_plan_item_id: str,
    outcome: StepOutcome,
    failure_class: ProposalFailureClass,
    tool_receipt_refs: tuple[str, ...],
    expected: bool,
) -> None:
    assert (
        _completed_support_tool_fact(
            goal_coverage_item_ids=goal_coverage_item_ids,
            active_plan_item_id=active_plan_item_id,
            outcome=outcome,
            failure_class=failure_class,
            tool_receipt_refs=tool_receipt_refs,
        )
        is expected
    )


def test_b05_continuation_binding_verifier_attests_exact_open_step_and_plan(
    tmp_path: Path,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    progress_budget = _ProgressBudget()
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
    )
    prepared, _fence = _provider_completed_step(
        stack, controller, active, fence, prefix="binding-verifier"
    )
    settlement = progress_budget.bind_step_settlement(
        execution_id=execution_id,
        step_id=prepared.step.step_id,
        plan_item_id=prepared.activation.active_plan_item_id,
        reservation_id=prepared.budget_grant.reservation_id,
        progress_assessment_ref="progress-assessment-step-1",
        progress_assessment_sha256="b" * 64,
    )
    continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-binding-verifier",
        task_execution_id=execution_id,
        proposed_by=prepared.step.owner,
        generation=lifecycle.read_lifecycle_view(execution_id).generation,
        plan_revision_id=active.plan_revision_id,
        completed_plan_item_ids=(prepared.activation.active_plan_item_id,),
        new_evidence=(_evidence(),),
        unresolved_questions=(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Continue only from this exact predecessor.",),
        requested_tranche=BudgetVector(wall_time_ms=1),
        child_allocations=(),
        stop_conditions=("Stop on binding mismatch.",),
        submitted_at_unix_ms=NOW,
    )
    view = lifecycle.read_lifecycle_view(execution_id)
    session = view.current_session
    assert session is not None and session.lease_id is not None
    request = ContinuationBudgetRequest(
        execution_id=execution_id,
        generation=view.generation,
        b04_head_sequence=view.head_sequence,
        b04_head_transaction_sha256=view.head_transaction_sha256,
        session_id=session.session_id,
        lease_id=session.lease_id,
        step_id=prepared.step.step_id,
        plan_item_id=prepared.activation.active_plan_item_id,
        predecessor_plan_revision_id=active.plan_revision_id,
        predecessor_plan_sha256=canonical_sha256(active),
        predecessor_plan_revision=active.revision,
        settlement=settlement,
        continuation=continuation,
    )
    verifier = B05ContinuationReviewBindingVerifier(
        reader=lifecycle,
        codec=codec,
    )
    verification = verifier.verify_continuation_review_request(
        request=request, view=view
    )
    assert verification is not None
    assert verification.step_id == prepared.step.step_id
    assert verification.settlement_binding_sha256 == settlement.binding_sha256
    assert (
        verifier.verify_continuation_review_request(
            request=request.model_copy(update={"predecessor_plan_sha256": "f" * 64}),
            view=view,
        )
        is None
    )


def test_close_recovers_exact_continuation_decision_after_response_loss(
    tmp_path: Path,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    progress_budget = _ProgressBudget(
        lifecycle=lifecycle,
        leases=leases,
        advance_on_review=True,
        lose_after_decision_once=True,
    )
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(),
        progress_budget=progress_budget,
    )
    prepared, fence = _provider_completed_step(
        stack, controller, active, fence, prefix="continuation-loss"
    )

    with pytest.raises(RuntimeError, match="continuation response loss"):
        controller.close_step(
            prepared,
            outcome=StepOutcome.COMPLETED,
            proposal=_progress(),
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="close-continuation-loss",
            occurred_at_unix_ms=NOW,
        )
    assert not any(
        item.envelope.event_type == "b05.step.closed"
        for item in codec.read_fold(lifecycle, execution_id).decoded_events
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_progress(),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="close-continuation-loss",
        occurred_at_unix_ms=NOW,
    )
    assert closed.step.outcome is StepOutcome.COMPLETED
    assert len(progress_budget.decisions) == 1


@pytest.mark.parametrize(
    "decision",
    (BudgetDecision.REFUSED, BudgetDecision.EMERGENCY_FUSED),
)
@pytest.mark.parametrize("controller_state", ("active", "ready"))
def test_refused_or_fused_continuation_authorizes_only_exact_step_closure(
    tmp_path: Path,
    decision: BudgetDecision,
    controller_state: str,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    progress_budget = _ProgressBudget(
        decision,
        lifecycle=lifecycle,
        leases=leases,
        advance_on_review=True,
    )
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(controller_item_state=controller_state),
        progress_budget=progress_budget,
    )
    prepared, fence = _provider_completed_step(
        stack, controller, active, fence, prefix=f"closure-{decision.value}"
    )
    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_progress(),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"close-{decision.value}",
        occurred_at_unix_ms=NOW,
    )
    budget_decision = progress_budget.decisions[
        closed.progress.continuation.proposal_id
    ]
    assert "approved" not in ProgressBudgetDecision.model_fields
    assert budget_decision.decision is decision
    assert not budget_decision.continuation_authorized
    assert budget_decision.step_closure_authorized
    assert budget_decision.closure_step_id == prepared.step.step_id
    assert closed.progress.controller_item_state == "blocked"
    assert closed.plan.items[0].state.value == "blocked"


@pytest.mark.parametrize(
    ("decision", "expected_state"),
    (
        (BudgetDecision.APPROVED, "ready"),
        (BudgetDecision.REFUSED, "blocked"),
    ),
)
def test_retryable_step_is_ready_only_after_b06_authorizes_new_tranche(
    tmp_path: Path,
    decision: BudgetDecision,
    expected_state: str,
) -> None:
    stack, _provider_sink, _tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    active_item_id = next(
        item.item_id for item in active.items if item.state.value == "active"
    )
    progress_budget = _ProgressBudget(
        decision,
        lifecycle=lifecycle,
        leases=leases,
        advance_on_review=True,
    )
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(
            controller_item_state="ready",
            failure_class=ProposalFailureClass.TRANSIENT,
        ),
        progress_budget=progress_budget,
    )
    prepared, fence = _provider_completed_step(
        stack,
        controller,
        active,
        fence,
        prefix=f"retryable-{decision.value}",
    )
    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.FAILED,
        proposal=_progress(),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"close-retryable-{decision.value}",
        occurred_at_unix_ms=NOW,
    )

    assert closed.progress.controller_item_state == expected_state
    assert (
        next(
            item for item in closed.plan.items if item.item_id == active_item_id
        ).state.value
        == expected_state
    )
    assert (
        progress_budget.decisions[
            closed.progress.continuation.proposal_id
        ].continuation_authorized
        is (decision is BudgetDecision.APPROVED)
    )


@pytest.mark.parametrize("controller_state", ("active", "ready"))
def test_takeover_recovery_keeps_frozen_step_but_closes_into_current_generation(
    tmp_path: Path,
    controller_state: str,
) -> None:
    clock = {"now": NOW}
    stack, provider_sink, _tool_sink = _effect_stack(
        tmp_path, wall_clock=lambda: clock["now"]
    )
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    provider = _Provider()
    controller = _step_controller(
        stack,
        provider=provider,
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(controller_item_state=controller_state),
        progress_budget=_ProgressBudget(),
    )
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-before-takeover",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="provider-intent-before-takeover",
        occurred_at_unix_ms=NOW,
    )
    old_generation = prepared.step.generation
    old_session = prepared.step.session_id
    clock["now"] = fence.lease_deadline_unix_ms
    takeover = leases.takeover_expired(
        execution_id,
        lease_owner_ref="worker-2",
        command_id="takeover-open-step",
        observed_wall_clock_unix_ms=clock["now"],
    )
    controller.recover_step(
        prepared,
        lease_fence=takeover,
        lease_owner_ref="worker-2",
        command_id="claim-recovered-step",
        occurred_at_unix_ms=clock["now"],
    )
    takeover = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), takeover)
    controller.reconcile_or_dispatch_provider(
        prepared,
        lease_fence=takeover,
        lease_owner_ref="worker-2",
        command_id="provider-result-after-takeover",
        occurred_at_unix_ms=clock["now"],
    )
    takeover = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), takeover)
    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_progress(),
        lease_fence=takeover,
        lease_owner_ref="worker-2",
        command_id="close-after-takeover",
        occurred_at_unix_ms=clock["now"],
    )
    assert closed.step.generation == old_generation
    assert closed.step.session_id == old_session
    assert closed.plan.generation_fence == takeover.generation
    assert provider_sink.claim_count == 1


def test_tool_recovery_reuses_attempt_and_preserves_unknown_outcome(
    tmp_path: Path,
) -> None:
    stack, _provider_sink, tool_sink = _effect_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, _old, _codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    tool = _Tool(crash_after_effect_once=True)
    controller = _step_controller(
        stack,
        tool=tool,
        revocation=_Revocation(),
        effect_start=leases,
    )
    prepared = controller.prepare_step(
        execution_id,
        plan_item_ref=next(
            item.item_id for item in active.items if item.state.value == "active"
        ),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="prepare-step",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    request = ToolInvocationRequest(
        step_id=prepared.step.step_id,
        tool_ref="tool:test",
        arguments={"query": "durable"},
    )
    intent = controller.tool_intent(
        prepared,
        request,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="tool-intent",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    with pytest.raises(RuntimeError, match="crash after tool dispatch"):
        controller.reconcile_or_dispatch_tool(
            prepared,
            request,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="tool-result-crashed",
            occurred_at_unix_ms=NOW,
        )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    result = controller.reconcile_or_dispatch_tool(
        prepared,
        request,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="tool-result-recovered",
        occurred_at_unix_ms=NOW,
    )
    assert result.attempt_id == intent.attempt_id
    assert not result.outcome_known
    assert result.result_sha256 is None
    assert len(set(tool_sink.attempt_ids)) == 1
    assert tool.dispatch_count == 1
