"""Shared fixtures retained for legacy durable-context contract tests."""

from __future__ import annotations
import hashlib
from pathlib import Path

from core.yichen_llm_workbench.v2.artifacts import (
    ArtifactIngressService,
    ArtifactSourceKind,
    ArtifactTerminalState,
)
from core.yichen_llm_workbench.v2.budget import BudgetLimitVector, BudgetPolicySnapshot
from core.yichen_llm_workbench.v2.compaction import (
    AtomicContextExchange,
    AtomicExchangeKind,
    AtomicExchangeTerminalState,
    RollingCompactionFacts,
    SemanticCheckpointBuilder,
)
from core.yichen_llm_workbench.v2.context import (
    ContextAuthoritySnapshot,
    TrustedPromptFragment,
)
from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    AgentIdentity,
    AgentKind,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.main_agent import PromptProjectionRequest
from core.yichen_llm_workbench.v2.steps import (
    CapabilityDisclosureSnapshot,
    ContextProjectionRequest,
    FrozenRouteSnapshot,
)
from core.yichen_llm_workbench.v2.store import TaskExecutionStore
from tests.yichen_llm_workbench.v2.test_artifacts import _ingress, _registry
from tests.yichen_llm_workbench.v2.test_planning import _b05_stack
from tests.yichen_llm_workbench.v2.test_steps import _active_plan


class _Authority:
    def __init__(self, snapshot: ContextAuthoritySnapshot, data_root: Path) -> None:
        self.snapshot = snapshot
        self.data_root = data_root.resolve()
        self.calls = 0

    def read_context_authority(self, execution_id: str):
        self.calls += 1
        return self.snapshot if execution_id == self.snapshot.execution_id else None


def _large_budget_policy(*, settings_revision: int = 8) -> BudgetPolicySnapshot:
    hard = BudgetLimitVector.from_overrides(
        wall_time_ms=1_000_000,
        active_time_ms=1_000_000,
        artifact_bytes=10_000_000,
        model_projection_bytes=10_000_000,
        step_working_set_bytes=10_000_000,
        database_write_bytes=10_000_000,
    )
    closure = BudgetLimitVector.from_overrides(
        wall_time_ms=1,
    )
    return BudgetPolicySnapshot.create(
        policy_ref="policy:test-step-projection",
        settings_revision=settings_revision,
        admission_task_settings_sha256=canonical_sha256(
            {"test_settings_revision": settings_revision}
        ),
        hard_limits=hard,
        initial_soft_tranche=hard,
        maximum_step_attempt_reservation=hard,
        maximum_continuation_tranche=closure,
        closure_tranche=closure,
        minimum_marginal_value_bps=0,
        soft_warning_remaining_bps=0,
        fuse_on_unknown_dimensions=(),
    )


def _prompt_request(request: ContextProjectionRequest) -> PromptProjectionRequest:
    return PromptProjectionRequest(
        execution_id=request.execution_id,
        generation=request.generation,
        b04_head_sequence=request.b04_head_sequence,
        b04_head_transaction_sha256=request.b04_head_transaction_sha256,
        lease_id=request.lease_id,
        admission_request_sha256=request.admission_request_sha256,
        goal_sha256=request.goal_sha256,
        acceptance_contract_sha256=request.acceptance_contract_sha256,
        plan_revision_id=request.plan_revision_id,
        plan_sha256=request.plan_sha256,
    )


def _context_request(facts: ContextAuthoritySnapshot) -> ContextProjectionRequest:
    route = facts.route
    plan = facts.latest_plan
    return ContextProjectionRequest(
        execution_id=facts.execution_id,
        generation=facts.generation,
        b04_head_sequence=facts.b04_head_sequence,
        b04_head_transaction_sha256=facts.b04_head_transaction_sha256,
        session_id=facts.session_id,
        lease_id=facts.lease_id,
        lease_deadline_unix_ms=facts.lease_deadline_unix_ms,
        plan_revision_id=plan.plan_revision_id,
        plan_revision=plan.revision,
        plan_sha256=canonical_sha256(plan),
        active_plan_item_id=facts.active_plan_item_id,
        admission_request_sha256=facts.admission_request_sha256,
        goal_sha256=plan.goal_sha256,
        acceptance_contract_sha256=plan.acceptance_contract_sha256,
        capability_envelope_sha256=route.capability.capability_envelope_sha256,
        tool_catalog_sha256=route.capability.tool_catalog_sha256,
        provider_ref=route.provider_ref,
        model_option_ref=route.model_option_ref,
        reasoning_option_ref=route.reasoning_option_ref,
    )


def _fragment(ref: str, text: str) -> TrustedPromptFragment:
    content = {"instructions": text}
    return TrustedPromptFragment(
        fragment_ref=ref,
        content=content,
        content_sha256=canonical_sha256(content),
    )


def _fixture(
    tmp_path: Path,
    *,
    stack=None,
    duplicate_raw: bool = False,
    semantic_checkpoint: bool = False,
    early_compaction: bool = False,
    child_mars_evidence: bool = False,
):
    stack = _b05_stack(tmp_path) if stack is None else stack
    plan, fence = _active_plan(stack)
    execution_id, admission, lifecycle, *_rest = stack
    admission_snapshot = admission.read_admission_snapshot(execution_id)
    assert admission_snapshot is not None
    view = lifecycle.read_lifecycle_view(execution_id)
    store = TaskExecutionStore(tmp_path)
    registry = _registry(
        model_max_bytes=8_192 if child_mars_evidence else 2_048,
        secondary_model_max_bytes=4_096 if child_mars_evidence else 1_024,
    )
    projector = ArtifactIngressService(
        artifact_store=store,
        projector_registry=registry,
    )
    raw_payload = (
        (
            "verified research evidence about mars\n"
            if child_mars_evidence
            else "verified tool evidence\n"
        )
        + "x" * (200 * 1_024)
    ).encode()
    source_kind = (
        ArtifactSourceKind.CHILD_RESULT
        if child_mars_evidence
        else ArtifactSourceKind.TOOL_RESULT
    )
    owner = None
    if child_mars_evidence:
        hlc = "20260824T071530123457Z-000099"
        child_identity = AgentIdentity(
            agent_authority_namespace=plan.proposed_by.identity.agent_authority_namespace,
            agent_id=f"mars@{hlc}",
            agent_kind=AgentKind.CHILD,
            english_name_key="mars",
            durable_hlc_time=hlc,
        )
        owner = AgentExecutionOwner(
            task_execution_id=execution_id,
            identity=child_identity,
            parent_main_agent=plan.proposed_by.identity.as_ref(),
            assignment_id="assignment:test-1",
        )
    first_ingress = _ingress(
        raw_payload,
        execution_id=execution_id,
        source_kind=source_kind,
    ).model_copy(
        update={
            **({"owner": owner} if owner is not None else {}),
            "generation": view.generation,
            "created_sequence": view.head_sequence,
            "call_ref": "call:old",
            "attempt_ref": "attempt:old",
            "result_ref": "result:old",
            "provenance_ref": "provenance:old",
        }
    )
    bundles = [projector.ingest_and_project(first_ingress, raw_payload)]
    if duplicate_raw:
        second_ingress = first_ingress.model_copy(
            update={
                "call_ref": "call:recent",
                "attempt_ref": "attempt:recent",
                "result_ref": "result:recent",
                "terminal_state": ArtifactTerminalState.OUTCOME_UNKNOWN,
                "receipt_ref": "receipt:recent",
                "provenance_ref": "provenance:recent",
            }
        )
        bundles.append(projector.ingest_and_project(second_ingress, raw_payload))

    exchanges: list[AtomicContextExchange] = []
    for index, bundle in enumerate(bundles):
        unknown = (
            bundle.descriptor.terminal_state is ArtifactTerminalState.OUTCOME_UNKNOWN
        )
        exchanges.append(
            AtomicContextExchange(
                exchange_id=f"exchange:{index + 1}",
                exchange_kind=(
                    AtomicExchangeKind.CHILD
                    if child_mars_evidence
                    else AtomicExchangeKind.TOOL
                ),
                call_ref=bundle.descriptor.call_ref,
                call_sha256=hashlib.sha256(
                    bundle.descriptor.call_ref.encode()
                ).hexdigest(),
                result_ref=bundle.descriptor.result_ref,
                result_sha256=hashlib.sha256(
                    bundle.descriptor.result_ref.encode()
                ).hexdigest(),
                terminal_state=(
                    AtomicExchangeTerminalState.OUTCOME_UNKNOWN
                    if unknown
                    else AtomicExchangeTerminalState.SUCCEEDED
                ),
                raw_content_sha256=bundle.descriptor.artifact.sha256,
                projection_bundle=bundle,
                artifact_refs=bundle.lineage_artifact_refs,
                provenance_refs=(bundle.descriptor.provenance,),
                receipt_ref=bundle.descriptor.receipt_ref,
                closed_sequence=view.head_sequence - len(bundles) + index + 1,
            )
        )

    checkpoint = None
    compaction_revision = 0
    if semantic_checkpoint:
        compaction_revision = 1
        durable = RollingCompactionFacts(
            execution_id=execution_id,
            generation=view.generation,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            context_revision=12,
            checkpoint_revision=compaction_revision,
        )
        checkpoint = SemanticCheckpointBuilder(
            store=store,
        ).persist(
            durable,
            rolling_note=(
                "The model condensed the earlier call/result groups. "
                "Continue with the unresolved task work."
            ),
        )

    route = FrozenRouteSnapshot(
        route_topology_revision=4,
        settings_revision=8,
        admission_task_settings_sha256=(
            _large_budget_policy(settings_revision=8).admission_task_settings_sha256
        ),
        model_option_ref="model:test",
        reasoning_option_ref="reasoning:test",
        provider_ref="provider:test",
        private_route_fingerprint="1" * 64,
        credential_ref="credential.workbench.channel." + "a" * 32,
        credential_generation=2,
        configured_target_context_tokens=256_000,
        capability=CapabilityDisclosureSnapshot(
            capability_envelope_sha256="2" * 64,
            tool_catalog_sha256="3" * 64,
            disclosed_tool_refs=("tool:test",),
            disclosure_revision=6,
        ),
    )
    facts = ContextAuthoritySnapshot(
        source_authority_ref="authority:b07-test",
        execution_id=execution_id,
        generation=view.generation,
        b04_head_sequence=view.head_sequence,
        b04_head_transaction_sha256=view.head_transaction_sha256,
        session_id=fence.session_id,
        lease_id=fence.lease_id,
        lease_deadline_unix_ms=fence.lease_deadline_unix_ms,
        admission_request_sha256=admission_snapshot.request_sha256,
        latest_plan=plan,
        active_plan_item_id=plan.items[0].item_id,
        route=route,
        settings_revision=route.settings_revision,
        tool_policy_ref="tool-policy:test",
        tool_policy_sha256="4" * 64,
        projector_registry_sha256=registry.registry_sha256,
        system_policy=_fragment(
            "prompt:system", "Follow the registered system policy."
        ),
        task_policy=_fragment("prompt:task", "Complete the active durable PlanItem."),
        output_schema_ref="output-schema:test",
        output_schema_sha256="5" * 64,
        projection_schema_ref="projection-schema:final",
        projection_schema_sha256="6" * 64,
        registered_projection_ref="projection:registered",
        registered_projection_schema_sha256="7" * 64,
        context_projection_ref="projection:context",
        context_projection_schema_sha256="8" * 64,
        context_revision=12,
        compaction_revision=compaction_revision,
        semantic_checkpoint=checkpoint,
        atomic_exchanges=tuple(exchanges),
        artifact_refs=(bundles[0].descriptor.artifact,),
        provenance_refs=tuple(bundle.descriptor.provenance for bundle in bundles),
        budget_projection={"remaining_input_tokens": 80_000},
    )
    authority = _Authority(facts, store.data_root)
    return store, admission, authority, facts, admission_snapshot
