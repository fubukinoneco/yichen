from __future__ import annotations

import copy
import inspect
from pathlib import Path

import pytest
from pydantic import ValidationError

import core.yichen_llm_workbench.v2.main_agent as main_agent_module

from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    AgentExecutionOwner,
    AgentIdentity,
    AgentKind,
    ArtifactRef,
    PlanAcceptanceCoverage,
    StepOutcome,
    TaskLifecycleState,
    TaskPhase,
    TerminalDisposition,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    BarrierDomainEvidence,
    DomainEventRecord,
    DomainEventView,
    DomainMutationFact,
    LifecycleAuthorizationError,
    PerTaskMutationProposal,
)
from core.yichen_llm_workbench.v2.main_agent import (
    AcceptanceEvidenceProposal,
    AcceptanceLineageProof,
    B05DomainVerifier,
    CanonicalPromptInput,
    DecodedProviderProposal,
    FinalEvidenceVerification,
    MainAgentController,
    MainActivatedEventData,
    ModelSafeCanonicalTextRef,
    ModelSafeProviderPrompt,
    PromptProjectionRequest,
    PROVIDER_PROPOSAL_DECODED_EVENT,
    ProviderProposalDecodedEventData,
    RegisteredPromptProjection,
    TerminalProposal,
    TerminalProposedEventData,
    TerminalPolicyVerification,
    b05_event_registry,
    freeze_provider_prompt,
    pending_decoded_proposals,
    proposal_application_request,
    provider_step_allowed_proposal_kinds,
)
from core.yichen_llm_workbench.v2.planning import (
    B05_AUTHORITY_REF,
    B05CorruptionError,
    B05DormantError,
    B05EventCodec,
    B05ConflictError,
    PROPOSAL_APPLIED_EVENT,
    advance_fold_for_fact,
    basis_from_view,
    latest_plan_revision,
)
from core.yichen_llm_workbench.v2.steps import StepClosedEventData
from tests.yichen_llm_workbench.v2.test_planning import (
    NOW,
    _b05_stack,
    _origin,
    _refresh_fence,
)
from tests.yichen_llm_workbench.v2.semantic_fixtures import validated_active_plan


def _projection(
    ref: str,
    content: dict,
    request: PromptProjectionRequest,
) -> RegisteredPromptProjection:
    return RegisteredPromptProjection(
        source_authority_ref="registry:test",
        projection_ref=ref,
        projection_schema_sha256="1" * 64,
        execution_id=request.execution_id,
        generation=request.generation,
        b04_head_sequence=request.b04_head_sequence,
        b04_head_transaction_sha256=request.b04_head_transaction_sha256,
        plan_revision_id=request.plan_revision_id,
        plan_sha256=request.plan_sha256,
        request_sha256=canonical_sha256(request),
        content=content,
        content_sha256=canonical_sha256(content),
    )


def _artifact(ref: str = "artifact:test") -> ArtifactRef:
    return ArtifactRef(
        artifact_ref=ref,
        sha256="2" * 64,
        media_type="application/json",
        size_bytes=42,
    )


def _registered_content() -> dict:
    return {
        "schema_version": "1.0",
        "system_policy": {
            "instructions": "Follow the system policy.",
            "company_name": "Acme Research",
            "name": "Mars",
            "url": "https://example.com/research/mars",
        },
        "task_policy": {"instructions": "Complete the active plan item."},
        "disclosed_tool_refs": ["tool:test"],
        "tool_disclosure": {
            "disclosure_sha256": "5" * 64,
            "descriptors": [
                {
                    "descriptor_ref": "tool:test",
                    "name": "test_tool",
                    "description": "Execute the test tool.",
                    "input_schema": {
                        "$ref": "#/$defs/arguments",
                        "$defs": {
                            "arguments": {
                                "type": "object",
                                "properties": {},
                                "additionalProperties": False,
                            }
                        },
                    },
                }
            ],
        },
        "tool_policy": {"ref": "tool-policy:test", "sha256": "3" * 64},
        "output_schema": {"ref": "schema:test", "sha256": "4" * 64},
    }


def _context_content() -> dict:
    return {
        "schema_version": "1.0",
        "budget": {"remaining_input_tokens": 10_000},
        "semantic_checkpoint": None,
        "working_call_result_groups": [],
        "provenance_refs": [],
    }


def _prompt_request(
    *,
    plan,
    goal: str,
    acceptance: AcceptanceContract,
) -> PromptProjectionRequest:
    return PromptProjectionRequest(
        execution_id=plan.task_execution_id,
        generation=plan.generation_fence,
        b04_head_sequence=plan.committed_sequence,
        b04_head_transaction_sha256="a" * 64,
        lease_id="lease:semantic-prompt",
        admission_request_sha256="b" * 64,
        goal_sha256=canonical_sha256(goal),
        acceptance_contract_sha256=canonical_sha256(acceptance),
        plan_revision_id=plan.plan_revision_id,
        plan_sha256=canonical_sha256(plan),
    )


def _prompt_semantic_fixture(
    *,
    goal: str = "Produce a model-safe provider prompt.",
    acceptance: AcceptanceContract | None = None,
):
    frozen_acceptance = acceptance or AcceptanceContract(
        summary="Preserve only canonical model-visible task material.",
        criteria=("The provider prompt contains no private control identity.",),
    )
    plan = validated_active_plan(
        execution_id="task:main-agent-prompt-semantic",
        generation=1,
        committed_sequence=1,
        goal=goal,
        acceptance=frozen_acceptance,
        plan_revision_id="plan:main-agent-prompt-semantic",
        item_id="agent-loop-item-main-agent-prompt-semantic",
        reason="Build the provider prompt from canonical task material.",
        objective=goal,
    )
    return goal, frozen_acceptance, plan, _prompt_request(
        plan=plan,
        goal=goal,
        acceptance=frozen_acceptance,
    )


class _EvidenceLineage:
    def verify_final_evidence(self, *, execution_id, generation, plan, state, terminal):
        closed = tuple(
            item.body
            for item in state.decoded_events
            if isinstance(item.body, StepClosedEventData)
        )
        proofs = []
        for coverage in plan.acceptance_coverage:
            completed = tuple(
                item_id
                for item_id in coverage.plan_item_ids
                if next(
                    item for item in plan.items if item.item_id == item_id
                ).state.value
                == "completed"
            ) or ("forged-plan-item",)
            matching_steps = tuple(
                item for item in closed if item.active_plan_item_id in completed
            )
            proofs.append(
                AcceptanceLineageProof(
                    acceptance_criterion_sha256=coverage.acceptance_criterion_sha256,
                    completed_plan_item_ids=completed,
                    closed_step_ids=tuple(item.step.step_id for item in matching_steps)
                    or ("forged-step",),
                    artifact_refs=tuple(
                        artifact
                        for item in matching_steps
                        for artifact in item.evidence_refs
                    )
                    or terminal.overall_evidence_refs,
                )
            )
        verified = tuple(
            {
                canonical_sha256(item): item
                for review in terminal.acceptance_review
                for item in review.evidence_refs
            }.values()
        )
        values = {
            "schema_version": "1.0",
            "verifier_ref": "b07:test-final-lineage",
            "execution_id": execution_id,
            "generation": generation,
            "plan_revision_id": plan.plan_revision_id,
            "plan_sha256": canonical_sha256(plan),
            "terminal_proposal_sha256": canonical_sha256(terminal),
            "acceptance_proofs": tuple(proofs),
            "verified_artifact_refs": verified,
        }
        digest_payload = {
            **values,
            "acceptance_proofs": [item.model_dump(mode="json") for item in proofs],
            "verified_artifact_refs": [
                item.model_dump(mode="json") for item in verified
            ],
        }
        return FinalEvidenceVerification(
            **values,
            verification_sha256=canonical_sha256(digest_payload),
        )


class _TerminalPolicy:
    def verify_terminal_policy(self, *, execution_id, acceptance, terminal, evidence):
        del acceptance, evidence
        values = {
            "schema_version": "1.0",
            "verifier_ref": "policy:test-terminal",
            "execution_id": execution_id,
            "terminal_proposal_sha256": canonical_sha256(terminal),
            "self_review_verified": True,
            "forbidden_outcomes_absent": True,
            "disposition_allowed": True,
        }
        return TerminalPolicyVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


def _terminal(task, evidence: ArtifactRef) -> TerminalProposal:
    return TerminalProposal(
        disposition=TerminalDisposition.COMPLETED,
        summary="All frozen acceptance conditions have durable evidence.",
        acceptance_review=tuple(
            AcceptanceEvidenceProposal(
                acceptance_criterion_sha256=canonical_sha256(criterion),
                evidence_refs=(evidence,),
                review_note="Evidence was checked against the frozen criterion.",
            )
            for criterion in task.acceptance_contract.criteria
        ),
        overall_evidence_refs=(evidence,),
        self_review="The result was checked for coverage and forbidden outcomes.",
    )


def _main_controller(stack, **overrides):
    (
        _execution_id,
        admission,
        lifecycle,
        leases,
        _scheduler,
        _fence,
        codec,
        planning,
    ) = stack
    values = {
        "admission": admission,
        "domain_reader": lifecycle,
        "writer": leases,
        "codec": codec,
        "planning": planning,
        "steps": None,
        "consultation": None,
        "finalization": lifecycle,
        "proposal_decoder": None,
        "prompt_registry": None,
        "prompt_context": None,
        "evidence_lineage": None,
        "terminal_policy": None,
    }
    values.update(overrides)
    return MainAgentController(
        **values,
    )


def _mutated_record(record: DomainEventRecord, mutator) -> DomainEventRecord:
    payload = copy.deepcopy(record.model_dump(mode="json")["payload"])
    mutator(payload)
    if payload.get("schema_version") == "1.0":
        payload["event_sha256"] = canonical_sha256(
            {key: value for key, value in payload.items() if key != "event_sha256"}
        )
    return record.model_copy(
        update={"payload": payload, "payload_sha256": canonical_sha256(payload)}
    )


def test_prompt_allowlist_ignores_ui_identity_and_rejects_extra_fields() -> None:
    goal, acceptance, plan, request = _prompt_semantic_fixture()
    prompt_input = CanonicalPromptInput(
        canonical_goal=goal,
        acceptance_contract=acceptance,
        registered_projection=_projection(
            "projection:registered", _registered_content(), request
        ),
        plan_revision=plan,
        context_projection=_projection(
            "projection:context", _context_content(), request
        ),
        evidence_refs=(_artifact(),),
    )
    first = freeze_provider_prompt(prompt_input)
    ui_before = {"title_excerpt": "Old title", "name": "Old name", "locale": "zh-CN"}
    ui_after = {"title_excerpt": "New title", "name": "New name", "locale": "en"}
    assert ui_before != ui_after
    assert freeze_provider_prompt(prompt_input).prompt_sha256 == first.prompt_sha256
    with pytest.raises(ValidationError, match="plan control binding"):
        first.model_copy(update={"plan_sha256": "f" * 64})
    with pytest.raises(ValidationError, match="goal/acceptance/plan"):
        CanonicalPromptInput(
            canonical_goal="A forged second goal.",
            acceptance_contract=prompt_input.acceptance_contract,
            registered_projection=prompt_input.registered_projection,
            plan_revision=prompt_input.plan_revision,
            context_projection=prompt_input.context_projection,
            evidence_refs=prompt_input.evidence_refs,
        )
    parsed = ModelSafeProviderPrompt.model_validate_json(first.serialized_prompt_utf8)
    assert parsed.registered_projection.system_policy["company_name"] == "Acme Research"
    assert parsed.registered_projection.system_policy["name"] == "Mars"
    assert (
        parsed.registered_projection.system_policy["url"]
        == "https://example.com/research/mars"
    )
    leaking_content = _registered_content()
    leaking_content["system_policy"] = {
        "company_name": plan.proposed_by.identity.agent_id,
    }
    with pytest.raises(ValueError, match="private control or Agent identity"):
        freeze_provider_prompt(
            CanonicalPromptInput(
                canonical_goal=goal,
                acceptance_contract=acceptance,
                registered_projection=_projection(
                    "projection:registered", leaking_content, request
                ),
                plan_revision=plan,
                context_projection=prompt_input.context_projection,
                evidence_refs=prompt_input.evidence_refs,
            )
        )
    for forbidden in ("title_excerpt", "agent_name", "locale"):
        with pytest.raises(ValidationError):
            CanonicalPromptInput.model_validate(
                {**prompt_input.model_dump(mode="json"), forbidden: "ui-only"}
            )
        with pytest.raises(ValidationError):
            RegisteredPromptProjection.model_validate(
                {
                    **prompt_input.registered_projection.model_dump(mode="json"),
                    "content": {"nested": {forbidden: "ui-only"}},
                    "content_sha256": canonical_sha256(
                        {"nested": {forbidden: "ui-only"}}
                    ),
                }
            )


def test_sparse_context_projection_preserves_model_defaults() -> None:
    goal, acceptance, plan, request = _prompt_semantic_fixture()
    frozen = freeze_provider_prompt(
        CanonicalPromptInput(
            canonical_goal=goal,
            acceptance_contract=acceptance,
            registered_projection=_projection(
                "projection:registered", _registered_content(), request
            ),
            plan_revision=plan,
            context_projection=_projection(
                "projection:context", _context_content(), request
            ),
        )
    )

    context = ModelSafeProviderPrompt.model_validate_json(
        frozen.serialized_prompt_utf8
    ).context_projection
    assert context is not None
    assert context.child_assignments == ()
    assert context.working_call_result_groups == ()
    assert context.provenance_refs == ()


def test_invalid_sparse_context_projection_is_typed_validated() -> None:
    goal, acceptance, plan, request = _prompt_semantic_fixture()
    context_content = _context_content()
    context_content["budget"] = "not-an-object"

    with pytest.raises(ValidationError) as exc_info:
        freeze_provider_prompt(
            CanonicalPromptInput(
                canonical_goal=goal,
                acceptance_contract=acceptance,
                registered_projection=_projection(
                    "projection:registered", _registered_content(), request
                ),
                plan_revision=plan,
                context_projection=_projection(
                    "projection:context", context_content, request
                ),
            )
        )

    assert exc_info.value.errors()[0]["loc"] == ("budget",)


def test_private_control_rejection_records_only_safe_match_coordinates(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    goal, acceptance, plan, request = _prompt_semantic_fixture()
    short_private = plan.proposed_by.identity.english_name_key
    long_private = plan.proposed_by.identity.agent_id
    captured: list[tuple[str, int]] = []
    monkeypatch.setattr(
        main_agent_module,
        "record_probe_metric",
        lambda operation, *, duration_ns=0, units=0: captured.append(
            (operation, units)
        ),
    )
    content = _registered_content()
    content["system_policy"] = {
        "dynamic_outer": {
            "dynamic_inner": [
                {"dynamic_value": long_private},
            ],
        },
    }

    with pytest.raises(ValueError, match="private control or Agent identity"):
        freeze_provider_prompt(
            CanonicalPromptInput(
                canonical_goal=goal,
                acceptance_contract=acceptance,
                registered_projection=_projection(
                    "projection:registered", content, request
                ),
                plan_revision=plan,
                context_projection=_projection(
                    "projection:context", _context_content(), request
                ),
            )
        )

    assert captured == [
        (
            "provider.private-path.p001."
            "registered_projection.system_policy.k0.k0.i0.k0",
            6,
        ),
        (
            f"provider.private-signature.agent-identity.exact.n{len(long_private)}",
            len(long_private),
        ),
    ]
    serialized_diagnostics = str(captured)
    assert short_private not in serialized_diagnostics
    assert long_private not in serialized_diagnostics
    assert "dynamic_outer" not in serialized_diagnostics
    assert "dynamic_inner" not in serialized_diagnostics
    assert "dynamic_value" not in serialized_diagnostics


def test_public_tool_description_matching_name_key_is_not_private_identity() -> None:
    goal, acceptance, plan, request = _prompt_semantic_fixture()
    content = _registered_content()
    description = f"Ordinary catalog description: {plan.proposed_by.identity.english_name_key}."
    content["tool_disclosure"]["descriptors"][0]["description"] = description
    frozen = freeze_provider_prompt(CanonicalPromptInput(
        canonical_goal=goal,
        acceptance_contract=acceptance,
        registered_projection=_projection("projection:registered", content, request),
        plan_revision=plan,
    ))
    assert description in frozen.serialized_prompt_utf8
    assert '"english_name_key"' not in frozen.serialized_prompt_utf8
    assert plan.proposed_by.identity.agent_id not in frozen.serialized_prompt_utf8
    content["tool_disclosure"]["descriptors"][0]["english_name_key"] = (
        plan.proposed_by.identity.english_name_key
    )
    with pytest.raises(ValueError):
        freeze_provider_prompt(CanonicalPromptInput(
            canonical_goal=goal,
            acceptance_contract=acceptance,
            registered_projection=_projection("projection:registered", content, request),
            plan_revision=plan,
        ))


def test_prompt_scopes_authenticated_beichen_consultation_to_autonomous_loop() -> None:
    goal, acceptance, plan, request = _prompt_semantic_fixture()

    def prompt_for(*, allowed: bool) -> ModelSafeProviderPrompt:
        return ModelSafeProviderPrompt.model_validate_json(
            freeze_provider_prompt(
                CanonicalPromptInput(
                    canonical_goal=goal,
                    acceptance_contract=acceptance,
                    registered_projection=_projection(
                        "projection:registered", _registered_content(), request
                    ),
                    plan_revision=plan,
                    authenticated_beichen_consultation_allowed=allowed,
                )
            ).serialized_prompt_utf8
        )

    authorized = prompt_for(allowed=True)
    assert authorized.step_directive.consultation_origin_authorized
    assert provider_step_allowed_proposal_kinds(authorized.step_directive) == (
        "progress",
        "terminal",
        "consultation",
    )
    ordinary = prompt_for(allowed=False)
    assert not ordinary.step_directive.consultation_origin_authorized
    assert provider_step_allowed_proposal_kinds(ordinary.step_directive) == (
        "progress",
        "terminal",
    )


def test_model_safe_plan_references_all_repeated_canonical_text_once() -> None:
    _base_goal, _base_acceptance, base_plan, _base_request = (
        _prompt_semantic_fixture()
    )
    goal = "Canonical long goal: " + "g" * 4_096
    summary = "Canonical acceptance summary: " + "s" * 1_024
    criteria = tuple(
        f"Canonical criterion {index:03d}: " + "c" * 160 for index in range(256)
    )
    acceptance = AcceptanceContract(
        summary=summary,
        criteria=criteria,
        forbidden_outcomes=("Do not invent completion evidence.",),
    )
    item = base_plan.items[0].model_copy(
        update={
            "objective": goal,
            "acceptance_criteria": criteria[:128],
        }
    )
    plan = base_plan.model_copy(
        update={
            "reason": summary,
            "goal_sha256": canonical_sha256(goal),
            "acceptance_contract_sha256": canonical_sha256(acceptance),
            "items": (item, *base_plan.items[1:]),
            "acceptance_coverage": tuple(
                PlanAcceptanceCoverage(
                    acceptance_criterion_sha256=canonical_sha256(criterion),
                    plan_item_ids=(item.item_id,),
                    evidence_requirement_ids=(),
                )
                for criterion in criteria
            ),
            "stop_conditions": (criteria[128],),
        }
    )
    request = _prompt_request(
        plan=plan,
        goal=goal,
        acceptance=acceptance,
    )
    frozen = freeze_provider_prompt(
        CanonicalPromptInput(
            canonical_goal=goal,
            acceptance_contract=acceptance,
            registered_projection=_projection(
                "projection:registered", _registered_content(), request
            ),
            plan_revision=plan,
            context_projection=_projection(
                "projection:context", _context_content(), request
            ),
        )
    )
    serialized = frozen.serialized_prompt_utf8
    projected = ModelSafeProviderPrompt.model_validate_json(serialized)
    assert serialized.count(goal) == 1
    assert serialized.count(summary) == 1
    assert all(serialized.count(criterion) == 1 for criterion in criteria)
    assert projected.plan.source_plan_sha256 == canonical_sha256(plan)
    assert isinstance(projected.plan.reason, ModelSafeCanonicalTextRef)
    assert isinstance(projected.plan.items[0].objective, ModelSafeCanonicalTextRef)
    assert all(
        isinstance(criterion, ModelSafeCanonicalTextRef)
        for criterion in projected.plan.items[0].acceptance_criteria
    )
    for forbidden in (
        "task_execution_id",
        "proposed_by",
        "generation_fence",
        "committed_by_controller",
        "committed_sequence",
        "committed_at_unix_ms",
        "english_name_key",
        "agent_id",
    ):
        assert f'"{forbidden}"' not in serialized


def test_main_name_matching_orion_business_text_is_not_identity_leak() -> None:
    goal = "Research orion as a normal astronomical subject."
    _goal, acceptance, base_plan, _request = _prompt_semantic_fixture(goal=goal)
    execution_id = base_plan.task_execution_id
    hlc = "20260824T071530123456Z-000099"
    identity = AgentIdentity(
        agent_authority_namespace=base_plan.proposed_by.identity.agent_authority_namespace,
        agent_id=f"orion@{hlc}",
        agent_kind=AgentKind.MAIN,
        english_name_key="orion",
        durable_hlc_time=hlc,
    )
    item = base_plan.items[0].model_copy(update={"objective": goal})
    plan = base_plan.model_copy(
        update={
            "proposed_by": AgentExecutionOwner(
                task_execution_id=execution_id,
                identity=identity,
            ),
            "goal_sha256": canonical_sha256(goal),
            "items": (item, *base_plan.items[1:]),
        }
    )
    request = _prompt_request(
        plan=plan,
        goal=goal,
        acceptance=acceptance,
    )
    frozen = freeze_provider_prompt(
        CanonicalPromptInput(
            canonical_goal=goal,
            acceptance_contract=acceptance,
            registered_projection=_projection(
                "projection:registered", _registered_content(), request
            ),
            plan_revision=plan,
            context_projection=_projection(
                "projection:context", _context_content(), request
            ),
        )
    )
    assert frozen.serialized_prompt_utf8.count("orion") == 1
    assert identity.agent_id not in frozen.serialized_prompt_utf8
    assert '"agent_id"' not in frozen.serialized_prompt_utf8


@pytest.mark.parametrize(
    "unsafe",
    [
        {"agent_id": "agent:private"},
        {"agent_name": "private-agent-name"},
        {"source_authority": "controller:b04"},
        {"execution_id": "task:private"},
        {"session_id": "session:private"},
        {"lease_id": "lease:private"},
        {"credential_generation": 7},
        {"private_route_fingerprint_sha256": "a" * 64},
        {"authorization": "Bearer private-token"},
        {"secret": "private-secret"},
        {"note": r"C:\Users\private\secret.txt"},
        {"note": r"\\server\private\secret.txt"},
        {"note": "/workspace/private/secret.txt"},
    ],
)
def test_registered_model_material_recursively_rejects_private_control(
    unsafe: dict,
) -> None:
    request = PromptProjectionRequest(
        execution_id="task:test",
        generation=1,
        b04_head_sequence=1,
        b04_head_transaction_sha256="1" * 64,
        lease_id="lease:test",
        admission_request_sha256="2" * 64,
        goal_sha256="3" * 64,
        acceptance_contract_sha256="4" * 64,
        plan_revision_id="plan:test",
        plan_sha256="5" * 64,
    )
    content = _registered_content()
    content["system_policy"] = {
        **content["system_policy"],
        "nested": unsafe,
    }
    with pytest.raises(ValidationError, match="forbidden metadata|secret|filesystem"):
        _projection("projection:registered", content, request)


@pytest.mark.parametrize(
    "mutation",
    [
        lambda payload: payload.update(
            {"event_type": "b05.unknown.event", "schema_version": "1.0"}
        ),
        lambda payload: payload.update({"schema_version": "9.0"}),
        lambda payload: payload.update({"aggregate_revision": 9}),
        lambda payload: payload.update({"previous_event_sha256": "f" * 64}),
        lambda payload: payload["basis"].update({"generation": 99}),
        lambda payload: payload["basis"].update({"previous_head_sequence": 99}),
    ],
)
def test_codec_fails_closed_on_unknown_version_chain_revision_and_basis(
    tmp_path: Path, mutation
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, codec, planning = (
        stack
    )
    planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-plan",
        occurred_at_unix_ms=NOW,
    )
    stream = lifecycle.read_domain_events(execution_id, event_types=None)
    record = next(item for item in stream.events if item.event_type.startswith("b05."))
    mutated = _mutated_record(record, mutation)
    if mutated.payload.get("event_type") != mutated.event_type:
        mutated = mutated.model_copy(
            update={"event_type": mutated.payload["event_type"]}
        )
    with pytest.raises(B05CorruptionError):
        codec.fold(
            DomainEventView(
                execution_id=execution_id,
                head_sequence=stream.head_sequence,
                head_transaction_sha256=stream.head_transaction_sha256,
                generation=stream.generation,
                events=(mutated,),
            )
        )


def test_activate_is_fenced_replayable_and_controller_has_no_chat_surface(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    (
        execution_id,
        _admission,
        _lifecycle,
        _leases,
        _scheduler,
        fence,
        _codec,
        _planning,
    ) = stack
    controller = _main_controller(stack)
    activated = controller.activate(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="activate-main",
        occurred_at_unix_ms=NOW,
    )
    assert activated.generation == fence.generation
    assert (
        controller.activate(
            execution_id,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="activate-main",
            occurred_at_unix_ms=NOW + 1,
        )
        == activated
    )
    for absent in (
        "chat",
        "followup",
        "steer",
        "pause",
        "send_message",
        "create_child_consultation",
    ):
        assert not hasattr(controller, absent)


def test_zero_step_run_is_dormant_without_any_direct_model_side_effect(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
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
    planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-plan",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller = _main_controller(stack)
    with pytest.raises(B05DormantError, match="planning/Step controllers"):
        controller.run_until_yield(
            execution_id,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="run-without-step-adapter",
            occurred_at_unix_ms=NOW,
        )
    assert set(inspect.signature(controller.run_until_yield).parameters) == {
        "execution_id",
        "lease_fence",
        "lease_owner_ref",
        "command_id",
        "occurred_at_unix_ms",
        "max_controller_cycles",
    }
    source = inspect.getsource(type(controller))
    assert "ProposalModelPort" not in source
    assert ".propose(" not in source


def test_domain_verifier_rejects_first_event_owner_conflict(tmp_path: Path) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, _leases, _scheduler, fence, codec, planning = (
        stack
    )
    planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-plan",
        occurred_at_unix_ms=NOW,
    )
    view = lifecycle.read_lifecycle_view(execution_id)
    fence = _refresh_fence(view, fence)
    state = codec.read_fold(lifecycle, execution_id)
    body = MainActivatedEventData(
        execution_id=execution_id,
        admission_request_sha256="3" * 64,
        goal_sha256=canonical_sha256(view.task_execution.goal),
        acceptance_contract_sha256=canonical_sha256(
            view.task_execution.acceptance_contract
        ),
        generation=view.generation,
        session_id=fence.session_id,
        lease_id=fence.lease_id,
        b04_head_sequence=view.head_sequence,
        b04_head_transaction_sha256=view.head_transaction_sha256,
        main_agent_owner_sha256=canonical_sha256(
            view.task_execution.main_agent_identity.as_ref()
        ),
    )
    semantic = canonical_sha256({"operation": "malicious-owner"})
    fact = codec.make_fact(
        event_type="b05.main.activated",
        body=body,
        command_id="malicious-owner",
        command_payload_sha256=semantic,
        basis=basis_from_view(view, fence),
        previous_state=state,
    )
    payload = copy.deepcopy(fact.model_dump(mode="json")["payload"])
    payload["basis"]["main_agent_owner_sha256"] = "e" * 64
    payload["event_sha256"] = canonical_sha256(
        {key: value for key, value in payload.items() if key != "event_sha256"}
    )
    malicious = DomainMutationFact(
        event_type=fact.event_type,
        payload=payload,
    )
    proposal = PerTaskMutationProposal(
        authority_ref=B05_AUTHORITY_REF,
        operation="b05.main.activate",
        task_phase=TaskPhase.PLANNING,
        facts=(malicious,),
        occurred_at_unix_ms=NOW,
    )
    assert not B05DomainVerifier(reader=lifecycle, codec=codec)(proposal, view)


def test_domain_verifier_rejects_progress_not_bound_to_actual_predecessor(
    tmp_path: Path,
) -> None:
    from tests.yichen_llm_workbench.v2.test_steps import (
        _ClosureVerifier,
        _ProgressBudget,
        _ProgressPolicy,
        _Provider,
        _Revocation,
        _active_plan,
        _effect_stack,
        _progress,
        _provider_completed_step,
        _step_controller,
    )

    stack, _provider_sink, _tool_sink = _effect_stack(
        tmp_path, wall_clock=lambda: NOW
    )
    execution_id, _admission, lifecycle, leases, _scheduler, _old, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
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
        prefix="forged-progress-predecessor",
    )
    view = lifecycle.read_lifecycle_view(execution_id)
    state = codec.read_fold(lifecycle, execution_id)

    class _CapturedMutation(BaseException):
        pass

    class _CaptureWriter:
        captured = None

        def apply_fenced_domain_mutation(self, *args, **kwargs):
            self.captured = kwargs["proposal"]
            raise _CapturedMutation

    capture = _CaptureWriter()
    controller._writer = capture
    with pytest.raises(_CapturedMutation):
        controller.close_step(
            prepared,
            outcome=StepOutcome.COMPLETED,
            proposal=_progress(),
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="capture-progress-transition",
            occurred_at_unix_ms=NOW,
        )
    assert capture.captured is not None
    verifier = lifecycle._domain_mutation_verifiers[controller._authority_ref]
    assert verifier(capture.captured, view)

    def forge_progress(*, id_value=None, sha_value=None, revision_value=None):
        forged_facts = []
        forged_state = state
        for fact in capture.captured.facts:
            payload = copy.deepcopy(fact.model_dump(mode="json")["payload"])
            if fact.event_type == "b05.progress.committed":
                progress_body = payload["body"].get("details", payload["body"])
                if id_value is not None:
                    progress_body["predecessor_plan_revision_id"] = id_value
                    progress_body["continuation"]["plan_revision_id"] = id_value
                if sha_value is not None:
                    progress_body["predecessor_plan_sha256"] = sha_value
                if revision_value is not None:
                    progress_body["predecessor_plan_revision"] = revision_value
                payload["body_sha256"] = canonical_sha256(payload["body"])
            payload["previous_event_sha256"] = forged_state.head_event_sha256
            payload["event_sha256"] = canonical_sha256(
                {key: value for key, value in payload.items() if key != "event_sha256"}
            )
            forged_fact = DomainMutationFact(
                event_type=fact.event_type,
                payload=payload,
                artifact_refs=fact.artifact_refs,
            )
            forged_facts.append(forged_fact)
            forged_state = advance_fold_for_fact(
                forged_state,
                forged_fact,
                generation=view.generation,
            )
        return capture.captured.model_copy(update={"facts": tuple(forged_facts)})

    assert not verifier(
        forge_progress(id_value="plan-forged-predecessor"),
        view,
    )
    assert not verifier(forge_progress(sha_value="f" * 64), view)
    assert not verifier(
        forge_progress(revision_value=active.revision + 7),
        view,
    )


@pytest.mark.parametrize("conflicting_second_decode", (False, True))
def test_domain_verifier_rejects_multiple_decodes_in_one_mutation(
    tmp_path: Path,
    conflicting_second_decode: bool,
) -> None:
    from tests.yichen_llm_workbench.v2.test_steps import (
        _Provider,
        _Revocation,
        _active_plan,
        _effect_stack,
        _progress,
        _step_controller,
    )

    stack, _provider_sink, _tool_sink = _effect_stack(
        tmp_path, wall_clock=lambda: NOW
    )
    execution_id, _admission, lifecycle, leases, _scheduler, _old, codec, _planning = (
        stack
    )
    active, fence = _active_plan(stack)
    controller = _step_controller(
        stack,
        provider=_Provider(),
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
        command_id="prepare-multiple-decode-source",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    controller.provider_intent(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="intent-multiple-decode-source",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    provider_cursor = controller.reconcile_or_dispatch_provider(
        prepared,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="result-multiple-decode-source",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)

    def decoded_body(summary: str) -> ProviderProposalDecodedEventData:
        proposed = _progress().model_copy(update={"summary": summary})
        unsigned = {
            "schema_version": "1.0",
            "step_id": prepared.step.step_id,
            "provider_attempt_id": provider_cursor.attempt_id,
            "provider_receipt_ref": provider_cursor.receipt_ref,
            "provider_result_sha256": provider_cursor.result_sha256,
            "frozen_step_sha256": prepared.frozen_snapshot_sha256,
            "prompt_sha256": prepared.projection.exact_serialized_bytes_sha256,
            "proposal": proposed.model_dump(mode="json"),
            "progress": proposed.model_dump(mode="json"),
            "step_outcome": StepOutcome.COMPLETED.value,
            "decoder_ref": "decoder:test-multiple-decodes",
        }
        decoded = DecodedProviderProposal(
            step_id=prepared.step.step_id,
            provider_attempt_id=provider_cursor.attempt_id,
            provider_receipt_ref=provider_cursor.receipt_ref,
            provider_result_sha256=provider_cursor.result_sha256,
            frozen_step_sha256=prepared.frozen_snapshot_sha256,
            prompt_sha256=prepared.projection.exact_serialized_bytes_sha256,
            proposal=proposed,
            progress=proposed,
            step_outcome=StepOutcome.COMPLETED,
            decoder_ref="decoder:test-multiple-decodes",
            decode_sha256=canonical_sha256(unsigned),
        )
        return ProviderProposalDecodedEventData(
            proposal_id=(
                "proposal-"
                + canonical_sha256(
                    [
                        decoded.step_id,
                        decoded.provider_attempt_id,
                        decoded.decode_sha256,
                    ]
                )[:48]
            ),
            proposal_sha256=canonical_sha256(proposed),
            source_step_id=decoded.step_id,
            source_attempt_id=decoded.provider_attempt_id,
            decoded=decoded,
        )

    first_body = decoded_body("First typed proposal for one provider result.")
    second_body = (
        decoded_body("Conflicting typed proposal for the same provider result.")
        if conflicting_second_decode
        else first_body
    )
    semantic = canonical_sha256(
        {
            "operation": "decode_provider_result",
            "step_id": prepared.step.step_id,
            "attempt_id": provider_cursor.attempt_id,
            "result_sha256": provider_cursor.result_sha256,
        }
    )
    state = codec.read_fold(lifecycle, execution_id)
    current = lifecycle.read_lifecycle_view(execution_id)
    basis = basis_from_view(current, fence)
    first_fact = codec.make_fact(
        event_type=PROVIDER_PROPOSAL_DECODED_EVENT,
        body=first_body,
        command_id="malicious-multiple-decode",
        command_payload_sha256=semantic,
        basis=basis,
        previous_state=state,
    )
    next_state = advance_fold_for_fact(
        state,
        first_fact,
        generation=current.generation,
    )
    second_fact = codec.make_fact(
        event_type=PROVIDER_PROPOSAL_DECODED_EVENT,
        body=second_body,
        command_id="malicious-multiple-decode",
        command_payload_sha256=semantic,
        basis=basis,
        previous_state=next_state,
    )
    with pytest.raises(LifecycleAuthorizationError):
        leases.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=current.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="malicious-multiple-decode",
            proposal=PerTaskMutationProposal(
                authority_ref=B05_AUTHORITY_REF,
                operation=PROVIDER_PROPOSAL_DECODED_EVENT,
                task_phase=TaskPhase.REVIEWING,
                facts=(first_fact, second_fact),
                occurred_at_unix_ms=NOW,
            ),
            observed_wall_clock_unix_ms=NOW,
        )
    assert not any(
        item.record.event_type == PROVIDER_PROPOSAL_DECODED_EVENT
        for item in codec.read_fold(lifecycle, execution_id).decoded_events
    )


def test_zero_step_and_forged_artifact_cannot_enter_finalizing(
    tmp_path: Path,
) -> None:
    stack = _b05_stack(tmp_path)
    execution_id, _admission, lifecycle, leases, _scheduler, fence, codec, planning = (
        stack
    )
    plan = planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-plan",
        occurred_at_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    terminal = _terminal(
        lifecycle.read_lifecycle_view(execution_id).task_execution,
        _artifact("artifact:forged-final"),
    )
    current = lifecycle.read_lifecycle_view(execution_id)
    state = codec.read_fold(lifecycle, execution_id)
    evidence = _EvidenceLineage().verify_final_evidence(
        execution_id=execution_id,
        generation=current.generation,
        plan=plan,
        state=state,
        terminal=terminal,
    )
    policy = _TerminalPolicy().verify_terminal_policy(
        execution_id=execution_id,
        acceptance=current.task_execution.acceptance_contract,
        terminal=terminal,
        evidence=evidence,
    )
    body = TerminalProposedEventData(
        proposal=terminal,
        proposal_sha256=canonical_sha256(terminal),
        plan_revision_id=plan.plan_revision_id,
        plan_sha256=canonical_sha256(plan),
        generation=current.generation,
        evidence_set_sha256=canonical_sha256(
            [item.model_dump(mode="json") for item in terminal.overall_evidence_refs]
        ),
        lineage_verification=evidence,
        terminal_policy_verification=policy,
        lineage_verification_sha256=evidence.verification_sha256,
        terminal_policy_sha256=policy.verification_sha256,
    )
    forged_fact = codec.make_fact(
        event_type="b05.terminal.proposed",
        body=body,
        command_id="direct-forged-terminal",
        command_payload_sha256=canonical_sha256("direct-forged-terminal"),
        basis=basis_from_view(current, fence),
        previous_state=state,
        artifact_refs=terminal.overall_evidence_refs,
    )
    with pytest.raises(LifecycleAuthorizationError):
        leases.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=current.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="direct-forged-terminal",
            proposal=PerTaskMutationProposal(
                authority_ref=B05_AUTHORITY_REF,
                operation="b05.finalization.forged",
                task_phase=TaskPhase.RECONCILING,
                facts=(forged_fact,),
                occurred_at_unix_ms=NOW,
            ),
            observed_wall_clock_unix_ms=NOW,
        )
    controller = _main_controller(
        stack,
        evidence_lineage=_EvidenceLineage(),
        terminal_policy=_TerminalPolicy(),
    )
    with pytest.raises(B05ConflictError, match="zero-Step"):
        controller.request_finalization(
            execution_id,
            terminal,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="finalize-blocked",
            occurred_at_unix_ms=NOW,
        )
    assert (
        lifecycle.read_lifecycle_view(execution_id).task_execution.lifecycle_state.value
        == "active"
    )


@pytest.mark.parametrize(
    "proposal_kind",
    ("consultation", "terminal"),
)
def test_decoded_proposal_survives_process_death_after_step_close(
    tmp_path: Path,
    proposal_kind: str,
) -> None:
    from tests.yichen_llm_workbench.v2.test_consultation import _controller, _draft
    from tests.yichen_llm_workbench.v2.test_steps import (
        _ClosureVerifier,
        _ProgressBudget,
        _ProgressPolicy,
        _Provider,
        _Revocation,
        _active_plan,
        _effect_stack,
        _evidence,
        _progress,
        _step_controller,
    )

    barrier_verifiers = (
        {
            domain: (
                lambda evidence, view: evidence.task_execution_id == view.execution_id
            )
            for domain in ("child", "tool")
        }
        if proposal_kind == "terminal"
        else None
    )
    stack, _provider_sink, _tool_sink = _effect_stack(
        tmp_path,
        barrier_verifiers=barrier_verifiers,
        origin=_origin(beichen=proposal_kind == "consultation"),
        wall_clock=lambda: NOW,
    )
    execution_id, _admission, lifecycle, leases, _scheduler, _old, codec, planning = (
        stack
    )
    active, fence = _active_plan(stack)

    def prepared_provider_result(plan, current_fence, label):
        provider = _Provider()
        step_controller = _step_controller(
            stack,
            provider=provider,
            revocation=_Revocation(),
            effect_start=leases,
            closure_verifier=_ClosureVerifier(),
            progress_policy=_ProgressPolicy(controller_item_state="ready"),
            progress_budget=_ProgressBudget(),
        )
        active_item_id = next(
            item.item_id for item in plan.items if item.state.value == "active"
        )
        prepared = step_controller.prepare_step(
            execution_id,
            plan_item_ref=active_item_id,
            lease_fence=current_fence,
            lease_owner_ref="worker-1",
            command_id=f"prepare-{label}",
            occurred_at_unix_ms=NOW,
        )
        current_fence = _refresh_fence(
            lifecycle.read_lifecycle_view(execution_id), current_fence
        )
        step_controller.provider_intent(
            prepared,
            lease_fence=current_fence,
            lease_owner_ref="worker-1",
            command_id=f"intent-{label}",
            occurred_at_unix_ms=NOW,
        )
        current_fence = _refresh_fence(
            lifecycle.read_lifecycle_view(execution_id), current_fence
        )
        provider_cursor = step_controller.reconcile_or_dispatch_provider(
            prepared,
            lease_fence=current_fence,
            lease_owner_ref="worker-1",
            command_id=f"result-{label}",
            occurred_at_unix_ms=NOW,
        )
        current_fence = _refresh_fence(
            lifecycle.read_lifecycle_view(execution_id), current_fence
        )
        return step_controller, prepared, provider_cursor, current_fence

    steps, prepared, provider_cursor, fence = prepared_provider_result(
        active, fence, f"{proposal_kind}-source"
    )
    progress = _progress()
    if proposal_kind == "consultation":
        proposal = _draft()
    else:
        proposal = _terminal(
            lifecycle.read_lifecycle_view(execution_id).task_execution,
            _evidence(),
        )

    decoded_unsigned = {
        "schema_version": "1.0",
        "step_id": prepared.step.step_id,
        "provider_attempt_id": provider_cursor.attempt_id,
        "provider_receipt_ref": provider_cursor.receipt_ref,
        "provider_result_sha256": provider_cursor.result_sha256,
        "frozen_step_sha256": prepared.frozen_snapshot_sha256,
        "prompt_sha256": prepared.projection.exact_serialized_bytes_sha256,
        "proposal": proposal.model_dump(mode="json"),
        "progress": progress.model_dump(mode="json"),
        "step_outcome": StepOutcome.COMPLETED.value,
        "decoder_ref": "decoder:test-durable-proposal",
    }
    decoded = DecodedProviderProposal(
        step_id=prepared.step.step_id,
        provider_attempt_id=provider_cursor.attempt_id,
        provider_receipt_ref=provider_cursor.receipt_ref,
        provider_result_sha256=provider_cursor.result_sha256,
        frozen_step_sha256=prepared.frozen_snapshot_sha256,
        prompt_sha256=prepared.projection.exact_serialized_bytes_sha256,
        proposal=proposal,
        progress=progress,
        step_outcome=StepOutcome.COMPLETED,
        decoder_ref="decoder:test-durable-proposal",
        decode_sha256=canonical_sha256(decoded_unsigned),
    )
    proposal_id = (
        "proposal-"
        + canonical_sha256(
            [decoded.step_id, decoded.provider_attempt_id, decoded.decode_sha256]
        )[:48]
    )
    decoded_body = ProviderProposalDecodedEventData(
        proposal_id=proposal_id,
        proposal_sha256=canonical_sha256(proposal),
        source_step_id=decoded.step_id,
        source_attempt_id=decoded.provider_attempt_id,
        decoded=decoded,
    )
    decode_semantic = canonical_sha256(
        {
            "operation": "decode_provider_result",
            "step_id": decoded.step_id,
            "attempt_id": decoded.provider_attempt_id,
            "result_sha256": decoded.provider_result_sha256,
        }
    )
    state = codec.read_fold(lifecycle, execution_id)
    current = lifecycle.read_lifecycle_view(execution_id)
    decoded_fact = codec.make_fact(
        event_type=PROVIDER_PROPOSAL_DECODED_EVENT,
        body=decoded_body,
        command_id=f"decode-{proposal_kind}",
        command_payload_sha256=decode_semantic,
        basis=basis_from_view(current, fence),
        previous_state=state,
    )
    leases.apply_fenced_domain_mutation(
        execution_id,
        expected_head_transaction_sha256=current.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"decode-{proposal_kind}",
        proposal=PerTaskMutationProposal(
            authority_ref=B05_AUTHORITY_REF,
            operation=PROVIDER_PROPOSAL_DECODED_EVENT,
            task_phase=TaskPhase.REVIEWING,
            facts=(decoded_fact,),
            occurred_at_unix_ms=NOW,
        ),
        observed_wall_clock_unix_ms=NOW,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)

    class _ProcessDeath(BaseException):
        pass

    class _CrashAfterClose:
        def __init__(self, inner) -> None:
            self.inner = inner

        def __getattr__(self, name):
            return getattr(self.inner, name)

        def close_step(self, *args, **kwargs):
            self.inner.close_step(*args, **kwargs)
            raise _ProcessDeath("process died after durable Step close")

    before_prepared = sum(
        item.record.event_type == "b05.step.prepared"
        for item in codec.read_fold(lifecycle, execution_id).decoded_events
    )
    crashing = _main_controller(
        stack,
        planning=planning,
        steps=_CrashAfterClose(steps),
    )
    with pytest.raises(_ProcessDeath):
        crashing.run_until_yield(
            execution_id,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id=f"first-run-{proposal_kind}",
            occurred_at_unix_ms=NOW,
        )
    crashed_state = codec.read_fold(lifecycle, execution_id)
    assert len(pending_decoded_proposals(crashed_state)) == 1
    assert not any(
        item.record.event_type == PROPOSAL_APPLIED_EVENT
        for item in crashed_state.decoded_events
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    consultation = None
    controller_overrides = {}
    if proposal_kind == "consultation":
        post_close_plan = latest_plan_revision(crashed_state)

        class _CrashBeforeWaiting:
            def enter_waiting(self, *_args, **_kwargs):
                raise _ProcessDeath("process died before B04 waiting transition")

            def requeue_from_reply(self, *args, **kwargs):
                return leases.requeue_from_reply(*args, **kwargs)

            def expire_consultation(self, *args, **kwargs):
                return leases.expire_consultation(*args, **kwargs)

        consultation, _authenticator = _controller(
            stack,
            post_close_plan,
            lifecycle_override=_CrashBeforeWaiting(),
        )
        controller_overrides["consultation"] = consultation
    elif proposal_kind == "terminal":
        for index, domain in enumerate(("child", "tool"), start=1):
            lifecycle.record_barrier_evidence(
                BarrierDomainEvidence(
                    domain=domain,
                    task_execution_id=execution_id,
                    generation=fence.generation,
                    source_authority=f"{domain}.proposal-recovery-test",
                    source_sequence=index,
                    closed=True,
                    open_obligation_refs=(),
                    evidence_sha256=str(index) * 64,
                    observed_at_unix_ms=NOW,
                ),
                command_id=f"proposal-recovery-barrier-{domain}",
            )
        fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
        controller_overrides.update(
            {
                "evidence_lineage": _EvidenceLineage(),
                "terminal_policy": _TerminalPolicy(),
            }
        )

        class _CrashBeforeFinalizing:
            def assert_finalization_allowed(
                self,
                target_execution_id,
                *,
                allow_unclosed_children=False,
            ):
                return lifecycle.assert_finalization_allowed(
                    target_execution_id,
                    allow_unclosed_children=allow_unclosed_children,
                )

            def enter_finalizing(self, *_args, **_kwargs):
                raise _ProcessDeath("process died before B04 finalizing transition")

        controller_overrides["finalization"] = _CrashBeforeFinalizing()

    restarted = _main_controller(
        stack,
        planning=planning,
        steps=steps,
        **controller_overrides,
    )
    with pytest.raises(_ProcessDeath):
        restarted.run_until_yield(
            execution_id,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id=f"different-restart-command-{proposal_kind}",
            occurred_at_unix_ms=NOW,
        )
    transition_crash_state = codec.read_fold(lifecycle, execution_id)
    assert (
        len(
            tuple(
                item
                for item in transition_crash_state.decoded_events
                if item.record.event_type == PROPOSAL_APPLIED_EVENT
            )
        )
        == 1
    )
    assert (
        lifecycle.read_lifecycle_view(execution_id).task_execution.lifecycle_state
        is TaskLifecycleState.ACTIVE
    )
    if proposal_kind == "consultation":
        post_close_plan = latest_plan_revision(transition_crash_state)
        consultation, _authenticator = _controller(stack, post_close_plan)
        controller_overrides["consultation"] = consultation
    else:
        controller_overrides["finalization"] = lifecycle
    restarted = _main_controller(
        stack,
        planning=planning,
        steps=steps,
        **controller_overrides,
    )
    result = restarted.run_until_yield(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id=f"third-recovery-command-{proposal_kind}",
        occurred_at_unix_ms=NOW,
    )
    final_state = codec.read_fold(lifecycle, execution_id)
    applications = tuple(
        item
        for item in final_state.decoded_events
        if item.record.event_type == PROPOSAL_APPLIED_EVENT
    )
    assert len(applications) == 1
    assert applications[0].body.application == proposal_application_request(
        decoded_body
    )
    assert pending_decoded_proposals(final_state) == ()
    assert (
        sum(
            item.record.event_type == "b05.step.prepared"
            for item in final_state.decoded_events
        )
        == before_prepared
    )
    if proposal_kind == "consultation":
        assert result.kind.value == "waiting_for_beichen"
        assert (
            lifecycle.read_lifecycle_view(execution_id).task_execution.lifecycle_state
            is TaskLifecycleState.WAITING_FOR_BEICHEN
        )
        assert consultation is not None
    else:
        assert result.kind.value == "finalizing"
        assert (
            lifecycle.read_lifecycle_view(execution_id).task_execution.lifecycle_state
            is TaskLifecycleState.FINALIZING
        )


def test_missing_adapters_are_dormant_and_owned_sources_avoid_forbidden_imports() -> (
    None
):
    codec = B05EventCodec(b05_event_registry())
    controller = MainAgentController(
        admission=None,
        domain_reader=None,
        writer=None,
        codec=codec,
        planning=None,
        steps=None,
        consultation=None,
        finalization=None,
        proposal_decoder=None,
        prompt_registry=None,
        prompt_context=None,
        evidence_lineage=None,
        terminal_policy=None,
    )
    with pytest.raises(B05DormantError):
        controller.activate(
            "task-1",
            lease_fence=None,  # type: ignore[arg-type]
            lease_owner_ref="worker-1",
            command_id="activate",
            occurred_at_unix_ms=NOW,
        )

    module_paths = (
        Path(inspect.getsourcefile(B05DomainVerifier) or ""),
        Path(inspect.getsourcefile(B05EventCodec) or ""),
    )
    root = module_paths[0].parent
    sources = "\n".join(
        (root / name).read_text(encoding="utf-8")
        for name in ("main_agent.py", "planning.py", "steps.py", "consultation.py")
    )
    assert ".store" not in sources
    assert "yichen_llm_workbench.v1" not in sources
    assert "from application" not in sources
    assert "import application" not in sources
    assert ".title_snapshot" not in sources
