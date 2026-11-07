from types import SimpleNamespace
import unittest

from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    ArtifactRef,
    PlanAcceptanceCoverage,
    PlanItemState,
    Step,
    StepOutcome,
    StepState,
    TaskPhase,
    TerminalDisposition,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.main_agent import (
    AcceptanceEvidenceProposal,
    TerminalProposal,
    _validate_final_lineage,
)
from core.yichen_llm_workbench.v2.steps import StepClosedEventData
from core.yichen_llm_workbench.v2.task_driver import (
    TaskRuntimeDriverConflict,
    _FinalEvidenceVerifier,
)
from tests.yichen_llm_workbench.v2.semantic_fixtures import validated_active_plan


EXECUTION_ID = "task:final-evidence-lineage"
CRITERION = "The final work product is durable."


class _ArtifactStore:
    def __init__(self, artifacts: tuple[ArtifactRef, ...], *, missing: bool = False):
        self._artifacts = {canonical_sha256(item): item for item in artifacts}
        self._missing = missing
        self.reads: list[ArtifactRef] = []

    def read_artifact(self, execution_id: str, artifact: ArtifactRef) -> bytes:
        assert execution_id == EXECUTION_ID
        self.reads.append(artifact)
        if self._missing or canonical_sha256(artifact) not in self._artifacts:
            raise FileNotFoundError(artifact.artifact_ref)
        return b"durable evidence"


def _artifact(name: str) -> ArtifactRef:
    return ArtifactRef(
        artifact_ref=f"artifact:{name}",
        sha256=canonical_sha256(f"sha:{name}"),
        media_type="text/plain",
        size_bytes=17,
    )


def _autonomous_plan():
    acceptance = AcceptanceContract(summary="Verify final evidence.", criteria=(CRITERION,))
    base = validated_active_plan(
        execution_id=EXECUTION_ID,
        generation=1,
        committed_sequence=1,
        goal="Complete the evidence lineage test.",
        acceptance=acceptance,
        plan_revision_id="agent-loop-plan-final",
        item_id="agent-loop-item-final",
        objective="Run the autonomous agent loop to completion.",
    )
    item = base.items[0].model_copy(
        update={
            "state": PlanItemState.COMPLETED,
            "depends_on": (),
        }
    )
    return base.model_copy(
        update={
            "items": (item,),
            "goal_coverage_item_ids": (item.item_id,),
            "acceptance_coverage": (
                PlanAcceptanceCoverage(
                    acceptance_criterion_sha256=canonical_sha256(CRITERION),
                    plan_item_ids=(item.item_id,),
                    evidence_requirement_ids=(),
                ),
            ),
            "unknowns": (),
            "evidence_requirements": (),
            "parallel_groups": (),
            "child_candidate_item_ids": (),
        }
    )


def _closed_step(
    plan,
    item_id: str,
    evidence_refs: tuple[ArtifactRef, ...] = (),
    *,
    step_id: str | None = None,
    sequence: int = 1,
):
    step_id = step_id or f"step:{item_id.removeprefix('agent-loop-item-')}"
    step = Step(
        schema_version="2.0",
        step_id=step_id,
        owner=plan.proposed_by,
        session_id="session:final-evidence-lineage",
        generation=1,
        sequence=sequence,
        state=StepState.CLOSED,
        phase=TaskPhase.EXECUTING,
        plan_revision_id=plan.plan_revision_id,
        model_option_ref="model:test",
        settings_revision=1,
        private_route_fingerprint="a" * 64,
        reasoning_option_ref="reasoning:test",
        context_revision=0,
        compaction_revision=0,
        tool_catalog_sha256="b" * 64,
        capability_envelope_sha256="c" * 64,
        budget_grant_id="grant:test",
        outcome=StepOutcome.COMPLETED,
        created_at_unix_ms=1,
        closed_at_unix_ms=2,
    )
    return StepClosedEventData(
        step=step,
        active_plan_item_id=item_id,
        evidence_refs=evidence_refs,
        provider_receipt_ref=f"receipt:provider:{step_id.removeprefix('step:')}",
        closure_verification_sha256="d" * 64,
        new_plan_revision_id=plan.plan_revision_id,
    )


def _state(
    plan,
    *closed: StepClosedEventData,
    durable_artifacts: tuple[ArtifactRef, ...] = (),
):
    del plan
    return SimpleNamespace(
        decoded_events=tuple(
            SimpleNamespace(
                body=item,
                record=SimpleNamespace(artifact_refs=item.evidence_refs),
            )
            for item in closed
        )
        + (
            (
                SimpleNamespace(
                    body=SimpleNamespace(),
                    record=SimpleNamespace(artifact_refs=durable_artifacts),
                ),
            )
            if durable_artifacts
            else ()
        )
    )


def _terminal(artifact: ArtifactRef) -> TerminalProposal:
    return TerminalProposal(
        disposition=TerminalDisposition.COMPLETED,
        summary="The final evidence is durable.",
        acceptance_review=(
            AcceptanceEvidenceProposal(
                acceptance_criterion_sha256=canonical_sha256(CRITERION),
                evidence_refs=(artifact,),
                review_note="The artifact is the completed work product.",
            ),
        ),
        overall_evidence_refs=(artifact,),
        self_review="The acceptance criterion is covered by the artifact.",
    )


def _autonomous_terminal() -> TerminalProposal:
    return TerminalProposal(
        disposition=TerminalDisposition.COMPLETED,
        summary="The direct answer is complete.",
        acceptance_review=(
            AcceptanceEvidenceProposal(
                acceptance_criterion_sha256=canonical_sha256(CRITERION),
                review_note="I checked the direct answer against the criterion.",
            ),
        ),
        self_review="The response is complete and contains no invalid output.",
    )


class TestFinalEvidenceLineage(unittest.TestCase):
    def test_autonomous_direct_answer_needs_no_artifact_or_criterion_plan_item(
        self,
    ) -> None:
        plan = _autonomous_plan()
        state = _state(plan, _closed_step(plan, plan.items[0].item_id))
        terminal = _autonomous_terminal()
        store = _ArtifactStore(())

        evidence = _FinalEvidenceVerifier(store).verify_final_evidence(
            execution_id=EXECUTION_ID,
            generation=1,
            plan=plan,
            state=state,
            terminal=terminal,
        )

        self.assertEqual(evidence.verified_artifact_refs, ())
        self.assertEqual(evidence.acceptance_proofs[0].completed_plan_item_ids, ())
        self.assertEqual(evidence.acceptance_proofs[0].artifact_refs, ())
        self.assertEqual(store.reads, [])
        policy = SimpleNamespace(
            execution_id=EXECUTION_ID,
            terminal_proposal_sha256=canonical_sha256(terminal),
        )
        self.assertEqual(
            _validate_final_lineage(
                state=state,
                view=SimpleNamespace(execution_id=EXECUTION_ID, generation=1),
                plan=plan,
                terminal=terminal,
                evidence=evidence,
                policy=policy,
            ),
            (),
        )

    def test_autonomous_terminal_can_use_artifact_from_earlier_closed_step(
        self,
    ) -> None:
        plan = _autonomous_plan()
        artifact = _artifact("dependency")
        state = _state(
            plan,
            _closed_step(
                plan,
                plan.items[0].item_id,
                (artifact,),
                step_id="step:earlier-loop",
            ),
            _closed_step(
                plan,
                plan.items[0].item_id,
                step_id="step:final-loop",
                sequence=2,
            ),
        )
        terminal = _terminal(artifact)
        store = _ArtifactStore((artifact,))

        evidence = _FinalEvidenceVerifier(store).verify_final_evidence(
            execution_id=EXECUTION_ID,
            generation=1,
            plan=plan,
            state=state,
            terminal=terminal,
        )

        proof = evidence.acceptance_proofs[0]
        self.assertEqual(proof.completed_plan_item_ids, ())
        self.assertEqual(
            set(proof.closed_step_ids),
            {"step:earlier-loop", "step:final-loop"},
        )
        self.assertEqual(proof.artifact_refs, (artifact,))
        self.assertEqual(store.reads, [artifact])

        policy = SimpleNamespace(
            execution_id=EXECUTION_ID,
            terminal_proposal_sha256=canonical_sha256(terminal),
        )
        self.assertEqual(
            _validate_final_lineage(
                state=state,
                view=SimpleNamespace(execution_id=EXECUTION_ID, generation=1),
                plan=plan,
                terminal=terminal,
                evidence=evidence,
                policy=policy,
            ),
            (artifact,),
        )

    def test_terminal_review_uses_durable_task_artifact_without_duplicate_step_ref(
        self,
    ) -> None:
        plan = _autonomous_plan()
        artifact = _artifact("tool-result")
        state = _state(
            plan,
            _closed_step(plan, plan.items[0].item_id),
            durable_artifacts=(artifact,),
        )
        terminal = _terminal(artifact)
        store = _ArtifactStore((artifact,))

        evidence = _FinalEvidenceVerifier(store).verify_final_evidence(
            execution_id=EXECUTION_ID,
            generation=1,
            plan=plan,
            state=state,
            terminal=terminal,
        )

        self.assertEqual(
            evidence.acceptance_proofs[0].closed_step_ids,
            ("step:final",),
        )
        self.assertEqual(evidence.verified_artifact_refs, (artifact,))
        self.assertEqual(store.reads, [artifact])
        policy = SimpleNamespace(
            execution_id=EXECUTION_ID,
            terminal_proposal_sha256=canonical_sha256(terminal),
        )
        self.assertEqual(
            _validate_final_lineage(
                state=state,
                view=SimpleNamespace(execution_id=EXECUTION_ID, generation=1),
                plan=plan,
                terminal=terminal,
                evidence=evidence,
                policy=policy,
            ),
            (artifact,),
        )

    def test_missing_or_non_durable_terminal_artifact_is_rejected(self) -> None:
        plan = _autonomous_plan()
        durable = _artifact("durable")
        missing = _artifact("missing")
        state = _state(
            plan,
            _closed_step(plan, plan.items[0].item_id, (durable,)),
        )

        with self.assertRaisesRegex(
            TaskRuntimeDriverConflict,
            "references a non-durable task artifact",
        ):
            _FinalEvidenceVerifier(_ArtifactStore((durable,))).verify_final_evidence(
                execution_id=EXECUTION_ID,
                generation=1,
                plan=plan,
                state=state,
                terminal=_terminal(missing),
            )

    def test_step_artifact_missing_from_store_is_rejected(self) -> None:
        plan = _autonomous_plan()
        artifact = _artifact("not-persisted")
        state = _state(
            plan,
            _closed_step(plan, plan.items[0].item_id, (artifact,)),
        )

        with self.assertRaises(FileNotFoundError):
            _FinalEvidenceVerifier(_ArtifactStore((artifact,), missing=True)).verify_final_evidence(
                execution_id=EXECUTION_ID,
                generation=1,
                plan=plan,
                state=state,
                terminal=_terminal(artifact),
            )
