from __future__ import annotations

from collections.abc import Mapping

import logging
import threading
import time
import traceback
from datetime import date, datetime, timezone
from pathlib import Path
from typing import Literal

from pydantic import ValidationError

from .budget import (
    ReservationTerminalState,
    child_allocation_capacity,
    deterministic_child_tranche_from_step_limit,
    normalize_child_continuation_request,
)
from .children import ChildSpawnRequest
from .child_runtime import ChildContextTooLargeError
from .compaction import ContextCompactionProviderError
from .config import ChildModelSelectionPolicy
from .consultation import (
    CONSULTATION_OBLIGATION_AUTHORITY_REF,
    B05ConflictError,
    ConsultationCheckpointMaterial,
    ConsultationController,
    ConsultationCrossDomainGate,
    ConsultationDeadlineDecision,
    ConsultationDraft,
)
from .contracts import (
    ArtifactRef,
    ChildDeliveryState,
    ConsultationRequest,
    ConsultationReply,
    ParentReviewDisposition,
    PlanItemState,
    TaskLifecycleState,
    TerminalDisposition,
    canonical_sha256,
)
from .context import ContextProjectionTooLargeError
from .lifecycle import (
    EffectStartConflictError,
    FinalizationBlockedError,
    LifecycleConflictError,
)
from .leases import (
    LeaseFence,
    _main_session_checkpoint,
    _main_session_owner_scope,
    _same_lease_identity,
)
from .finalization_barriers import TaskFinalizationBarrierCoordinator
from .main_agent import (
    AcceptanceLineageProof,
    ControllerYield,
    ControllerYieldKind,
    FinalEvidenceVerification,
    MainActivatedEventData,
    MainAgentController,
    ModelSafeChildAllocationGuidance,
    ModelSafeChildCandidateChoice,
    ProviderProposalDecodedEventData,
    TerminalPolicyVerification,
    proposal_application_request,
)
from .planning import (
    B05CorruptionError,
    B05StepBudgetRefused,
    B05ProposalError,
    PlanCommittedEventData,
    PlanningController,
    ProposalAppliedEventData,
    ProgressCommittedEventData,
    eligible_plan_item_ids,
    require_autonomous_loop_plan,
    latest_plan_revision,
)
from .progress import ProgressPolicyAdapter
from .steps import (
    b05_event_artifact_dependencies,
    CursorKind,
    IncompleteStepGrantState,
    StepClosedEventData,
    StepClosureVerification,
    StepController,
    StepCursorEventData,
    StepPreparedEventData,
    UnpreparedStepGrantSettlementRequest,
    open_prepared_steps,
    step_projection_artifact_refs,
)
from .store import LedgerSealedError
from .store.final_records import FinalLedgerRecord
from .tool_runtime import KernelTaskToolExecutionPort
from .timing_diagnostics import (
    TaskTimingCaptureOwner,
    record_timeline_event,
    timed,
    timing_span,
)
from .worker_failure_diagnostics import (
    RuntimeWorkerFailureDiagnostics,
    WORKER_FAILURE_PRIMARY_STAGE,
    WORKER_FAILURE_CLOSURE_STAGE,
)
from .out_of_band_diagnostics import OutOfBandProgressJournal


_CONTROLLER_YIELD_TIMING_STAGES: dict[ControllerYieldKind, str] = {
    ControllerYieldKind.CONTINUE: "driver.controller-yield.continue",
    ControllerYieldKind.WAITING_FOR_BEICHEN: (
        "driver.controller-yield.waiting_for_beichen"
    ),
    ControllerYieldKind.PROVIDER_INTENT_DURABLE: (
        "driver.controller-yield.provider_intent_durable"
    ),
    ControllerYieldKind.PROVIDER_RESULT_DURABLE: (
        "driver.controller-yield.provider_result_durable"
    ),
    ControllerYieldKind.TOOL_INTENT_DURABLE: (
        "driver.controller-yield.tool_intent_durable"
    ),
    ControllerYieldKind.TOOL_RESULT_DURABLE: (
        "driver.controller-yield.tool_result_durable"
    ),
    ControllerYieldKind.PROGRESS_PROPOSED: (
        "driver.controller-yield.progress_proposed"
    ),
    ControllerYieldKind.FINALIZING: "driver.controller-yield.finalizing",
    ControllerYieldKind.CANCELLING: "driver.controller-yield.cancelling",
    ControllerYieldKind.DORMANT: "driver.controller-yield.dormant",
}


def _finalization_block_reason(error: FinalizationBlockedError) -> str:
    """Reduce fixed finalization failures to content-free diagnostic codes."""

    message = str(error)
    exact = {
        "open effect-start authorization blocks finalization": (
            "finalization.open_effect_authorization"
        ),
        "open consultation blocks finalization": "finalization.open_consultation",
        "child obligations lack durable evidence": (
            "finalization.child_evidence_missing"
        ),
        "child barrier and detached assignment ledger disagree": (
            "finalization.child_barrier_disagrees"
        ),
        "child barrier contains an obligation outside published assignments": (
            "finalization.child_barrier_foreign_obligation"
        ),
    }
    if message in exact:
        return exact[message]
    if message.startswith("Child settlement obligations block finalization:"):
        return "finalization.child_settlement_open"
    if message.startswith("an undispatched Child cannot be detached"):
        return "finalization.child_undispatched"
    if message.startswith("detached Child lacks an exact live runtime fence"):
        return "finalization.child_runtime_fence_missing"
    for domain in ("child", "tool"):
        if message == f"{domain} obligations lack closed durable evidence":
            return f"finalization.{domain}_evidence_not_closed"
        if message == f"{domain} barrier has no production freshness verifier":
            return f"finalization.{domain}_freshness_verifier_missing"
        if message == f"{domain} barrier freshness verification failed":
            return f"finalization.{domain}_freshness_check_failed"
        if message == f"{domain} barrier evidence is stale at the source head":
            return f"finalization.{domain}_evidence_stale"
    return "finalization.other_blocked"


def _latest_decoded_proposal_projection(state) -> tuple[str | None, str]:
    """Project the latest typed proposal from the already-read B05 fold."""

    latest_index = -1
    latest = None
    for index, item in enumerate(state.decoded_events):
        if isinstance(item.body, ProviderProposalDecodedEventData):
            latest_index = index
            latest = item.body
    if latest is None:
        return None, "none"

    application = proposal_application_request(latest)
    applied = any(
        isinstance(item.body, ProposalAppliedEventData)
        and item.body.application == application
        for item in state.decoded_events[latest_index + 1 :]
    )
    return application.application_kind.value, "applied" if applied else "pending"


def _progress_snapshot(
    state,
    view,
    *,
    cycle_phase: str,
    latest_controller_yield: str | None = None,
    blocked_head: str | None = None,
) -> dict[str, object]:
    """Project already-read controller facts without another ledger read."""

    prepared = open_prepared_steps(state)
    closed = tuple(
        item.body
        for item in state.decoded_events
        if isinstance(item.body, StepClosedEventData)
    )
    cursors = tuple(
        item.body.cursor
        for item in state.decoded_events
        if isinstance(item.body, StepCursorEventData)
    )
    try:
        plan = latest_plan_revision(state)
    except Exception:
        plan = None
    assignments = tuple(view.child_assignments)
    latest_decoded_proposal_kind, latest_decoded_proposal_state = (
        _latest_decoded_proposal_projection(state)
    )
    value: dict[str, object] = {
        "cycle_phase": cycle_phase,
        "open_prepared_step_count": len(prepared),
        "closed_step_count": len(closed),
        "provider_intent_count": sum(
            cursor.kind is CursorKind.PROVIDER_INTENT for cursor in cursors
        ),
        "provider_completed_count": sum(
            cursor.kind is CursorKind.PROVIDER_COMPLETED for cursor in cursors
        ),
        "provider_outcome_unknown_count": sum(
            cursor.kind is CursorKind.PROVIDER_OUTCOME_UNKNOWN for cursor in cursors
        ),
        "child_result_count": len(view.child_results),
        "child_review_pending_count": sum(
            item.parent_review is ParentReviewDisposition.PENDING
            for item in assignments
        ),
        "child_reviewed_count": sum(
            item.parent_review is not ParentReviewDisposition.PENDING
            for item in assignments
        ),
        "child_reconciled_count": sum(
            item.delivery_state is ChildDeliveryState.RECONCILED
            for item in assignments
        ),
        "latest_decoded_proposal_kind": latest_decoded_proposal_kind,
        "latest_decoded_proposal_state": latest_decoded_proposal_state,
    }
    if plan is not None:
        value.update(
            {
                "plan_ready_count": sum(
                    item.state is PlanItemState.READY for item in plan.items
                ),
                "plan_active_count": sum(
                    item.state is PlanItemState.ACTIVE for item in plan.items
                ),
                "plan_eligible_count": len(eligible_plan_item_ids(plan)),
            }
        )
    if latest_controller_yield is not None:
        value["latest_controller_yield"] = latest_controller_yield
    if (
        isinstance(blocked_head, str)
        and len(blocked_head) >= 16
        and all(character in "0123456789abcdef" for character in blocked_head[:16])
    ):
        value["blocked_head_sha256_prefix"] = blocked_head[:16]
    return value


class TaskRuntimeDriverError(RuntimeError):
    code = "llm.workbench.v2.task_runtime_driver_error"


class TaskRuntimeDriverConflict(TaskRuntimeDriverError):
    code = "llm.workbench.v2.task_runtime_driver_conflict"


_VALIDATION_LOG_TYPES = frozenset({
    "assertion_error", "bool_parsing", "bool_type", "dict_type",
    "extra_forbidden", "float_parsing", "float_type", "greater_than",
    "greater_than_equal", "int_parsing", "int_type", "json_invalid",
    "json_type", "less_than", "less_than_equal", "list_type", "literal_error",
    "missing", "model_type", "none_required", "string_pattern_mismatch",
    "string_too_long", "string_too_short", "string_type", "tuple_type",
    "value_error",
})
_VALIDATION_LOG_FIELDS = frozenset({
    "schema_version", "goal", "canonical_goal", "acceptance_contract", "plan", "items",
    "criteria", "summary", "content", "registered_projection",
    "context_projection", "evidence_projection", "working_call_result_groups",
    "model_projection", "result", "work_product", "payload", "segments",
    "literal", "reference", "source", "source_authority_sha256", "text_sha256",
    "evidence_refs", "scoped_consultation_resolution",
})


def _log_worker_failure(execution_id: str, error: Exception) -> None:
    # Keep code locations, not exception messages, locals or provider payloads.
    chain = []
    seen = set()
    current: BaseException | None = error
    while current is not None and id(current) not in seen and len(chain) < 8:
        seen.add(id(current))
        frames = [
            f"{Path(frame.f_code.co_filename).name}:{line}:{frame.f_code.co_name}"
            for frame, line in traceback.walk_tb(current.__traceback__)
        ]
        cause = {"type": type(current).__name__, "frames": frames[-16:]}
        fence_rejection = getattr(current, "_fence_rejection", None)
        if type(fence_rejection) is dict:
            cause["fence_rejection"] = {
                field: fence_rejection[field]
                for field in (
                    "head_mismatch", "generation_mismatch", "identity_mismatch",
                    "deadline_expired", "deadline_mismatch", "session_state_invalid", "expected_sequence",
                    "current_sequence", "expected_generation", "current_generation",
                    "observed_at_unix_ms", "deadline_unix_ms", "expected_deadline_unix_ms",
                )
                if field in fence_rejection
                and (type(fence_rejection[field]) in {bool, int} or fence_rejection[field] is None)
            }
        if isinstance(current, OSError):
            for field in ("errno", "winerror"):
                value = getattr(current, field, None)
                if type(value) is int:
                    cause[field] = value
        if isinstance(current, ValidationError):
            cause["validation_error_count"] = current.error_count()
            cause["validation_errors"] = [
                {
                    "type": item["type"] if item["type"] in _VALIDATION_LOG_TYPES else "unknown",
                    "loc": tuple(
                        part if (
                            type(part) is str and part in _VALIDATION_LOG_FIELDS
                        ) or (
                            type(part) is int and 0 <= part <= 4096
                        ) else "unknown"
                        for part in item["loc"][:12]
                    ),
                }
                for item in current.errors(
                    include_url=False, include_context=False, include_input=False,
                )[:8]
            ]
        chain.append(cause)
        current = current.__cause__ or (
            None if current.__suppress_context__ else current.__context__
        )
    logging.getLogger(__name__).error(
        "workbench.task.worker_failure task_digest=%s causes=%s",
        canonical_sha256(execution_id), chain,
    )


def _normalize_child_allocation_authority(allocation, managed_child_policy):
    """Apply only frozen Child model/capability authority to one proposal."""

    allowed_model_order = managed_child_policy.allowed_model_refs
    if not allowed_model_order or not set(allocation.capability_subset).issubset(
        managed_child_policy.parent_capabilities
    ):
        return None
    controller_selects_model = (
        managed_child_policy.child_model_selection_policy
        is ChildModelSelectionPolicy.CONTROLLER_PREFERRED_ORDER
    )
    if (
        not controller_selects_model
        and allocation.proposed_model_option_ref not in set(allowed_model_order)
    ):
        return None
    updates = {"capability_subset": tuple(sorted(allocation.capability_subset))}
    if controller_selects_model:
        updates.update(
            proposed_model_option_ref=allowed_model_order[0],
            selection_reason=(
                "Controller selected the first model in the frozen Child allowlist."
            ),
        )
    return allocation.model_copy(update=updates)


class _ConsultationPolicy:
    """Resolve only the management-frozen policy for this Task port."""

    def __init__(self, kernel: object, task_port_ref: str) -> None:
        self._kernel = kernel
        self._task_port_ref = task_port_ref

    def decide_deadline(
        self,
        *,
        execution_id: str,
        draft: ConsultationDraft,
    ) -> ConsultationDeadlineDecision:
        del execution_id, draft
        decision = self._kernel.consultation_policies.get(self._task_port_ref)
        if type(decision) is not ConsultationDeadlineDecision:
            raise B05ProposalError(
                "authenticated Beichen consultation is not enabled for this Task port"
            )
        return decision


class _ConsultationCheckpoint:
    """Freeze existing B05/B06/B07/B08 facts without creating another state root."""

    def __init__(self, kernel: object) -> None:
        self._kernel = kernel

    def freeze_checkpoint(
        self,
        *,
        execution_id: str,
        plan_revision_id: str,
        generation: int,
        source_step_id: str | None,
    ) -> ConsultationCheckpointMaterial:
        kernel = self._kernel
        view = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        state = kernel.composition.b05_codec.read_fold(
            kernel.composition.lifecycle,
            execution_id,
        )
        plan = latest_plan_revision(state)
        prepared_sources = tuple(
            item.body.prepared
            for item in state.decoded_events
            if isinstance(item.body, StepPreparedEventData)
            and item.body.prepared.step.step_id == source_step_id
        )
        closed_sources = tuple(
            item.body
            for item in state.decoded_events
            if isinstance(item.body, StepClosedEventData)
            and item.body.step.step_id == source_step_id
        )
        if (
            source_step_id is None
            or len(prepared_sources) != 1
            or len(closed_sources) != 1
        ):
            raise TaskRuntimeDriverConflict(
                "consultation checkpoint lacks one durable closed source Step"
            )
        prepared = prepared_sources[0]
        closed = closed_sources[0]
        child_binding = kernel._child_runtime_binding
        child_controller = getattr(child_binding, "_controller", None)
        if child_controller is None:
            raise TaskRuntimeDriverConflict("Child barrier authority is not composed")
        child = child_controller.child_barrier_evidence(
            execution_id=execution_id,
            observed_at_unix_ms=max(
                kernel.composition.lease_manager.observed_wall_clock_high_water(
                    execution_id
                ),
                view.task_execution.updated_at_unix_ms,
            ),
        )
        in_flight = tuple(view.open_effect_start_authorizations)
        if (
            view.generation != generation
            or plan.plan_revision_id != plan_revision_id
            or plan.generation_fence != generation
            or prepared.activation.execution_id != execution_id
            or prepared.step.owner.task_execution_id != execution_id
            or closed.step.owner != prepared.step.owner
            or closed.step.session_id != prepared.step.session_id
            or closed.step.generation != prepared.step.generation
            or closed.step.plan_revision_id != prepared.step.plan_revision_id
            or closed.active_plan_item_id
            != prepared.activation.active_plan_item_id
            or closed.new_plan_revision_id != plan.plan_revision_id
            or open_prepared_steps(state)
            or not child.closed
            or child.open_obligation_refs
            or in_flight
        ):
            raise TaskRuntimeDriverConflict(
                "consultation checkpoint has open or stale work"
            )
        budget = kernel.composition.budget_governor.read_state(execution_id)
        artifact_refs: list[ArtifactRef] = []
        seen_artifacts: set[tuple[str, str]] = set()
        for item in (
            *step_projection_artifact_refs(prepared.projection_prepared),
            *closed.evidence_refs,
        ):
            key = (item.artifact_ref, item.sha256)
            if key not in seen_artifacts:
                seen_artifacts.add(key)
                artifact_refs.append(item)
        return ConsultationCheckpointMaterial(
            source_authority=CONSULTATION_OBLIGATION_AUTHORITY_REF,
            plan_revision_id=plan.plan_revision_id,
            plan_sha256=canonical_sha256(plan),
            budget_sha256=canonical_sha256(budget),
            context_sha256=prepared.projection.context_sha256,
            child_barrier_closed=True,
            in_flight_tool_attempts=0,
            artifact_refs=tuple(artifact_refs),
        )


class _AlreadyAuthenticatedBeichenReply:
    """Private G1 ingress; B14 must authenticate transport before calling it."""

    def authenticate_reply(self, received: object) -> ConsultationReply:
        if type(received) is not ConsultationReply:
            raise PermissionError("Beichen reply lacks the trusted typed ingress")
        return received


class _DispatchRevocationAdapter:
    """Recheck the frozen managed route immediately before physical dispatch."""

    def __init__(self, kernel: object) -> None:
        self._kernel = kernel

    def assert_provider_dispatch_allowed(
        self,
        *,
        execution_id: str,
        provider_ref: str,
        credential_generation: int,
    ) -> None:
        del execution_id
        matches = self._kernel._provider_binding.require_executor().provider_bindings(
            provider_ref
        )
        if not matches:
            raise TaskRuntimeDriverConflict("provider route was revoked")
        if credential_generation == 0:
            if any(item.credential_ref is None for item in matches):
                return
            raise TaskRuntimeDriverConflict("provider credential binding changed")
        for binding in matches:
            if (
                binding.credential_ref is not None
                and binding.credential_generation == credential_generation
                and self._kernel.credential_store.describe_ref(
                    binding.credential_ref
                ).generation
                == credential_generation
            ):
                return
        raise TaskRuntimeDriverConflict("provider credential generation was revoked")

    def assert_tool_dispatch_allowed(
        self,
        *,
        execution_id: str,
        tool_ref: str,
    ) -> None:
        del execution_id
        descriptors = self._kernel.composition.tool_registry.management_snapshot.descriptors
        if not any(item.descriptor_ref == tool_ref for item in descriptors):
            raise TaskRuntimeDriverConflict("tool descriptor was revoked")


class _StepEvidenceVerifier:
    def __init__(self, task_store: object) -> None:
        self._task_store = task_store

    def verify_closure(
        self,
        *,
        prepared,
        provider_cursor,
        tool_cursors,
        outcome,
        proposal,
    ) -> StepClosureVerification:
        if (
            provider_cursor.kind is not CursorKind.PROVIDER_COMPLETED
            or not provider_cursor.outcome_known
            or provider_cursor.receipt_ref is None
            or any(
                item.receipt_ref is None
                or item.kind not in {CursorKind.TOOL_COMPLETED, CursorKind.TOOL_OUTCOME_UNKNOWN}
                for item in tool_cursors
            )
        ):
            raise TaskRuntimeDriverConflict(
                "Step accounting requires a known provider and terminal tools"
            )
        for cursor in tool_cursors:
            if cursor.kind is not CursorKind.TOOL_OUTCOME_UNKNOWN:
                continue
            from .tools.execution_gateway import (
                B03DurableToolAttemptLedger, GatewayAttemptPhase, tool_terminal_cursor_binding,
            )

            record = B03DurableToolAttemptLedger(
                store=self._task_store, execution_id=prepared.activation.execution_id,
            ).read(cursor.attempt_id)
            binding = cursor.tool_terminal_binding
            pair = None if record is None else record.call_result_pair
            if (record is None or record.phase is not GatewayAttemptPhase.TERMINAL
                    or pair is None or binding is None
                    or binding != tool_terminal_cursor_binding(pair)):
                raise TaskRuntimeDriverConflict("unknown tool result is not durably closed for delivery")
        for artifact in proposal.evidence_refs:
            if (
                artifact.media_type == "application/vnd.yichen.provider-result+json"
                and artifact not in prepared.projection.artifact_refs
            ):
                raise TaskRuntimeDriverConflict(
                    "provider work product was not disclosed to this consuming Step"
                )
            self._task_store.read_artifact(
                prepared.activation.execution_id,
                artifact,
            )
        values = {
            "schema_version": "1.0",
            "verifier_ref": "workbench:v2:canonical-step-evidence",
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


class _FinalEvidenceVerifier:
    def __init__(self, task_store: object) -> None:
        self._task_store = task_store

    @staticmethod
    def _artifact_map(artifacts: tuple[ArtifactRef, ...]) -> dict[str, ArtifactRef]:
        return {canonical_sha256(item): item for item in artifacts}

    def verify_final_evidence(
        self,
        *,
        execution_id,
        generation,
        plan,
        state,
        terminal,
    ) -> FinalEvidenceVerification:
        require_autonomous_loop_plan(plan)
        closed = tuple(
            item.body
            for item in state.decoded_events
            if isinstance(item.body, StepClosedEventData)
            and item.body.active_plan_item_id == plan.items[0].item_id
        )
        if not closed:
            raise TaskRuntimeDriverConflict(
                "autonomous terminal lacks a closed physical Step"
            )
        reviews = {
            item.acceptance_criterion_sha256: item
            for item in terminal.acceptance_review
        }
        durable = self._artifact_map(
            tuple(
                artifact
                for event in state.decoded_events
                for artifact in b05_event_artifact_dependencies(event)
            )
        )
        referenced = self._artifact_map(
            tuple(
                artifact
                for review in terminal.acceptance_review
                for artifact in review.evidence_refs
            )
            + terminal.overall_evidence_refs
        )
        if not referenced.keys() <= durable.keys():
            raise TaskRuntimeDriverConflict(
                "autonomous terminal references a non-durable task artifact"
            )
        for artifact in referenced.values():
            self._task_store.read_artifact(execution_id, artifact)
        verified_artifacts = tuple(referenced[key] for key in sorted(referenced))
        closed_step_ids = tuple(item.step.step_id for item in closed)
        proofs = tuple(
            AcceptanceLineageProof(
                acceptance_criterion_sha256=coverage.acceptance_criterion_sha256,
                completed_plan_item_ids=(),
                closed_step_ids=closed_step_ids,
                artifact_refs=reviews[
                    coverage.acceptance_criterion_sha256
                ].evidence_refs,
            )
            for coverage in plan.acceptance_coverage
        )
        values = {
            "schema_version": "1.0",
            "verifier_ref": "workbench:v2:autonomous-physical-lineage",
            "execution_id": execution_id,
            "generation": generation,
            "plan_revision_id": plan.plan_revision_id,
            "plan_sha256": canonical_sha256(plan),
            "terminal_proposal_sha256": canonical_sha256(terminal),
            "acceptance_proofs": proofs,
            "verified_artifact_refs": verified_artifacts,
        }
        return FinalEvidenceVerification(
            **values,
            verification_sha256=canonical_sha256(
                {
                    **values,
                    "acceptance_proofs": [
                        item.model_dump(mode="json") for item in proofs
                    ],
                    "verified_artifact_refs": [
                        item.model_dump(mode="json") for item in verified_artifacts
                    ],
                }
            ),
        )


class _TerminalPolicyVerifier:
    def verify_terminal_policy(
        self,
        *,
        execution_id,
        acceptance,
        terminal,
        evidence,
    ) -> TerminalPolicyVerification:
        del evidence
        expected = {canonical_sha256(item) for item in acceptance.criteria}
        reviewed = {
            item.acceptance_criterion_sha256 for item in terminal.acceptance_review
        }
        if (
            terminal.disposition
            not in {
                TerminalDisposition.COMPLETED,
                TerminalDisposition.FAILED,
                TerminalDisposition.BLOCKED,
            }
            or reviewed != expected
            or not terminal.self_review.strip()
        ):
            raise TaskRuntimeDriverConflict("terminal policy did not pass")
        values = {
            "schema_version": "2.0",
            "verifier_ref": "workbench:v2:terminal-policy",
            "execution_id": execution_id,
            "terminal_proposal_sha256": canonical_sha256(terminal),
            "self_review_structure_valid": True,
            "forbidden_outcomes_evaluation": "agent_self_review_only",
            "disposition_allowed": True,
        }
        return TerminalPolicyVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _DriverFinalizationPort:
    """Refresh source-owned barriers only when B05 is actually finalizing."""

    def __init__(
        self,
        *,
        kernel: object,
        barriers: TaskFinalizationBarrierCoordinator,
        terminal_closer,
    ) -> None:
        self._kernel = kernel
        self._barriers = barriers
        self._terminal_closer = terminal_closer

    def close_provider_terminal(self, *, prepared, cursor, occurred_at_unix_ms):
        return self._terminal_closer(
            prepared=prepared, cursor=cursor,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def assert_finalization_allowed(
        self,
        execution_id: str,
        *,
        allow_unclosed_children: bool = False,
    ):
        lifecycle = self._kernel.composition.lifecycle
        view = lifecycle.read_lifecycle_view(execution_id)
        now = max(
            self._kernel.composition.lease_manager.observed_wall_clock_high_water(
                execution_id
            ),
            view.task_execution.updated_at_unix_ms,
        )
        self._barriers.refresh_closed(
            execution_id,
            observed_at_unix_ms=now,
            allow_unclosed_children=allow_unclosed_children,
        )
        return lifecycle.assert_finalization_allowed(
            execution_id,
            allow_unclosed_children=allow_unclosed_children,
        )

    def request_agent_terminal_abort(
        self,
        execution_id: str,
        *,
        terminal,
        command_id: str,
        occurred_at_unix_ms: int,
    ):
        requester = {
            TerminalDisposition.FAILED: _AGENT_TERMINAL_FAILED_REQUESTER,
            TerminalDisposition.BLOCKED: _AGENT_TERMINAL_BLOCKED_REQUESTER,
        }.get(terminal.disposition)
        if requester is None:
            raise TaskRuntimeDriverConflict(
                "only failed or blocked Agent terminal can abort open work"
            )
        return self._kernel.composition.lifecycle.request_cancel(
            execution_id,
            command_id=(
                "driver-agent-terminal-abort-"
                + canonical_sha256([command_id, terminal.disposition.value])[:48]
            ),
            reason=terminal.summary,
            requested_by=requester,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def enter_finalizing(
        self,
        execution_id: str,
        *,
        command_id: str,
        occurred_at_unix_ms: int,
        allow_unclosed_children: bool = False,
    ):
        return self._kernel.composition.lifecycle.enter_finalizing(
            execution_id,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
            allow_unclosed_children=allow_unclosed_children,
        )


_AGENT_TERMINAL_FAILED_REQUESTER = (
    "workbench:v2:task-runtime-driver:agent.failed"
)
_AGENT_TERMINAL_BLOCKED_REQUESTER = (
    "workbench:v2:task-runtime-driver:agent.blocked"
)


class _TaskRuntimeDriver:
    """Small condition loop over the already-owned B04/B05 authorities."""

    _OWNER_REF = "workbench:v2:task-runtime-driver"
    _PLAN_BLOCK_REQUESTER = _OWNER_REF + ":plan.no_eligible_items"
    _WORKER_FAILURE_REQUESTER = _OWNER_REF + ":driver.worker_failure"
    _CONTEXT_PROJECTION_TOO_LARGE_REQUESTER = (
        _OWNER_REF + ":context_projection_too_large"
    )
    _CHILD_CONTEXT_TOO_LARGE_REQUESTER = _OWNER_REF + ":child_context_too_large"
    _BUDGET_BLOCK_REQUESTER = _OWNER_REF + ":driver.step_budget_refused"
    _PROVIDER_FAILURE_REQUESTER = _OWNER_REF + ":provider.failed"
    _PROVIDER_OUTCOME_UNKNOWN_REQUESTER = (
        _OWNER_REF + ":provider.outcome_unknown"
    )
    _PROVIDER_CONTEXT_LENGTH_UNSUPPORTED_REQUESTER = (
        _OWNER_REF + ":provider_context_length_unsupported"
    )
    def __init__(self, kernel: object) -> None:
        self._kernel = kernel
        self._revocation = _DispatchRevocationAdapter(kernel)
        self._step_evidence = _StepEvidenceVerifier(kernel.task_store)
        self._final_evidence = _FinalEvidenceVerifier(kernel.task_store)
        self._terminal_policy = _TerminalPolicyVerifier()
        self._consultation_checkpoint = _ConsultationCheckpoint(kernel)
        self._reply_authenticator = _AlreadyAuthenticatedBeichenReply()
        child_controller = getattr(kernel._child_runtime_binding, "_controller", None)
        if (
            child_controller is None
            or kernel._tool_barrier is None
        ):
            raise TaskRuntimeDriverConflict(
                "Task runtime finalization barriers are not composed"
            )
        self._finalization_barriers = TaskFinalizationBarrierCoordinator(
            lifecycle=kernel.composition.lifecycle,
            child_controller=child_controller,
            tool_obligations=kernel._tool_barrier,
        )
        self._finalization_port = _DriverFinalizationPort(
            kernel=kernel,
            barriers=self._finalization_barriers,
            terminal_closer=self._close_provider_terminal,
        )
        self._stop_requested = threading.Event()
        self._lock = threading.RLock()
        self._workers: dict[str, threading.Thread] = {}
        self._blocked_heads: dict[str, str] = {}
        self._failures: dict[str, Exception] = {}
        self._worker_failure_diagnostics = RuntimeWorkerFailureDiagnostics(
            wall_clock=kernel.composition.lease_manager._wall_clock,
        )
        self._waiting_consultations: dict[str, ConsultationRequest] = {}
        self._detached_child_groups: dict[str, FinalLedgerRecord] = {}
        self._coordinator: threading.Thread | None = None
        self._last_retention_check_local_date: date | None = None
        self._progress_lock = threading.Lock()
        self._progress_snapshots: dict[str, dict[str, object]] = {}
        self._scheduler_closing_diagnostic_states: dict[
            str, tuple[str, int | None, str | None]
        ] = {}
        self._out_of_band_diagnostics = OutOfBandProgressJournal(
            kernel.task_store.data_root,
            wall_clock_ms=kernel.composition.lease_manager._wall_clock,
        )
        self._timing_capture = TaskTimingCaptureOwner(
            wall_clock_ms=kernel.composition.lease_manager._wall_clock,
            transition_observer=self._persist_timing_transition,
        )

    def arm_timing_capture(
        self,
        window_ms: int,
        profile_mode: Literal["timing", "first-party-stacks"] = "timing",
        *,
        execution_id: str | None = None,
    ) -> Mapping[str, object]:
        if execution_id is not None:
            return self._timing_capture.arm_task(
                execution_id,
                window_ms,
                profile_mode,
            )
        return self._timing_capture.arm_next_task(window_ms, profile_mode)

    def read_timing_capture(self, execution_id: str) -> Mapping[str, object] | None:
        return self._timing_capture.snapshot(execution_id)

    def timing_observation_scope(self, execution_id: str):
        return self._timing_capture.observation_scope(execution_id)

    def record_release_probe(
        self,
        execution_id: str,
        *,
        resource: str,
        phase: str,
        outcome: str,
    ) -> None:
        self._timing_capture.record_release_probe_for_execution(
            execution_id,
            resource=resource,
            phase=phase,
            outcome=outcome,
        )

    def read_worker_failures(self, execution_id: str) -> tuple[Mapping[str, object], ...] | None:
        return self._worker_failure_diagnostics.recent_for_execution(execution_id)

    def read_progress(self, execution_id: str) -> Mapping[str, object] | None:
        if not self._progress_lock.acquire(blocking=False):
            return None
        try:
            value = self._progress_snapshots.get(execution_id)
            return dict(value) if value is not None else None
        finally:
            self._progress_lock.release()

    def _record_cancel_causal(
        self,
        execution_id: str,
        stage: str,
        *,
        outcome: str,
        reason_code: str | None = None,
        view=None,
        diagnostic_head_sequence: int | None = None,
        diagnostic_head_transaction_sha256: str | None = None,
        head_basis: str | None = None,
        active_reservation_refs: tuple[str, ...] = (),
        open_authorization_refs: tuple[str, ...] = (),
        pending_refs: tuple[str, ...] = (),
    ) -> None:
        try:
            self._out_of_band_diagnostics.record_causal(
                "cancel_close",
                stage,
                outcome=outcome,
                execution_id=execution_id,
                reason_code=reason_code,
                head_sequence=(
                    diagnostic_head_sequence
                    if diagnostic_head_sequence is not None
                    else None if view is None else view.head_sequence
                ),
                head_transaction_sha256=(
                    diagnostic_head_transaction_sha256
                    if diagnostic_head_transaction_sha256 is not None
                    else None if view is None else view.head_transaction_sha256
                ),
                head_basis=(
                    head_basis
                    if head_basis is not None
                    else "current" if view is not None else "unknown"
                ),
                active_reservation_refs=active_reservation_refs,
                open_authorization_refs=open_authorization_refs,
                pending_refs=pending_refs,
            )
        except Exception:
            return

    def record_shutdown_stage(self, stage: str, *, outcome: str) -> None:
        try:
            self._out_of_band_diagnostics.record_causal(
                "shutdown",
                stage,
                outcome=outcome,
            )
        except Exception:
            return

    def _shutdown_thread_facts(
        self,
    ) -> tuple[
        bool,
        threading.Thread | None,
        tuple[Mapping[str, object], ...],
    ]:
        if not self._lock.acquire(blocking=False):
            return False, None, ()
        try:
            coordinator = self._coordinator
            workers = tuple(
                (execution_id, worker)
                for execution_id, worker in self._workers.items()
                if worker.is_alive()
            )
        finally:
            self._lock.release()
        progress_by_execution: dict[str, Mapping[str, object]] = {}
        if self._progress_lock.acquire(blocking=False):
            try:
                progress_by_execution = {
                    execution_id: dict(self._progress_snapshots.get(execution_id, {}))
                    for execution_id, _worker in workers
                }
            finally:
                self._progress_lock.release()
        return True, coordinator, tuple(
            {
                "execution_id": execution_id,
                "thread_name": worker.name,
                "thread_ident": worker.ident,
                "last_cycle_phase": progress_by_execution.get(
                    execution_id, {}
                ).get("cycle_phase"),
            }
            for execution_id, worker in workers
        )

    def _record_join_fact(self, *, outcome: str, reason_code: str | None = None) -> None:
        if not self._out_of_band_diagnostics.enabled:
            return
        try:
            available, coordinator, workers = self._shutdown_thread_facts()
            self._out_of_band_diagnostics.record_causal(
                "shutdown",
                "driver.join",
                outcome=outcome,
                reason_code=reason_code,
                thread_snapshot_available=available,
                coordinator_alive=(
                    None if not available
                    else coordinator is not None and coordinator.is_alive()
                ),
                coordinator_thread_name=(
                    None if coordinator is None else coordinator.name
                ),
                coordinator_thread_ident=(
                    None if coordinator is None else coordinator.ident
                ),
                live_workers=workers,
            )
        except Exception:
            return

    def _publish_progress(
        self,
        execution_id: str,
        state,
        view,
        *,
        stage: str,
        outcome: str,
        cycle_ordinal: int | None = None,
        cycle_phase: str,
        latest_controller_yield: str | None = None,
        blocked_head: str | None = None,
    ) -> None:
        if not self._out_of_band_diagnostics.enabled:
            return
        try:
            progress = _progress_snapshot(
                state,
                view,
                cycle_phase=cycle_phase,
                latest_controller_yield=latest_controller_yield,
                blocked_head=blocked_head,
            )
            if not self._progress_lock.acquire(blocking=False):
                return
            try:
                self._progress_snapshots[execution_id] = progress
            finally:
                self._progress_lock.release()
            self._out_of_band_diagnostics.record(
                execution_id,
                stage,
                outcome=outcome,
                cycle_ordinal=cycle_ordinal,
                controller_yield=latest_controller_yield,
                progress=progress,
            )
        except Exception:
            return

    def _mark_progress_phase(
        self,
        execution_id: str,
        *,
        stage: str,
        outcome: str,
        cycle_ordinal: int | None,
        cycle_phase: str,
        latest_controller_yield: str | None = None,
        blocked_head: str | None = None,
    ) -> None:
        if not self._out_of_band_diagnostics.enabled:
            return
        try:
            if not self._progress_lock.acquire(blocking=False):
                return
            try:
                progress = dict(self._progress_snapshots.get(execution_id, {}))
                progress["cycle_phase"] = cycle_phase
                if latest_controller_yield is not None:
                    progress["latest_controller_yield"] = latest_controller_yield
                if isinstance(blocked_head, str) and len(blocked_head) >= 16:
                    progress["blocked_head_sha256_prefix"] = blocked_head[:16]
                self._progress_snapshots[execution_id] = progress
            finally:
                self._progress_lock.release()
            self._out_of_band_diagnostics.record(
                execution_id,
                stage,
                outcome=outcome,
                cycle_ordinal=cycle_ordinal,
                controller_yield=latest_controller_yield,
                progress=progress,
            )
        except Exception:
            return

    def _refresh_child_progress(self, execution_id: str, view) -> None:
        if not self._out_of_band_diagnostics.enabled:
            return
        try:
            assignments = tuple(view.child_assignments)
            updates = {
                "child_result_count": len(view.child_results),
                "child_review_pending_count": sum(
                    item.parent_review is ParentReviewDisposition.PENDING
                    for item in assignments
                ),
                "child_reviewed_count": sum(
                    item.parent_review is not ParentReviewDisposition.PENDING
                    for item in assignments
                ),
                "child_reconciled_count": sum(
                    item.delivery_state is ChildDeliveryState.RECONCILED
                    for item in assignments
                ),
            }
            if not self._progress_lock.acquire(blocking=False):
                return
            try:
                progress = self._progress_snapshots.get(execution_id)
                if progress is None:
                    return
                updated = {**progress, **updates}
                self._progress_snapshots[execution_id] = updated
            finally:
                self._progress_lock.release()
            self._out_of_band_diagnostics.record(
                execution_id,
                "driver.child-review-state",
                outcome="observed",
                progress=updated,
            )
        except Exception:
            return

    def _record_timeline(
        self,
        execution_id: str,
        stage: str,
        *,
        caller: str = "main",
        outcome: str,
        attempt_ordinal: int | None = None,
        block_reason_code: str | None = None,
        critical: bool = False,
    ) -> None:
        self._timing_capture.record_timeline_event_for_execution(
            execution_id,
            stage,
            caller=caller,
            outcome=outcome,
            attempt_ordinal=attempt_ordinal,
            block_reason_code=block_reason_code,
            critical=critical,
        )

    def _record_scheduler_closing_state(
        self,
        execution_id: str,
        *,
        reason_code: str,
        view=None,
    ) -> None:
        """Publish one causal fact when a closing Task's scheduler state changes."""

        if not self._out_of_band_diagnostics.enabled:
            return
        head_sequence = None if view is None else view.head_sequence
        head = None if view is None else view.head_transaction_sha256
        state = (reason_code, head_sequence, head)
        with self._lock:
            if self._scheduler_closing_diagnostic_states.get(execution_id) == state:
                return
            self._scheduler_closing_diagnostic_states[execution_id] = state
            coordinator = self._coordinator
            workers = tuple(
                {
                    "execution_id": worker_execution_id,
                    "thread_name": worker.name,
                    "thread_ident": worker.ident,
                }
                for worker_execution_id, worker in self._workers.items()
                if worker.is_alive()
            )
        try:
            self._out_of_band_diagnostics.record_causal(
                "cancel_close",
                "scheduler.closing",
                outcome="observed",
                execution_id=execution_id,
                reason_code=reason_code,
                head_sequence=head_sequence,
                head_transaction_sha256=head,
                head_basis="current" if view is not None else "unknown",
                thread_snapshot_available=True,
                coordinator_alive=(
                    coordinator is not None and coordinator.is_alive()
                ),
                coordinator_thread_name=(
                    None if coordinator is None else coordinator.name
                ),
                coordinator_thread_ident=(
                    None if coordinator is None else coordinator.ident
                ),
                live_workers=workers,
            )
        except Exception:
            return

    def _persist_timing_transition(
        self,
        execution_id: str,
        stage: str,
        outcome: str,
        attempt_ordinal: int | None,
    ) -> None:
        try:
            self._out_of_band_diagnostics.record(
                execution_id,
                stage,
                outcome=outcome,
                cycle_ordinal=attempt_ordinal,
            )
        except Exception:
            return

    def _retention_now_local(self) -> datetime:
        wall_clock_ms = self._kernel.composition.lease_manager._wall_clock()
        return datetime.fromtimestamp(
            wall_clock_ms / 1_000,
            tz=timezone.utc,
        ).astimezone()

    def _run_retention_check_if_due(self, *, force: bool = False) -> tuple[str, ...]:
        try:
            now_local = self._retention_now_local()
            local_date = now_local.date()
            with self._lock:
                if self._last_retention_check_local_date == local_date:
                    return ()
                if not force and now_local.weekday() != 6:
                    return ()
                self._last_retention_check_local_date = local_date
            return self._kernel.final_store.prune_previous_weeks(
                task_store=self._kernel.task_store,
                now_local=now_local,
                admission_controller=self._kernel.composition.admission,
                scheduler=self._kernel.scheduler,
                lease_manager=self._kernel.composition.lease_manager,
            )
        except Exception as error:
            logging.getLogger(__name__).error(
                "workbench.retention.check_failed error_type=%s",
                type(error).__name__,
            )
            return ()

    def close_previous_tasks_once(self, execution_ids: tuple[str, ...]) -> None:
        """Best-effort accounting closure for already-retired startup tasks.

        The durable stop and scheduler retirement precede handoff. A remaining
        liability is retained for audit, never retried by the business driver.
        """
        for execution_id in execution_ids:
            try:
                if not self._kernel.task_store.has_live_task(execution_id):
                    continue
                view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
                if view.task_execution.lifecycle_state not in {
                    TaskLifecycleState.CANCELLING,
                    TaskLifecycleState.FINALIZING,
                }:
                    raise TaskRuntimeDriverConflict(
                        "startup cleanup requires a durable business stop"
                    )
                result = self._durably_close_worker_failure(execution_id)
                if not isinstance(result, FinalLedgerRecord):
                    raise TaskRuntimeDriverConflict(
                        "restart-aborted task retains unresolved accounting obligations"
                    )
            except Exception as error:
                with self._lock:
                    self._failures[execution_id] = error
                self._worker_failure_diagnostics.record(
                    execution_id=execution_id,
                    stage=WORKER_FAILURE_CLOSURE_STAGE,
                    error=error,
                )
                _log_worker_failure(execution_id, error)

            finally:
                self._kernel.task_store._invalidate_live_task_all_state(execution_id)

    def start(self, *, recovery_execution_ids: tuple[str, ...]) -> None:
        """Start the kernel-owned scheduler consumer after startup recovery."""

        with self._lock:
            coordinator = self._coordinator
            if coordinator is not None and coordinator.is_alive():
                return
            if self._stop_requested.is_set():
                raise TaskRuntimeDriverConflict("Task runtime driver is stopped")
            self._recover_waiting_consultations(recovery_execution_ids)
            self._run_retention_check_if_due(force=True)
            coordinator = threading.Thread(
                target=self._run_scheduler,
                name="yichen-workbench-v2-task-driver",
                daemon=True,
            )
            self._coordinator = coordinator
            coordinator.start()

    def _expire_waiting_consultation(
        self,
        *,
        consultation: ConsultationController,
        execution_id: str,
        request: ConsultationRequest,
    ) -> None:
        try:
            consultation.expire_due(
                execution_id,
                request_id=request.request_id,
                generation=request.generation_fence,
                command_id=(
                    "driver-consultation-expire-"
                    + canonical_sha256(
                        {
                            "execution_id": execution_id,
                            "request_id": request.request_id,
                            "generation": request.generation_fence,
                        }
                    )[:48]
                ),
            )
        except LifecycleConflictError:
            current = self._kernel.composition.lifecycle.read_lifecycle_view(
                execution_id
            )
            if (
                current.task_execution.lifecycle_state
                is TaskLifecycleState.WAITING_FOR_BEICHEN
                and current.open_consultation == request
            ):
                raise

    def _track_waiting_consultation(self, request: ConsultationRequest) -> None:
        with self._lock:
            self._waiting_consultations[request.task_execution_id] = request

    def _untrack_waiting_consultation(self, request: ConsultationRequest) -> None:
        with self._lock:
            if self._waiting_consultations.get(request.task_execution_id) == request:
                self._waiting_consultations.pop(request.task_execution_id, None)

    def _reconcile_waiting_consultation(
        self,
        *,
        execution_id: str,
        request: ConsultationRequest,
    ) -> None:
        kernel = self._kernel
        lifecycle = kernel.composition.lifecycle
        view = lifecycle.read_lifecycle_view(execution_id)
        if (
            view.task_execution.lifecycle_state
            is not TaskLifecycleState.WAITING_FOR_BEICHEN
            or view.open_consultation != request
        ):
            self._untrack_waiting_consultation(request)
            return
        _planning, _controller, consultation = self._controller(execution_id)
        observed = kernel.composition.lease_manager.observed_wall_clock_high_water(
            execution_id
        )
        if observed >= request.deadline_policy.reply_deadline_unix_ms:
            self._expire_waiting_consultation(
                consultation=consultation,
                execution_id=execution_id,
                request=request,
            )
            self._untrack_waiting_consultation(request)
            return
        try:
            consultation.dispatch_pending(
                execution_id,
                request_id=request.request_id,
            )
        except (B05ConflictError, EffectStartConflictError):
            current = lifecycle.read_lifecycle_view(execution_id)
            if (
                current.task_execution.lifecycle_state
                is not TaskLifecycleState.WAITING_FOR_BEICHEN
                or current.open_consultation != request
            ):
                self._untrack_waiting_consultation(request)
                return
            observed = kernel.composition.lease_manager.observed_wall_clock_high_water(
                execution_id
            )
            if observed < request.deadline_policy.reply_deadline_unix_ms:
                raise
            self._expire_waiting_consultation(
                consultation=consultation,
                execution_id=execution_id,
                request=request,
            )
            self._untrack_waiting_consultation(request)

    def _recover_waiting_consultations(
        self,
        execution_ids: tuple[str, ...],
    ) -> None:
        """Seed the runtime index from durable facts before concurrent work starts."""

        kernel = self._kernel
        lifecycle = kernel.composition.lifecycle
        for execution_id in execution_ids:
            try:
                if (
                    kernel.final_store.load_record(execution_id) is not None
                    or not kernel.task_store.has_live_task(execution_id)
                ):
                    continue
                view = lifecycle.read_lifecycle_view(execution_id)
                if (
                    view.task_execution.lifecycle_state
                    is not TaskLifecycleState.WAITING_FOR_BEICHEN
                ):
                    continue
                request = view.open_consultation
                if request is None:
                    raise TaskRuntimeDriverConflict(
                        "waiting consultation lacks its durable request"
                    )
                self._track_waiting_consultation(request)
                self._reconcile_waiting_consultation(
                    execution_id=execution_id,
                    request=request,
                )
            except LedgerSealedError as error:
                if kernel.final_store.load_record(execution_id) is not None:
                    continue
                with self._lock:
                    self._failures[execution_id] = error
                self._stop_requested.set()
                raise
            except Exception as error:
                with self._lock:
                    self._failures[execution_id] = error
                self._stop_requested.set()
                raise

    def _reconcile_tracked_waiting_consultations(self) -> None:
        """Advance only runtime-owned wake hints; durable lifecycle remains canonical."""

        with self._lock:
            tracked = tuple(self._waiting_consultations.items())
        for execution_id, request in tracked:
            try:
                if (
                    self._kernel.final_store.load_record(execution_id) is not None
                    or not self._kernel.task_store.has_live_task(execution_id)
                ):
                    self._untrack_waiting_consultation(request)
                    continue
                self._reconcile_waiting_consultation(
                    execution_id=execution_id,
                    request=request,
                )
            except LedgerSealedError as error:
                if self._kernel.final_store.load_record(execution_id) is not None:
                    self._untrack_waiting_consultation(request)
                    continue
                with self._lock:
                    self._failures[execution_id] = error
                self._stop_requested.set()
                raise
            except Exception as error:
                with self._lock:
                    self._failures[execution_id] = error
                self._stop_requested.set()
                raise

    def _reconcile_tracked_detached_children(self) -> None:
        """Advance detached Child journals once per scheduler pass, never Main."""

        with self._lock:
            tracked = tuple(self._detached_child_groups.values())
        for final in tracked:
            try:
                if self._settle_detached_children(final):
                    with self._lock:
                        current = self._detached_child_groups.get(
                            final.task_execution_id
                        )
                        if current == final:
                            self._detached_child_groups.pop(
                                final.task_execution_id, None
                            )
            except Exception as error:
                with self._lock:
                    first_failure = final.task_execution_id not in self._failures
                    self._failures.setdefault(final.task_execution_id, error)
                if first_failure:
                    _log_worker_failure(final.task_execution_id, error)

    def request_stop(self) -> None:
        self.record_shutdown_stage("driver.request-stop", outcome="started")
        self._stop_requested.set()
        self._timing_capture.stop()
        if self._out_of_band_diagnostics.enabled:
            retained = self._timing_capture.current_snapshot()
            if retained is not None:
                execution_id, snapshot = retained
                self._out_of_band_diagnostics.record_stop_timing_snapshot(
                    execution_id,
                    snapshot,
                )
        self.record_shutdown_stage("driver.request-stop", outcome="completed")

    def join(self, *, timeout_seconds: float = 5.0) -> None:
        if timeout_seconds < 0:
            raise ValueError("driver join timeout cannot be negative")
        deadline = time.monotonic() + timeout_seconds
        self._record_join_fact(outcome="started")
        with self._lock:
            coordinator = self._coordinator
        if coordinator is not None:
            coordinator.join(timeout=max(0.0, deadline - time.monotonic()))
            if coordinator.is_alive():
                self._record_join_fact(
                    outcome="failed",
                    reason_code="coordinator_not_stopped",
                )
                raise TaskRuntimeDriverConflict(
                    "Task runtime driver coordinator termination is incomplete"
                )
            with self._lock:
                if self._coordinator is coordinator:
                    self._coordinator = None
        # Once the coordinator is terminated and stop is set, no canonical
        # path can launch another worker. Snapshot workers only after that
        # boundary so a stop cannot miss a just-published worker thread.
        with self._lock:
            workers = tuple(self._workers.items())
        for _execution_id, worker in workers:
            worker.join(timeout=max(0.0, deadline - time.monotonic()))
        with self._lock:
            live_workers = tuple(
                (execution_id, worker)
                for execution_id, worker in self._workers.items()
                if worker.is_alive()
            )
            for execution_id, worker in tuple(self._workers.items()):
                if not worker.is_alive() and self._workers.get(execution_id) is worker:
                    self._workers.pop(execution_id, None)
        if live_workers:
            self._record_join_fact(
                outcome="failed",
                reason_code="worker_not_stopped",
            )
            raise TaskRuntimeDriverConflict(
                "Task runtime driver worker termination is incomplete"
            )
        self._record_join_fact(outcome="completed")
        self._out_of_band_diagnostics.close()

    def _worker_is_current(self, execution_id: str) -> bool:
        worker = self._workers.get(execution_id)
        return worker is not None and worker.is_alive()

    def _launch_worker(
        self,
        execution_id: str,
        fence: LeaseFence | None,
        *,
        scheduler_closing: bool = False,
    ) -> bool:
        with self._lock:
            if self._stop_requested.is_set():
                if scheduler_closing:
                    self._record_scheduler_closing_state(
                        execution_id,
                        reason_code="driver-stopping",
                    )
                self._record_timeline(
                    execution_id,
                    "driver.worker-launch",
                    outcome="suppressed",
                    block_reason_code="driver-stopping",
                )
                return False
            if self._worker_is_current(execution_id):
                if scheduler_closing:
                    self._record_scheduler_closing_state(
                        execution_id,
                        reason_code="worker-current",
                    )
                self._record_timeline(
                    execution_id,
                    "driver.worker-launch",
                    outcome="suppressed",
                    block_reason_code="worker-current",
                )
                return False
            view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            blocked_head = self._blocked_heads.get(execution_id)
            if blocked_head == view.head_transaction_sha256:
                current_fence = self._fence_from_view(view)
                if (
                    current_fence is None
                    or self._now(execution_id, view)
                    < current_fence.lease_deadline_unix_ms
                ):
                    if scheduler_closing:
                        self._record_scheduler_closing_state(
                            execution_id,
                            reason_code="blocked-head",
                            view=view,
                        )
                    self._record_timeline(
                        execution_id,
                        "driver.worker-launch",
                        outcome="suppressed",
                        block_reason_code="blocked-head",
                    )
                    return False
            self._blocked_heads.pop(execution_id, None)
            worker = threading.Thread(
                target=self._run_execution,
                args=(execution_id, fence),
                name=f"yichen-workbench-v2-task-{execution_id[-24:]}",
                daemon=True,
            )
            self._workers[execution_id] = worker
            worker.start()
            if scheduler_closing:
                self._record_scheduler_closing_state(
                    execution_id,
                    reason_code="worker-started",
                    view=view,
                )
            self._record_timeline(
                execution_id,
                "driver.worker-launch",
                outcome="started",
                critical=True,
            )
            return True

    def _active_driver_fence(self, execution_id: str) -> LeaseFence | None:
        try:
            return self._fence_from_view(
                self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            )
        except Exception:
            return None

    def _recover_worker_lease(
        self, execution_id: str, fence: LeaseFence | None
    ) -> LeaseFence | None:
        # Only a successor worker may take over. The scheduler retains the
        # previous Thread until it has actually exited, not merely yielded.
        with self._lock:
            worker = self._workers.get(execution_id)
            if (
                worker is not None
                and worker is not threading.current_thread()
                and worker.is_alive()
            ):
                raise TaskRuntimeDriverConflict("a previous Task worker is still alive")
        lifecycle = self._kernel.composition.lifecycle
        view = lifecycle.read_lifecycle_view(execution_id)
        current = self._fence_from_view(view)
        if current is None:
            return fence
        if fence is not None and not _same_lease_identity(fence, current):
            raise TaskRuntimeDriverConflict("successor worker has a foreign lease identity")
        if self._now(execution_id, view) < current.lease_deadline_unix_ms:
            return current
        return self._kernel.composition.lease_manager.takeover_expired(
            execution_id,
            lease_owner_ref=self._OWNER_REF,
        )

    @staticmethod
    def _child_assignment_id(
        execution_id: str,
        progress: ProgressCommittedEventData,
        candidate_ref: str,
    ) -> str:
        return "child-assignment-" + canonical_sha256(
            [
                execution_id,
                progress.continuation.proposal_id,
                candidate_ref,
            ]
        )[:48]

    def _approved_child_specs(
        self,
        execution_id: str,
        *,
        current_plan_only: bool,
    ):
        state = self._kernel.composition.b05_codec.read_fold(
            self._kernel.composition.lifecycle,
            execution_id,
        )
        current_plan_id = latest_plan_revision(state).plan_revision_id
        progress_events = tuple(
            decoded.body for decoded in state.decoded_events
            if isinstance(decoded.body, ProgressCommittedEventData)
        )
        latest_progress = progress_events[-1] if progress_events else None
        specs = []
        seen: dict[str, object] = {}
        for progress in progress_events:
            if current_plan_only and (
                progress is not latest_progress
                or progress.new_plan_revision_id != current_plan_id
            ):
                continue
            for allocation in progress.continuation.child_allocations:
                assignment_id = self._child_assignment_id(
                    execution_id,
                    progress,
                    allocation.candidate_ref,
                )
                prior = seen.get(assignment_id)
                spec = (assignment_id, progress, allocation)
                if prior is not None and prior != spec:
                    raise TaskRuntimeDriverConflict(
                        "durable Child allocation maps to an ambiguous assignment"
                    )
                seen[assignment_id] = spec
                specs.append(spec)
        return tuple(specs)

    def _child_spawn_request(
        self,
        execution_id: str,
        assignment_id: str,
        progress: ProgressCommittedEventData,
        allocation,
    ) -> ChildSpawnRequest:
        port = self._kernel._child_scheduler_port
        if port is None:
            raise TaskRuntimeDriverConflict("B08 Child scheduler is not composed")
        return ChildSpawnRequest(
            assignment_id=assignment_id,
            task_execution_id=execution_id,
            proposed_by=progress.continuation.proposed_by,
            allocation=allocation,
            capability_subset=allocation.capability_subset,
            input_artifacts=progress.continuation.new_evidence,
            proposed_at_unix_ms=progress.continuation.submitted_at_unix_ms,
        )

    def _live_child_requests(self, execution_id: str):
        """Return durable Child work that still requires physical execution."""

        state = self._kernel.composition.b05_codec.read_fold(
            self._kernel.composition.lifecycle,
            execution_id,
        )
        require_autonomous_loop_plan(latest_plan_revision(state))
        view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        assignments = {
            item.assignment_id: item for item in view.child_assignments
        }
        requests = {}
        candidate_refs = {}
        for assignment_id, progress, allocation in self._approved_child_specs(
            execution_id,
            current_plan_only=False,
        ):
            assignment = assignments.get(assignment_id)
            if assignment is not None:
                if assignment.child_result_record_id is not None:
                    continue
            requests[assignment_id] = self._child_spawn_request(
                execution_id,
                assignment_id,
                progress,
                allocation,
            )
            candidate_refs[assignment_id] = allocation.candidate_ref
        return requests, candidate_refs

    def _main_can_progress_around_children(
        self,
        execution_id: str,
        *,
        candidate_refs: Mapping[str, str],
    ) -> bool:
        state = self._kernel.composition.b05_codec.read_fold(
            self._kernel.composition.lifecycle,
            execution_id,
        )
        require_autonomous_loop_plan(latest_plan_revision(state))
        return True

    @timed("driver.activate-plan-item")
    def _activate_independent_main_item(
        self,
        execution_id: str,
        *,
        planning: PlanningController,
        lease_fence: LeaseFence,
    ) -> LeaseFence:
        requests, candidate_refs = self._live_child_requests(execution_id)
        if not requests:
            return lease_fence
        state = self._kernel.composition.b05_codec.read_fold(
            self._kernel.composition.lifecycle,
            execution_id,
        )
        plan = latest_plan_revision(state)
        if any(item.state is PlanItemState.ACTIVE for item in plan.items):
            return lease_fence
        delegated = frozenset(candidate_refs.values())
        independent = tuple(
            item_id
            for item_id in eligible_plan_item_ids(plan)
            if item_id not in delegated
        )
        if not independent:
            return lease_fence
        view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        planning.activate_plan_item(
            execution_id,
            plan_item_ref=independent[0],
            lease_fence=lease_fence.model_copy(
                update={"ledger_sequence": view.head_sequence}
            ),
            lease_owner_ref=self._OWNER_REF,
            command_id=(
                "driver-activate-independent-"
                + canonical_sha256(
                    [
                        execution_id,
                        plan.plan_revision_id,
                        independent[0],
                        view.head_transaction_sha256,
                    ]
                )[:48]
            ),
            occurred_at_unix_ms=self._now(execution_id, view),
        )
        refreshed = self._kernel.composition.lifecycle.read_lifecycle_view(
            execution_id
        )
        successor = self._fence_from_view(refreshed)
        if successor is None or not _same_lease_identity(lease_fence, successor):
            raise TaskRuntimeDriverConflict(
                "independent Main activation changed its lease identity"
            )
        return successor

    def _deliver_child_completions(self, execution_id: str, ordinal: int) -> None:
        self._record_timeline(
            execution_id, "driver.child-maintenance.deliver-begin",
            outcome="started", attempt_ordinal=ordinal,
        )
        try:
            with timing_span("driver.child-maintenance.deliver"):
                self._kernel._child_scheduler_port._deliver_owned_children(execution_id)
        except BaseException:
            self._record_timeline(
                execution_id, "driver.child-maintenance.deliver-end",
                outcome="failed", attempt_ordinal=ordinal,
            )
            raise
        self._record_timeline(
            execution_id, "driver.child-maintenance.deliver-end",
            outcome="completed", attempt_ordinal=ordinal,
        )

    @timed("driver.child-advance")
    def _advance_approved_children(self, execution_id: str) -> bool:
        """Advance Child work, waiting only when Main has no independent work."""

        from .delegation import (
            ChildCapacityError,
            ChildDelegationDisabledError,
            ChildSpawnTerminatedError,
        )

        port = self._kernel._child_scheduler_port
        if port is None:
            raise TaskRuntimeDriverConflict("B08 Child scheduler is not composed")
        maintenance_ordinal = 0
        while not self._stop_requested.is_set():
            maintenance_ordinal += 1
            _main_session_checkpoint(execution_id)
            self._record_timeline(
                execution_id, "driver.child-maintenance.live-begin",
                outcome="started", attempt_ordinal=maintenance_ordinal,
            )
            try:
                with timing_span("driver.child-maintenance.live"):
                    delivery_needed = port._maintain_owned_children(execution_id)
            except BaseException:
                self._record_timeline(
                    execution_id, "driver.child-maintenance.live-end",
                    outcome="failed", attempt_ordinal=maintenance_ordinal,
                )
                raise
            self._record_timeline(
                execution_id, "driver.child-maintenance.live-end",
                outcome="completed", attempt_ordinal=maintenance_ordinal,
            )
            requests, candidate_refs = self._live_child_requests(execution_id)
            if not requests:
                if delivery_needed:
                    self._deliver_child_completions(execution_id, maintenance_ordinal)
                return True
            view = self._kernel.composition.lifecycle.read_lifecycle_view(
                execution_id
            )
            assignments = {
                item.assignment_id: item for item in view.child_assignments
            }
            missing = tuple(
                request
                for assignment_id, request in requests.items()
                if assignment_id not in assignments
            )
            if missing:
                try:
                    for request in missing:
                        try:
                            with timing_span("driver.child-spawn"):
                                spawned = port._spawn_from_approved_b05(request)
                            delivery_needed = delivery_needed or (
                                spawned.delivery_state is ChildDeliveryState.COMMITTED
                            )
                        except ChildCapacityError:
                            break
                except (
                    ChildDelegationDisabledError,
                    ChildSpawnTerminatedError,
                ) as error:
                    current = self._kernel.composition.lifecycle.read_lifecycle_view(
                        execution_id
                    )
                    if (
                        current.task_execution.lifecycle_state
                        is TaskLifecycleState.ACTIVE
                    ):
                        self._kernel.composition.lifecycle.request_cancel(
                            execution_id,
                            command_id=(
                                "driver-child-acquisition-disabled-"
                                + canonical_sha256(
                                    [
                                        execution_id,
                                        *(request.assignment_id for request in missing),
                                    ]
                                )[:48]
                            ),
                            reason=(
                                "A durable Child allocation could not acquire its "
                                "next slot because delegation was disabled."
                                if isinstance(error, ChildDelegationDisabledError)
                                else "A durable Child allocation is bound to a "
                                "terminal pre-assignment spawn saga."
                            ),
                            requested_by=self._OWNER_REF,
                            occurred_at_unix_ms=self._now(execution_id, current),
                        )
                    return True
            if delivery_needed:
                self._deliver_child_completions(execution_id, maintenance_ordinal)
            scheduler_snapshot = self._kernel.scheduler.snapshot()
            requests, candidate_refs = self._live_child_requests(execution_id)
            if not requests:
                return True
            if self._main_can_progress_around_children(
                execution_id,
                candidate_refs=candidate_refs,
            ):
                return True
            record_timeline_event(
                "driver.child-wait-begin",
                caller="main",
                outcome="started",
                block_reason_code="children-pending",
            )
            try:
                revision = self._kernel.scheduler.wait_for_change(
                    after_revision=scheduler_snapshot.revision,
                    timeout_seconds=1.0,
                )
            except Exception:
                record_timeline_event(
                    "driver.child-wait-end",
                    caller="main",
                    outcome="failed",
                    block_reason_code="scheduler-wait-error",
                    critical=True,
                )
                raise
            record_timeline_event(
                "driver.child-wait-end",
                caller="main",
                outcome=(
                    "notified"
                    if revision > scheduler_snapshot.revision
                    else "timeout"
                ),
            )
        return False

    def _apply_child_reviews(
        self,
        execution_id: str,
        *,
        after_sequence: int,
        lease_fence: LeaseFence,
        observed_view=None,
        cycle_ordinal: int | None = None,
        controller_yield: str | None = None,
    ) -> LeaseFence:
        state = self._kernel.composition.b05_codec.read_fold(
            self._kernel.composition.lifecycle,
            execution_id,
        )
        if observed_view is not None:
            self._publish_progress(
                execution_id,
                state,
                observed_view,
                stage="driver.controller-cycle-end",
                outcome=controller_yield or "observed",
                cycle_ordinal=cycle_ordinal,
                cycle_phase="controller-yielded",
                latest_controller_yield=controller_yield,
                blocked_head=observed_view.head_transaction_sha256,
            )
        progress_items = tuple(
            item
            for item in state.decoded_events
            if item.record.transaction_sequence > after_sequence
            and isinstance(item.body, ProgressCommittedEventData)
        )
        if not progress_items:
            return lease_fence
        if len(progress_items) != 1:
            raise TaskRuntimeDriverConflict(
                "one controller turn committed multiple Child review progress events"
            )
        progress = progress_items[0].body
        require_autonomous_loop_plan(latest_plan_revision(state))
        specs = self._approved_child_specs(
            execution_id,
            current_plan_only=False,
        )
        expected = {
            assignment_id
            for assignment_id, _approved, allocation in specs
            if allocation.candidate_ref
        }
        reviews = progress.proposal.child_result_reviews
        if not expected:
            if reviews:
                raise TaskRuntimeDriverConflict(
                    "Child result review was proposed outside its delegated PlanItem"
                )
            return lease_fence

        view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        assignments = {
            item.assignment_id: item for item in view.child_assignments
        }
        results = {item.assignment_id: item for item in view.child_results}
        reviewed_ids = {item.assignment_id for item in reviews}
        if len(reviewed_ids) != len(reviews) or not reviewed_ids <= expected:
            raise TaskRuntimeDriverConflict(
                "Child result review is outside the approved assignment set"
            )
        port = self._kernel._child_scheduler_port
        if port is None:
            raise TaskRuntimeDriverConflict("B08 Child scheduler is not composed")
        fence = lease_fence
        for review in reviews:
            assignment = assignments.get(review.assignment_id)
            result = results.get(review.assignment_id)
            if (
                assignment is None
                or result is None
                or assignment.child_result_record_id != review.child_result_record_id
                or result.child_result_record_id != review.child_result_record_id
                or canonical_sha256(result) != review.child_result_sha256
            ):
                raise TaskRuntimeDriverConflict(
                    "Child result review differs from the durable result"
                )
            if assignment.delivery_state is ChildDeliveryState.RECONCILED:
                if assignment.parent_review is not review.disposition:
                    raise TaskRuntimeDriverConflict(
                        "Child result already has another review"
                    )
                continue
            port._consume_owned_child(
                execution_id=execution_id,
                assignment_id=review.assignment_id,
                child_result_record_id=review.child_result_record_id,
                child_result_sha256=review.child_result_sha256,
                review=review.disposition,
                lease_fence=fence,
            )
            current = self._kernel.composition.lifecycle.read_lifecycle_view(
                execution_id
            )
            fence = fence.model_copy(update={"ledger_sequence": current.head_sequence})
        return fence

    def _run_scheduler(self) -> None:
        scheduler = self._kernel.scheduler
        while not self._stop_requested.is_set():
            self._run_retention_check_if_due()
            with self._lock:
                for execution_id, worker in tuple(self._workers.items()):
                    if not worker.is_alive():
                        self._workers.pop(execution_id, None)
            self._reconcile_tracked_waiting_consultations()
            self._reconcile_tracked_detached_children()
            snapshot = scheduler.snapshot()
            dispatched = False
            closing = set(snapshot.closing_execution_ids)
            with self._lock:
                for execution_id in tuple(
                    self._scheduler_closing_diagnostic_states
                ):
                    if execution_id not in closing:
                        self._scheduler_closing_diagnostic_states.pop(
                            execution_id, None
                        )
            for execution_id in snapshot.closing_execution_ids:
                if self._worker_is_current(execution_id):
                    self._record_scheduler_closing_state(
                        execution_id,
                        reason_code="worker-current",
                    )
                    continue
                self._record_scheduler_closing_state(
                    execution_id,
                    reason_code="launch-needed",
                )
                self._launch_worker(
                    execution_id,
                    self._active_driver_fence(execution_id),
                    scheduler_closing=True,
                )
            for execution_id in snapshot.active_execution_ids:
                if execution_id in closing or self._worker_is_current(execution_id):
                    continue
                fence = self._active_driver_fence(execution_id)
                if fence is not None:
                    self._launch_worker(execution_id, fence)
            while (
                snapshot.queued_execution_ids
                and not self._stop_requested.is_set()
            ):
                fence = scheduler.dispatch_next(
                    self._kernel.composition.lease_manager,
                    lease_owner_ref=self._OWNER_REF,
                )
                if fence is None:
                    break
                dispatched = True
                self._launch_worker(fence.task_execution_id, fence)
            if dispatched:
                continue
            scheduler.wait_for_change(
                after_revision=snapshot.revision,
                timeout_seconds=1.0,
            )

    def _run_execution(
        self,
        execution_id: str,
        fence: LeaseFence | None,
    ) -> None:
        self._out_of_band_diagnostics.record(
            execution_id,
            "driver.worker-start",
            outcome="started",
        )
        with self._timing_capture.task_scope(execution_id) as capturing:
            record_timeline_event(
                "driver.worker-start",
                caller="main",
                outcome="started",
                critical=True,
            )
            try:
                with timing_span("driver.worker"):
                    self._run_execution_captured(execution_id, fence)
            except BaseException:
                self._out_of_band_diagnostics.record(
                    execution_id,
                    "driver.worker-failure",
                    outcome="failed",
                )
                record_timeline_event(
                    "driver.worker-exit",
                    caller="main",
                    outcome="failed",
                    critical=True,
                )
                raise
            else:
                self._out_of_band_diagnostics.record(
                    execution_id,
                    "driver.worker-yield",
                    outcome="yielded",
                )
                record_timeline_event(
                    "driver.worker-exit",
                    caller="main",
                    outcome="yielded",
                )
        if capturing:
            try:
                terminal = self._kernel.final_store.load_record(execution_id) is not None
            except Exception:
                terminal = False
            if terminal:
                self._out_of_band_diagnostics.record(
                    execution_id,
                    "driver.worker-terminal",
                    outcome="completed",
                )
                self._record_timeline(
                    execution_id,
                    "driver.worker-terminal-observed",
                    outcome="completed",
                    critical=True,
                )
                self._timing_capture.complete(execution_id)

    def _run_execution_captured(
        self,
        execution_id: str,
        fence: LeaseFence | None,
    ) -> None:
        blocked_head: str | None = None
        try:
            if self._stop_requested.is_set():
                return
            fence = self._recover_worker_lease(execution_id, fence)
            with self._lock:
                previous_failure = self._failures.get(execution_id)
            if previous_failure is not None:
                terminalized = self._durably_close_worker_failure(
                    execution_id, lease_fence=fence
                )
                if isinstance(terminalized, FinalLedgerRecord):
                    self._settle_detached_children(terminalized)
                    return
            while not self._stop_requested.is_set():
                before_head = (
                    self._kernel.composition.lifecycle.read_lifecycle_view(
                        execution_id
                    ).head_transaction_sha256
                )
                result = self.drive(execution_id, lease_fence=fence)
                if isinstance(result, FinalLedgerRecord):
                    self._settle_detached_children(result)
                    break
                if self._stop_requested.is_set():
                    break
                view = self._kernel.composition.lifecycle.read_lifecycle_view(
                    execution_id
                )
                blocked_head = view.head_transaction_sha256
                if (
                    result.kind is not ControllerYieldKind.CONTINUE
                    or view.head_transaction_sha256 == before_head
                ):
                    break
                next_fence = self._fence_from_view(view)
                if next_fence is None:
                    break
                fence = next_fence
        except Exception as error:
            try:
                terminal_transition_won = (
                    self._terminal_transition_supersedes_worker_failure(
                        execution_id
                    )
                )
            except Exception:
                terminal_transition_won = False
            if not terminal_transition_won:
                with self._lock:
                    self._failures.setdefault(execution_id, error)
                _log_worker_failure(execution_id, error)
                self._worker_failure_diagnostics.record(
                    execution_id=execution_id, stage=WORKER_FAILURE_PRIMARY_STAGE, error=error,
                )
            try:
                terminalized = self._durably_close_worker_failure(
                    execution_id, lease_fence=fence
                )
            except Exception as closure_error:
                terminalized = None
                self._worker_failure_diagnostics.record(
                    execution_id=execution_id,
                    stage=WORKER_FAILURE_CLOSURE_STAGE,
                    error=closure_error,
                )
                if terminal_transition_won:
                    # The stale worker mutation did not own the Task outcome,
                    # but an inability to finish the already-durable terminal
                    # transition is a separate runtime failure.
                    with self._lock:
                        self._failures.setdefault(execution_id, closure_error)
                    _log_worker_failure(execution_id, closure_error)
            if not isinstance(terminalized, FinalLedgerRecord):
                try:
                    blocked_head = self._kernel.composition.lifecycle.read_lifecycle_view(
                        execution_id
                    ).head_transaction_sha256
                except Exception:
                    blocked_head = None
        finally:
            with self._lock:
                if blocked_head is not None:
                    self._blocked_heads[execution_id] = blocked_head

    def _settle_detached_children(self, final: FinalLedgerRecord) -> bool:
        """Run one finite Child observer pass after immutable Main terminality."""

        if not final.unclosed_child_assignment_ids:
            return True
        controller = getattr(self._kernel._child_runtime_binding, "_controller", None)
        if controller is None:
            raise TaskRuntimeDriverConflict(
                "post-final Child obligations lack their canonical controller"
            )
        for assignment_id in final.unclosed_child_assignment_ids:
            _result, closure = self._kernel.final_store.post_final_child_status(
                final.task_execution_id,
                assignment_id,
            )
            if closure is not None:
                continue
            controller.reconcile_post_final_child(
                execution_id=final.task_execution_id,
                assignment_id=assignment_id,
            )
        if self._kernel.final_store.all_post_final_children_settled(final):
            controller.finish_post_final_cleanup(final.task_execution_id)
            return True
        with self._lock:
            existing = self._detached_child_groups.get(final.task_execution_id)
            if existing is not None and existing != final:
                raise TaskRuntimeDriverConflict(
                    "detached Child observer changed its immutable FinalLedger"
                )
            self._detached_child_groups[final.task_execution_id] = final
        return False

    def _terminal_transition_supersedes_worker_failure(
        self, execution_id: str
    ) -> bool:
        """Let an already-durable cancel/final outcome win a stale worker race."""

        kernel = self._kernel
        if kernel.final_store.load_record(execution_id) is not None:
            return True
        with kernel.task_store.read_scope(execution_id):
            if not kernel.task_store.has_live_task(execution_id):
                # Losing live authority without FinalLedger is corruption, not
                # a terminal transition that may hide the worker failure.
                return False
            state = kernel.composition.lifecycle.read_lifecycle_view(
                execution_id
            ).task_execution.lifecycle_state
            return state in {
                TaskLifecycleState.CANCELLING,
                TaskLifecycleState.FINALIZING,
            }

    def _durably_close_worker_failure(
        self, execution_id: str, *, lease_fence: LeaseFence | None = None
    ) -> ControllerYield | FinalLedgerRecord | None:
        kernel = self._kernel
        durable = kernel.final_store.load_record(execution_id)
        if durable is not None:
            return self._finalize_task(execution_id)
        with kernel.task_store.read_scope(execution_id):
            if not kernel.task_store.has_live_task(execution_id):
                return None
            lifecycle = kernel.composition.lifecycle
            view = lifecycle.read_lifecycle_view(execution_id)
            if view.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING:
                return self._finalize_task(execution_id)
            if lease_fence is not None:
                current_fence = self._fence_from_view(view)
                if current_fence is None or not _same_lease_identity(
                    lease_fence, current_fence
                ):
                    raise TaskRuntimeDriverConflict(
                        "failed worker no longer owns this Task session"
                    )
                kernel.composition.lease_manager.validate_write_fence(
                    execution_id,
                    expected_ledger_sequence=current_fence.ledger_sequence,
                    generation=current_fence.generation,
                    lease_id=current_fence.lease_id,
                    lease_owner_ref=current_fence.lease_owner_ref,
                    observed_wall_clock_unix_ms=self._now(execution_id, view),
                )
            if view.task_execution.lifecycle_state is not TaskLifecycleState.CANCELLING:
                with self._lock:
                    worker_failure = self._failures.get(execution_id)
                if isinstance(worker_failure, ContextCompactionProviderError):
                    reason = f"{worker_failure.code}: {worker_failure.message}"
                    requester = (
                        self._PROVIDER_CONTEXT_LENGTH_UNSUPPORTED_REQUESTER
                        if worker_failure.code
                        == "llm.provider_context_length_unsupported"
                        else self._WORKER_FAILURE_REQUESTER
                    )
                elif isinstance(worker_failure, ContextProjectionTooLargeError):
                    reason = worker_failure.message
                    requester = self._CONTEXT_PROJECTION_TOO_LARGE_REQUESTER
                elif isinstance(worker_failure, ChildContextTooLargeError):
                    reason = f"{worker_failure.code}: {worker_failure}"
                    requester = self._CHILD_CONTEXT_TOO_LARGE_REQUESTER
                else:
                    reason = (
                        "The task runtime driver could not safely continue after "
                        "an internal execution failure."
                    )
                    requester = self._WORKER_FAILURE_REQUESTER
                lifecycle.request_cancel(
                    execution_id,
                    command_id=f"driver-worker-failure-cancel-{execution_id}",
                    reason=reason,
                    requested_by=requester,
                    occurred_at_unix_ms=self._now(execution_id, view),
                )
            current_fence = self._fence_from_view(lifecycle.read_lifecycle_view(execution_id))
            if current_fence is None:
                return self._close_cancelling(execution_id)
            with _main_session_owner_scope(
                kernel.composition.lease_manager, lease_fence or current_fence
            ):
                _main_session_checkpoint(execution_id)
                return self._close_cancelling(execution_id)

    def _controller(
        self, execution_id: str
    ) -> tuple[PlanningController, MainAgentController, ConsultationController]:
        kernel = self._kernel
        snapshot = kernel.composition.admission.read_admission_snapshot(execution_id)
        if snapshot is None:
            raise TaskRuntimeDriverConflict("admitted Task snapshot is missing")

        def child_allocation_guidance(*, execution_id, plan, active_plan_item_id):
            managed_child_policy = kernel.managed_child_policy(
                execution_id=execution_id,
            )
            if not managed_child_policy.delegation_enabled:
                return None
            port = kernel._child_scheduler_port
            if port is None:
                raise TaskRuntimeDriverConflict("B08 Child scheduler is not composed")
            available_slots = port._available_slot_count(execution_id)
            if available_slots <= 0:
                return None
            active_item = next(
                (item for item in plan.items if item.item_id == active_plan_item_id),
                None,
            )
            if active_item is None or active_item.state is not PlanItemState.ACTIVE:
                raise TaskRuntimeDriverConflict(
                    "Child guidance active PlanItem is stale"
                )
            require_autonomous_loop_plan(plan)
            candidates = ()
            model_refs = managed_child_policy.allowed_model_refs
            if (
                managed_child_policy.child_model_selection_policy
                is ChildModelSelectionPolicy.CONTROLLER_PREFERRED_ORDER
            ):
                model_refs = model_refs[:1]
            budget_state = kernel.composition.budget_governor.read_state(execution_id)
            envelope = budget_state.envelope
            if envelope is None:
                raise TaskRuntimeDriverConflict(
                    "Child guidance lacks the admitted root budget policy"
                )
            tranche = deterministic_child_tranche_from_step_limit(
                envelope.policy.maximum_step_attempt_reservation
            )
            maximum_allocations = child_allocation_capacity(
                tranche=tranche,
                current_soft=budget_state.soft_remaining,
                root_remaining=budget_state.root_remaining,
                maximum_continuation=(
                    envelope.policy.maximum_continuation_tranche
                ),
                maximum_count=min(
                    available_slots,
                    64,
                    64,
                ),
            )
            if maximum_allocations == 0:
                return None
            return ModelSafeChildAllocationGuidance(
                available_reusable_slots=available_slots,
                maximum_allocations_this_step=maximum_allocations,
                candidates=tuple(
                    ModelSafeChildCandidateChoice(
                        candidate_ref=item.item_id,
                        objective_sha256=canonical_sha256(item.objective),
                    )
                    for item in candidates
                ),
                proposed_model_option_refs=model_refs,
                permitted_capability_refs=managed_child_policy.parent_capabilities,
                exact_requested_tranche=tranche,
            )

        def normalize_child_allocations(*, plan, prepared, proposal):
            managed_child_policy = kernel.managed_child_policy(
                execution_id=execution_id,
            )
            if (
                prepared.activation.execution_id != execution_id
                or prepared.activation.plan_revision_id != plan.plan_revision_id
            ):
                raise TaskRuntimeDriverConflict(
                    "Child allocation normalizer received a foreign Step"
                )
            if (
                not managed_child_policy.delegation_enabled
                or prepared.projection_request.child_allocation_guidance is None
            ):
                raise B05CorruptionError(
                    "durable provider result bypassed frozen Child authority"
                )
            approved = []
            for allocation in proposal.child_allocations:
                normalized = _normalize_child_allocation_authority(
                    allocation,
                    managed_child_policy,
                )
                if normalized is None:
                    raise B05CorruptionError(
                        "durable provider result bypassed frozen Child authority"
                    )
                approved.append(normalized)
            return tuple(approved)

        def normalize_child_continuation(*, proposal, approved_allocations):
            budget_state = kernel.composition.budget_governor.read_state(
                execution_id
            )
            return normalize_child_continuation_request(
                model_requested=proposal.requested_tranche,
                approved_child_tranches=tuple(
                    item.requested_tranche for item in approved_allocations
                ),
                current_soft=budget_state.soft_remaining,
            )

        gate = ConsultationCrossDomainGate(
            reader=kernel.composition.lifecycle,
            codec=kernel.composition.b05_codec,
        )
        planning = PlanningController(
            admission=kernel.composition.admission,
            domain_reader=kernel.composition.lifecycle,
            writer=kernel.composition.lease_manager,
            codec=kernel.composition.b05_codec,
            cross_domain_gate=gate,
        )
        consultation = ConsultationController(
            domain_reader=kernel.composition.lifecycle,
            writer=kernel.composition.lease_manager,
            codec=kernel.composition.b05_codec,
            lifecycle=kernel.composition.lease_manager,
            checkpoint_port=self._consultation_checkpoint,
            policy_port=_ConsultationPolicy(
                kernel,
                snapshot.request.task_port_ref,
            ),
            effect_start_port=kernel.composition.lease_manager,
            reply_authenticator=self._reply_authenticator,
        )
        steps = StepController(
            admission=kernel.composition.admission,
            domain_reader=kernel.composition.lifecycle,
            writer=kernel.composition.lease_manager,
            codec=kernel.composition.b05_codec,
            route_port=kernel.composition.route_registry,
            context_port=kernel.composition.context_service,
            budget_port=kernel.composition.budget_governor,
            provider_executor=kernel._provider_binding.require_executor(),
            tool_port=KernelTaskToolExecutionPort(
                kernel=kernel,
                execution_id=execution_id,
            ),
            effect_start_authority=kernel.composition.lease_manager,
            revocation_port=self._revocation,
            closure_verifier=self._step_evidence,
            progress_policy=ProgressPolicyAdapter(
                kernel.composition.budget_governor,
                child_allocation_normalizer=normalize_child_allocations,
                child_continuation_normalizer=normalize_child_continuation,
            ),
            progress_budget=kernel.composition.budget_governor,
            cross_domain_gate=gate,
        )
        controller = MainAgentController(
            admission=kernel.composition.admission,
            domain_reader=kernel.composition.lifecycle,
            writer=kernel.composition.lease_manager,
            codec=kernel.composition.b05_codec,
            planning=planning,
            steps=steps,
            consultation=consultation,
            finalization=self._finalization_port,
            proposal_decoder=kernel._proposal_projector,
            prompt_registry=kernel.composition.context_service,
            prompt_context=kernel.composition.context_service,
            evidence_lineage=self._final_evidence,
            terminal_policy=self._terminal_policy,
            child_allocation_guidance=child_allocation_guidance,
        )
        return planning, controller, consultation

    def accept_authenticated_beichen_reply(
        self,
        reply: ConsultationReply,
        *,
        command_id: str,
    ):
        """Consume only a reply already authenticated by the future B14 adapter."""

        if type(reply) is not ConsultationReply:
            raise PermissionError("Beichen reply must use the typed trusted ingress")
        _planning, _controller, consultation = self._controller(
            reply.task_execution_id
        )
        result = consultation.accept_authenticated_reply(
            reply,
            command_id=command_id,
        )
        self._kernel.scheduler.notify_lifecycle_change(reply.task_execution_id)
        return result

    @staticmethod
    def _fence_from_view(view) -> LeaseFence | None:
        session = view.current_session
        if (
            session is None
            or session.lease_id is None
            or session.lease_owner_ref != _TaskRuntimeDriver._OWNER_REF
            or session.lease_deadline_unix_ms is None
        ):
            return None
        return LeaseFence(
            task_execution_id=view.execution_id,
            session_id=session.session_id,
            lease_id=session.lease_id,
            lease_owner_ref=session.lease_owner_ref,
            generation=view.generation,
            ledger_sequence=view.head_sequence,
            lease_deadline_unix_ms=session.lease_deadline_unix_ms,
        )

    def _now(self, execution_id: str, view) -> int:
        return max(
            self._kernel.composition.lease_manager.observed_wall_clock_high_water(
                execution_id
            ),
            view.task_execution.updated_at_unix_ms,
        )

    @timed("driver.finalize")
    def _finalize_task(self, execution_id: str) -> FinalLedgerRecord:
        """Prepare FinalLedger, release Main, then publish terminal cleanup."""

        kernel = self._kernel
        executor = kernel._provider_binding.require_executor()
        return kernel.finalization_controller(execution_id).finalize(
            execution_id,
            release_task_session=executor.release_task_session,
        )

    def _close_provider_terminal(self, *, prepared, cursor, occurred_at_unix_ms):
        kernel = self._kernel
        execution_id = prepared.activation.execution_id
        terminal = kernel._provider_binding.require_executor().read_terminal_receipt(
            prepared=prepared, cursor=cursor
        )
        outcome_kind = terminal.outcome_kind.value
        if outcome_kind not in {"failed", "cancelled", "outcome_unknown"}:
            raise TaskRuntimeDriverConflict(
                "controller provider closure requires a non-success terminal"
            )
        if outcome_kind == "outcome_unknown":
            if terminal.failure is not None:
                raise TaskRuntimeDriverConflict(
                    "unknown provider terminal cannot carry a known failure"
                )
            failure_code = None
            provider_reason = (
                "The provider Attempt ended with an unknown outcome after physical "
                "dispatch may have started. The Workbench will not submit it again."
            )
            requester = self._PROVIDER_OUTCOME_UNKNOWN_REQUESTER
        else:
            if terminal.failure is None:
                raise TaskRuntimeDriverConflict(
                    "known provider non-success requires a failure receipt"
                )
            failure_code = terminal.failure.failure_code
            provider_reason = {
                "provider_context_length_unsupported": (
                    "The selected model or provider rejected the current input length. "
                    "Lower the Workbench context width or choose a model that supports it."
                ),
                "provider_response_length_exceeded": (
                    "The selected model or provider stopped at its own response length limit. "
                    "Lower the Workbench context width or choose another model and retry."
                ),
            }.get(
                failure_code,
                "The provider Attempt ended without a usable proposal: " + failure_code,
            )
            if terminal.failure.runtime_error_code is not None:
                provider_reason += " (" + terminal.failure.runtime_error_code + ")"
            requester = (
                (
                    self._PROVIDER_CONTEXT_LENGTH_UNSUPPORTED_REQUESTER
                    if failure_code == "provider_context_length_unsupported"
                    else self._PROVIDER_FAILURE_REQUESTER
                )
                if outcome_kind == "failed"
                else self._OWNER_REF
            )
        view = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        if view.task_execution.lifecycle_state is not TaskLifecycleState.CANCELLING:
            kernel.composition.lifecycle.request_cancel(
                execution_id,
                command_id=f"driver-provider-terminal-cancel-{cursor.attempt_id}",
                reason=provider_reason,
                requested_by=requester,
                occurred_at_unix_ms=occurred_at_unix_ms,
            )
        return self._close_cancelling(execution_id, finalize=False)

    def _account_cancelling_provider_terminals(self, execution_id: str) -> bool:
        kernel = self._kernel
        lifecycle = kernel.composition.lifecycle
        state = kernel.composition.b05_codec.read_fold(lifecycle, execution_id)
        view = lifecycle.read_lifecycle_view(execution_id)
        for prepared in open_prepared_steps(state):
            _main_session_checkpoint(execution_id)
            terminals = tuple(
                item.body.cursor for item in state.decoded_events
                if isinstance(item.body, StepCursorEventData)
                and item.body.cursor.step_id == prepared.step.step_id
                and item.body.cursor.kind in {
                    CursorKind.PROVIDER_COMPLETED, CursorKind.PROVIDER_OUTCOME_UNKNOWN
                }
            )
            if len(terminals) > 1:
                raise TaskRuntimeDriverConflict("provider Step has multiple terminal outcomes")
            if not terminals:
                # A B05 intent alone is not an authorized provider Attempt.
                if not any(
                    item.kind == "provider"
                    and getattr(item.request, "subject_ref", None)
                    == prepared.step.step_id
                    for item in view.effect_start_authorizations
                ):
                    continue
                intents = tuple(
                    item.body.cursor for item in state.decoded_events
                    if isinstance(item.body, StepCursorEventData)
                    and item.body.cursor.step_id == prepared.step.step_id
                    and item.body.cursor.kind is CursorKind.PROVIDER_INTENT
                )
                if not intents:
                    continue
                if len(intents) != 1:
                    raise TaskRuntimeDriverConflict("provider Step has multiple intents")
                cursor = intents[0]
                reconciled = kernel._provider_binding.require_executor().reconcile(
                    prepared=prepared, attempt_id=cursor.attempt_id
                )
                if reconciled.result is None:
                    continue
            else:
                cursor = terminals[0]
            terminal = kernel._provider_binding.require_executor().read_terminal_receipt(
                prepared=prepared, cursor=cursor, allow_cancelled_intent=True
            )
            if (
                terminal.outcome_kind.value == "outcome_unknown"
                and not kernel._provider_binding.require_executor().retire_unknown_transport(
                    prepared=prepared,
                    attempt_id=cursor.attempt_id,
                )
            ):
                self._record_cancel_causal(
                    execution_id,
                    "cancel.wait",
                    outcome="waiting",
                    reason_code="provider_transport_active",
                    view=view,
                    pending_refs=(cursor.attempt_id,),
                )
                return False
            budget = kernel.composition.budget_governor.read_state(execution_id)
            reservation = budget.reservation(prepared.budget_grant.reservation_id)
            if reservation is None:
                raise TaskRuntimeDriverConflict("provider Step lost its reservation")
            if reservation.settlement is not None:
                if reservation.settlement.usage_receipt_ref != terminal.receipt_ref:
                    raise TaskRuntimeDriverConflict("provider settlement names a foreign terminal")
                continue
            view = lifecycle.read_lifecycle_view(execution_id)
            _main_session_checkpoint(execution_id)
            view = lifecycle.read_lifecycle_view(execution_id)
            kernel.composition.budget_governor.account_provider_terminal(
                prepared=prepared, provider_cursor=cursor,
                predecessor_head_sequence=view.head_sequence,
                predecessor_head_transaction_sha256=view.head_transaction_sha256,
            )
        return True

    def _close_cancelling(
        self, execution_id: str, *, finalize: bool = True
    ) -> ControllerYield | FinalLedgerRecord:
        """Close only already-reconciled cancellation; never start fresh work."""

        kernel = self._kernel
        lifecycle = kernel.composition.lifecycle
        view = lifecycle.read_lifecycle_view(execution_id)
        if view.task_execution.lifecycle_state is not TaskLifecycleState.CANCELLING:
            raise TaskRuntimeDriverConflict("cancellation closure requires CANCELLING")
        self._record_cancel_causal(
            execution_id,
            "cancel.close",
            outcome="started",
            view=view,
        )
        self._record_cancel_causal(
            execution_id,
            "cancel.main-session-checkpoint",
            outcome="started",
            view=view,
        )
        _main_session_checkpoint(execution_id)
        view = lifecycle.read_lifecycle_view(execution_id)
        self._record_cancel_causal(
            execution_id,
            "cancel.main-session-checkpoint",
            outcome="completed",
            view=view,
        )
        now = self._now(execution_id, view)

        def waiting(detail: object) -> ControllerYield:
            return ControllerYield(
                kind=ControllerYieldKind.CANCELLING,
                execution_id=execution_id,
                detail_sha256=canonical_sha256(detail),
            )

        child_controller = getattr(kernel._child_runtime_binding, "_controller", None)
        if child_controller is None:
            raise TaskRuntimeDriverConflict("Child cancellation authority is missing")
        self._record_cancel_causal(
            execution_id,
            "cancel.child-parent",
            outcome="started",
            view=view,
        )
        child_controller.cancel_parent(
            execution_id=execution_id,
            cancelled_at_unix_ms=now,
        )
        _main_session_checkpoint(execution_id)
        view = lifecycle.read_lifecycle_view(execution_id)
        self._record_cancel_causal(
            execution_id,
            "cancel.child-parent",
            outcome="completed",
            view=view,
        )

        if view.current_session is not None:
            self._record_cancel_causal(
                execution_id,
                "cancel.provider-accounting",
                outcome="started",
                view=view,
            )
            kernel.composition.budget_governor.initialize_root(execution_id)
            if not self._account_cancelling_provider_terminals(execution_id):
                self._record_cancel_causal(
                    execution_id,
                    "cancel.provider-accounting",
                    outcome="waiting",
                    view=view,
                )
                return waiting("provider transport is still active")
            self._record_cancel_causal(
                execution_id,
                "cancel.provider-accounting",
                outcome="completed",
                view=view,
            )
        # Reconcile the existing tool owner before reading its finalization barrier.
        # This sweep preserves unknown liabilities; it does not create a gateway.
        with kernel._management_lock:
            has_tool_gateway = execution_id in kernel._tool_gateways
        if has_tool_gateway:
            self._record_cancel_causal(
                execution_id,
                "cancel.tool-recovery",
                outcome="started",
                view=view,
            )
            kernel.tool_gateway(execution_id).recover_open_attempts(reconcile_unknown=False)
            _main_session_checkpoint(execution_id)
            self._record_cancel_causal(
                execution_id,
                "cancel.tool-recovery",
                outcome="completed",
                view=view,
            )
        self._record_cancel_causal(
            execution_id,
            "cancel.state-read",
            outcome="started",
            view=view,
        )
        view = lifecycle.read_lifecycle_view(execution_id)
        budget = kernel.composition.budget_governor.read_state(execution_id)
        state = kernel.composition.b05_codec.read_fold(lifecycle, execution_id)
        open_steps = open_prepared_steps(state)
        self._record_cancel_causal(
            execution_id,
            "cancel.state-read",
            outcome="completed",
            view=view,
        )

        # A prepared Step with no B04 effect authorization and no B06
        # dispatch/usage is still provably undispatched.  Reuse the existing
        # zero-use settlement before testing the finalization barriers; keep
        # the Step itself open for ControllerTerminalClosure to snapshot.
        if (
            len(open_steps) == 1
            and view.current_session is not None
            and view.current_session.lease_id is not None
        ):
            prepared = open_steps[0]
            step_cursors = tuple(
                item.body.cursor
                for item in state.decoded_events
                if isinstance(item.body, StepCursorEventData)
                and item.body.cursor.step_id == prepared.step.step_id
            )
            effect_authorized = any(
                item.kind in {"provider", "tool"}
                and getattr(item.request, "subject_ref", None)
                == prepared.step.step_id
                for item in view.effect_start_authorizations
            )
            safe_cursor_kinds = {
                CursorKind.PROVIDER_INTENT,
                CursorKind.RECOVERY_CLAIM,
            }
            status = kernel.composition.budget_governor.incomplete_step_grant(
                execution_id=execution_id,
                generation=prepared.budget_request.generation,
                plan_revision_id=prepared.step.plan_revision_id,
                active_plan_item_id=prepared.activation.active_plan_item_id,
                projection_prepared_ref=prepared.projection_prepared_authority.projection_prepared_ref,
            )
            if (
                not effect_authorized
                and all(item.kind in safe_cursor_kinds for item in step_cursors)
                and status is not None
                and status.grant == prepared.budget_grant
                and status.state is IncompleteStepGrantState.ACTIVE
            ):
                grant = prepared.budget_grant
                self._record_cancel_causal(
                    execution_id,
                    "cancel.unprepared-grant-settle",
                    outcome="started",
                    view=view,
                    active_reservation_refs=(grant.reservation_id,),
                )
                kernel.composition.budget_governor.settle_unprepared_step_grant(
                    UnpreparedStepGrantSettlementRequest(
                        execution_id=execution_id,
                        generation=view.generation,
                        b04_head_sequence=view.head_sequence,
                        b04_head_transaction_sha256=(
                            view.head_transaction_sha256
                        ),
                        session_id=view.current_session.session_id,
                        lease_id=view.current_session.lease_id,
                        grant=grant,
                        settlement_ref=(
                            "b06-unprepared-step-settlement-"
                            + canonical_sha256(
                                [execution_id, grant.grant_id]
                            )[:48]
                        ),
                    )
                )
                view = lifecycle.read_lifecycle_view(execution_id)
                budget = kernel.composition.budget_governor.read_state(execution_id)
                state = kernel.composition.b05_codec.read_fold(
                    lifecycle, execution_id
                )
                open_steps = open_prepared_steps(state)
                self._record_cancel_causal(
                    execution_id,
                    "cancel.unprepared-grant-settle",
                    outcome="completed",
                    view=view,
                    active_reservation_refs=(grant.reservation_id,),
                )
        active_reservations = tuple(
            item.reservation.reservation_id
            for item in budget.reservations
            if item.terminal_state is ReservationTerminalState.ACTIVE
        )
        if active_reservations or view.open_effect_start_authorizations:
            self._record_cancel_causal(
                execution_id,
                "cancel.wait",
                outcome="waiting",
                reason_code="open_liabilities",
                view=view,
                active_reservation_refs=active_reservations,
                open_authorization_refs=tuple(
                    item.authorization_payload_sha256
                    for item in view.open_effect_start_authorizations
                ),
            )
            return waiting(
                [
                    *active_reservations,
                    *(
                        item.authorization_payload_sha256
                        for item in view.open_effect_start_authorizations
                    ),
                ]
            )

        self._record_cancel_causal(
            execution_id,
            "cancel.finalization-check",
            outcome="started",
            view=view,
            head_basis="precheck",
        )
        try:
            view = self._finalization_port.assert_finalization_allowed(execution_id)
        except FinalizationBlockedError as error:
            rejection_sequence = getattr(
                error,
                "_workbench_diagnostic_head_sequence",
                None,
            )
            rejection_head = getattr(
                error,
                "_workbench_diagnostic_head_transaction_sha256",
                None,
            )
            rejection_available = (
                type(rejection_sequence) is int
                and isinstance(rejection_head, str)
                and len(rejection_head) == 64
            )
            self._record_cancel_causal(
                execution_id,
                "cancel.finalization-check",
                outcome="failed",
                diagnostic_head_sequence=(
                    rejection_sequence if rejection_available else None
                ),
                diagnostic_head_transaction_sha256=(
                    rejection_head if rejection_available else None
                ),
                head_basis="rejection" if rejection_available else "unknown",
            )
            self._record_cancel_causal(
                execution_id,
                "cancel.wait",
                outcome="waiting",
                reason_code=_finalization_block_reason(error),
                diagnostic_head_sequence=(
                    rejection_sequence if rejection_available else None
                ),
                diagnostic_head_transaction_sha256=(
                    rejection_head if rejection_available else None
                ),
                head_basis="rejection" if rejection_available else "unknown",
            )
            return waiting({"finalization_blocked": str(error)})
        self._record_cancel_causal(
            execution_id,
            "cancel.finalization-check",
            outcome="completed",
            view=view,
        )

        plan = next((item.body.plan for item in reversed(state.decoded_events)
                     if isinstance(item.body, PlanCommittedEventData)), None)
        fuse = budget.fuse
        if fuse is not None:
            disposition, reason_code = TerminalDisposition.BLOCKED, "budget.fused"
            cause_refs = (fuse.fuse_ref,)
        else:
            disposition, reason_code = {
                self._PLAN_BLOCK_REQUESTER:
                    (TerminalDisposition.BLOCKED, "plan.no_eligible_items"),
                self._CONTEXT_PROJECTION_TOO_LARGE_REQUESTER:
                    (
                        TerminalDisposition.FAILED,
                        ContextProjectionTooLargeError.code,
                    ),
                self._CHILD_CONTEXT_TOO_LARGE_REQUESTER:
                    (
                        TerminalDisposition.FAILED,
                        ChildContextTooLargeError.code,
                    ),
                self._WORKER_FAILURE_REQUESTER:
                    (TerminalDisposition.FAILED, "driver.worker_failure"),
                "workbench:v2:startup:restart_aborted":
                    (TerminalDisposition.FAILED, "startup.restart_aborted"),
                self._PROVIDER_CONTEXT_LENGTH_UNSUPPORTED_REQUESTER:
                    (
                        TerminalDisposition.FAILED,
                        "llm.provider_context_length_unsupported",
                    ),
                self._BUDGET_BLOCK_REQUESTER:
                    (TerminalDisposition.BLOCKED, "budget.step_grant_refused"),
                self._PROVIDER_FAILURE_REQUESTER:
                    (TerminalDisposition.FAILED, "provider.failed"),
                self._PROVIDER_OUTCOME_UNKNOWN_REQUESTER:
                    (TerminalDisposition.FAILED, "provider.outcome_unknown"),
                _AGENT_TERMINAL_FAILED_REQUESTER:
                    (TerminalDisposition.FAILED, "agent.failed"),
                _AGENT_TERMINAL_BLOCKED_REQUESTER:
                    (TerminalDisposition.BLOCKED, "agent.blocked"),
            }.get(
                view.cancel_requested_by,
                (TerminalDisposition.CANCELLED, "caller.cancelled"),
            )
            cause_refs = ()
        self._record_cancel_causal(
            execution_id,
            "cancel.controller-terminal-closure",
            outcome="started",
            view=view,
        )
        view = lifecycle.record_controller_terminal_closure(
            execution_id,
            disposition=disposition,
            reason_code=reason_code,
            reason=view.cancel_reason or "Task cancellation was requested.",
            plan_revision_id=(None if plan is None else plan.plan_revision_id),
            plan_sha256=(None if plan is None else canonical_sha256(plan)),
            open_step_ids=tuple(item.step.step_id for item in open_steps),
            cause_refs=cause_refs,
            command_id=f"driver-controller-closure-{execution_id}",
            occurred_at_unix_ms=now,
        )
        self._record_cancel_causal(
            execution_id,
            "cancel.controller-terminal-closure",
            outcome="completed",
            view=view,
        )
        self._record_cancel_causal(
            execution_id,
            "cancel.enter-finalizing",
            outcome="started",
            view=view,
        )
        view = lifecycle.enter_finalizing(
            execution_id,
            command_id=f"driver-enter-finalizing-{execution_id}",
            occurred_at_unix_ms=now,
        )
        self._record_cancel_causal(
            execution_id,
            "cancel.enter-finalizing",
            outcome="completed",
            view=view,
        )
        if not finalize:
            return ControllerYield(
                kind=ControllerYieldKind.FINALIZING,
                execution_id=execution_id,
                detail_sha256=canonical_sha256([execution_id, "provider-terminal"]),
            )
        return self._finalize_task(execution_id)

    def drive(
        self,
        execution_id: str,
        *,
        max_driver_cycles: int = 64,
        lease_fence: LeaseFence | None = None,
    ) -> ControllerYield | FinalLedgerRecord:
        durable = self._kernel.final_store.load_record(execution_id)
        if durable is not None:
            return self._finalize_task(execution_id)
        with self._kernel.task_store.read_scope(execution_id):
            view = self._kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            fence = lease_fence or self._fence_from_view(view)
            if fence is None or view.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING:
                return self._drive(
                    execution_id, max_driver_cycles=max_driver_cycles,
                    lease_fence=fence,
                )
            with _main_session_owner_scope(self._kernel.composition.lease_manager, fence):
                current = _main_session_checkpoint(execution_id)
                return self._drive(
                    execution_id, max_driver_cycles=max_driver_cycles,
                    lease_fence=current,
                )

    def _drive(
        self,
        execution_id: str,
        *,
        max_driver_cycles: int = 64,
        lease_fence: LeaseFence | None = None,
    ) -> ControllerYield | FinalLedgerRecord:
        if max_driver_cycles < 1:
            raise ValueError("driver cycle bound must be positive")
        kernel = self._kernel
        view = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        if view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
            return self._close_cancelling(execution_id)
        fence = lease_fence or self._fence_from_view(view)
        if view.task_execution.lifecycle_state is TaskLifecycleState.QUEUED:
            fence = kernel.scheduler.dispatch_next(
                kernel.composition.lease_manager,
                lease_owner_ref=self._OWNER_REF,
                observed_wall_clock_unix_ms=max(
                    kernel.composition.lease_manager.observed_wall_clock_high_water(
                        execution_id
                    ),
                    view.task_execution.updated_at_unix_ms,
                ),
            )
            if fence is None or fence.task_execution_id != execution_id:
                raise TaskRuntimeDriverConflict(
                    "requested Task is not the next schedulable admission"
                )
            return self.drive(
                execution_id, max_driver_cycles=max_driver_cycles, lease_fence=fence
            )
        if fence is None:
            raise TaskRuntimeDriverConflict(
                "Task is not owned by the kernel runtime driver"
            )
        kernel.composition.budget_governor.initialize_root(execution_id)
        view = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
        if view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
            return self._close_cancelling(execution_id)
        budget = kernel.composition.budget_governor.read_state(execution_id)
        if budget.fuse is not None:
            fuse = budget.fuse
            now = self._now(execution_id, view)
            kernel.composition.lifecycle.request_cancel(
                execution_id,
                command_id=f"driver-budget-fuse-cancel-{fuse.fuse_ref}",
                reason=f"Budget fuse activated: {fuse.reason}",
                requested_by=self._OWNER_REF,
                occurred_at_unix_ms=now,
            )
            return self._close_cancelling(execution_id)
        fence = fence.model_copy(update={"ledger_sequence": view.head_sequence})
        planning, controller, consultation = self._controller(execution_id)
        state = kernel.composition.b05_codec.read_fold(
            kernel.composition.lifecycle,
            execution_id,
        )
        now = max(
            kernel.composition.lease_manager.observed_wall_clock_high_water(
                execution_id
            ),
            view.task_execution.updated_at_unix_ms,
        )
        if not any(
            isinstance(item.body, MainActivatedEventData)
            for item in state.decoded_events
        ):
            with timing_span("driver.activate-main"):
                controller.activate(
                    execution_id,
                    lease_fence=fence,
                    lease_owner_ref=self._OWNER_REF,
                    command_id=f"driver-activate-{execution_id}",
                    occurred_at_unix_ms=now,
                )
            view = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            fence = fence.model_copy(update={"ledger_sequence": view.head_sequence})
            state = kernel.composition.b05_codec.read_fold(
                kernel.composition.lifecycle,
                execution_id,
            )
        if not any(
            isinstance(item.body, PlanCommittedEventData)
            for item in state.decoded_events
        ):
            with timing_span("driver.commit-initial-plan"):
                planning.commit_initial_plan(
                    execution_id,
                    lease_fence=fence,
                    lease_owner_ref=self._OWNER_REF,
                    command_id=f"driver-initial-plan-{execution_id}",
                    occurred_at_unix_ms=now,
                )
            view = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            fence = fence.model_copy(update={"ledger_sequence": view.head_sequence})

        skip_child_maintenance = False
        for _cycle in range(max_driver_cycles):
            record_timeline_event(
                "driver.controller-cycle-begin",
                caller="main",
                outcome="started",
                attempt_ordinal=_cycle + 1,
            )
            if self._stop_requested.is_set():
                return ControllerYield(
                    kind=ControllerYieldKind.DORMANT,
                    execution_id=execution_id,
                    detail_sha256=canonical_sha256("kernel-stopping"),
                )
            maintained = _main_session_checkpoint(execution_id)
            if maintained is not None:
                fence = maintained
            current = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            if current.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
                return self._close_cancelling(execution_id)
            if (
                not skip_child_maintenance
                and not self._advance_approved_children(execution_id)
            ):
                return ControllerYield(
                    kind=ControllerYieldKind.DORMANT,
                    execution_id=execution_id,
                    detail_sha256=canonical_sha256("kernel-stopping"),
                )
            before = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            if before.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
                return self._close_cancelling(execution_id)
            refreshed_fence = self._fence_from_view(before)
            if refreshed_fence is None or not _same_lease_identity(fence, refreshed_fence):
                raise TaskRuntimeDriverConflict("Main driver lost its lease identity")
            fence = refreshed_fence
            if before.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING:
                return self._finalize_task(execution_id)
            fence = self._activate_independent_main_item(
                execution_id,
                planning=planning,
                lease_fence=fence,
            )
            before = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            command = "driver-turn-" + canonical_sha256(
                [execution_id, before.generation, before.head_transaction_sha256]
            )[:48]
            if _cycle == 0:
                self._publish_progress(
                    execution_id,
                    state,
                    before,
                    stage="driver.controller-cycle-begin",
                    outcome="started",
                    cycle_ordinal=_cycle + 1,
                    cycle_phase="controller-running",
                    blocked_head=before.head_transaction_sha256,
                )
            else:
                self._mark_progress_phase(
                    execution_id,
                    stage="driver.controller-cycle-begin",
                    outcome="started",
                    cycle_ordinal=_cycle + 1,
                    cycle_phase="controller-running",
                    blocked_head=before.head_transaction_sha256,
                )
            try:
                self._record_timeline(
                    execution_id,
                    "driver.main.run_until_yield-begin",
                    outcome="started",
                    attempt_ordinal=_cycle + 1,
                )
                try:
                    with timing_span("driver.controller-cycle"):
                        with timing_span("driver.main.run_until_yield"):
                            boundary = controller.run_until_yield(
                                execution_id,
                                lease_fence=fence.model_copy(
                                    update={"ledger_sequence": before.head_sequence}
                                ),
                                lease_owner_ref=self._OWNER_REF,
                                command_id=command,
                                occurred_at_unix_ms=max(
                                    kernel.composition.lease_manager.observed_wall_clock_high_water(
                                        execution_id
                                    ),
                                    before.task_execution.updated_at_unix_ms,
                                ),
                                max_controller_cycles=1,
                            )
                except BaseException:
                    self._record_timeline(
                        execution_id,
                        "driver.main.run_until_yield-end",
                        outcome="failed",
                        attempt_ordinal=_cycle + 1,
                    )
                    raise
                self._record_timeline(
                    execution_id,
                    "driver.main.run_until_yield-end",
                    outcome="completed",
                    attempt_ordinal=_cycle + 1,
                )
                yield_stage = _CONTROLLER_YIELD_TIMING_STAGES.get(boundary.kind)
                self._record_timeline(
                    execution_id,
                    "driver.controller-cycle-end",
                    outcome=boundary.kind.value,
                    attempt_ordinal=_cycle + 1,
                )
                if yield_stage is not None:
                    # The label comes from the closed controller-yield enum;
                    # timing remains opt-in and records no task content.
                    with timing_span(yield_stage):
                        pass
            except B05StepBudgetRefused:
                refused = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
                kernel.composition.lifecycle.request_cancel(
                    execution_id,
                    command_id=f"driver-budget-block-cancel-{execution_id}",
                    reason="The exact durable Step budget refused fresh execution.",
                    requested_by=self._BUDGET_BLOCK_REQUESTER,
                    occurred_at_unix_ms=self._now(execution_id, refused),
                )
                return self._close_cancelling(execution_id)
            after = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            if after.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
                return self._close_cancelling(execution_id)
            if after.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING:
                return self._finalize_task(execution_id)
            refreshed_fence = self._fence_from_view(after)
            if refreshed_fence is not None:
                if not _same_lease_identity(fence, refreshed_fence):
                    raise TaskRuntimeDriverConflict("Main controller changed its lease identity")
                fence = refreshed_fence
            fence = self._apply_child_reviews(
                execution_id,
                after_sequence=before.head_sequence,
                lease_fence=fence.model_copy(
                    update={"ledger_sequence": after.head_sequence}
                ),
                observed_view=after,
                cycle_ordinal=_cycle + 1,
                controller_yield=boundary.kind.value,
            )
            after = kernel.composition.lifecycle.read_lifecycle_view(execution_id)
            self._refresh_child_progress(execution_id, after)
            if boundary.kind is ControllerYieldKind.WAITING_FOR_BEICHEN:
                request = after.open_consultation
                if request is None:
                    raise TaskRuntimeDriverConflict(
                        "waiting consultation lacks its durable request"
                    )
                self._track_waiting_consultation(request)
                self._reconcile_waiting_consultation(
                    execution_id=execution_id,
                    request=request,
                )
                after = kernel.composition.lifecycle.read_lifecycle_view(
                    execution_id,
                )
                if (
                    after.task_execution.lifecycle_state
                    is TaskLifecycleState.WAITING_FOR_BEICHEN
                    and after.open_consultation == request
                ):
                    self._track_waiting_consultation(request)
            if after.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING:
                return self._finalize_task(execution_id)
            if boundary.kind in {
                ControllerYieldKind.WAITING_FOR_BEICHEN,
                ControllerYieldKind.CANCELLING,
                ControllerYieldKind.DORMANT,
            }:
                return boundary
            if after.head_transaction_sha256 == before.head_transaction_sha256:
                if boundary.kind is not ControllerYieldKind.CONTINUE:
                    return boundary
                state = kernel.composition.b05_codec.read_fold(
                    kernel.composition.lifecycle, execution_id
                )
                if open_prepared_steps(state) or eligible_plan_item_ids(
                    latest_plan_revision(state)
                ):
                    return boundary
                kernel.composition.lifecycle.request_cancel(
                    execution_id,
                    command_id=f"driver-plan-block-cancel-{execution_id}",
                    reason="The latest durable Plan has no eligible item and no open Step.",
                    requested_by=self._PLAN_BLOCK_REQUESTER,
                    occurred_at_unix_ms=self._now(execution_id, after),
                )
                return self._close_cancelling(execution_id)
            # Preparing a Step and publishing its provider intent are local
            # durable microstates.  Run them back-to-back so Main can submit
            # its physical request while launched Children are still active.
            # The provider result is an external boundary, so Child recovery
            # resumes immediately afterward and cannot be starved.
            skip_child_maintenance = boundary.kind in {
                ControllerYieldKind.CONTINUE,
                ControllerYieldKind.PROVIDER_INTENT_DURABLE,
            }
            refreshed_fence = self._fence_from_view(after)
            if refreshed_fence is not None:
                fence = refreshed_fence
        return ControllerYield(
            kind=ControllerYieldKind.CONTINUE,
            execution_id=execution_id,
            detail_sha256=canonical_sha256({"max_driver_cycles": max_driver_cycles}),
        )


__all__ = ["TaskRuntimeDriverConflict", "TaskRuntimeDriverError"]
