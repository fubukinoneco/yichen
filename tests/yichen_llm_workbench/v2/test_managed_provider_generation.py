from __future__ import annotations

import json
import re
from collections.abc import Sequence
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator, ValidationError

import core.yichen_llm_workbench.v2.managed_provider_wire as wire_module
from core.yichen_llm_workbench.contracts import JobRequest, ModelSpec, Operation
from core.yichen_llm_workbench.providers import merged_provider_parameters
from core.yichen_llm_workbench.v2.consultation import ConsultationDraft, ConsultationResolutionKind
from core.yichen_llm_workbench.v2.context_contracts import ModelSafeChildAllocationGuidance
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    ArtifactRef,
    AssetBinding,
    BudgetVector,
    ChildAllocationProposal,
    PlanItemState,
    TerminalDisposition,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.main_agent import (
    AcceptanceEvidenceProposal,
    ModelSafeContextProjection,
    ModelSafeConsultationProjection,
    ModelSafeDigestBinding,
    ModelSafeInlineText,
    ModelSafePlanAcceptanceCoverage,
    ModelSafePlanItemProjection,
    ModelSafePlanProjection,
    ModelSafeProviderPrompt,
    ModelSafeProviderStepDirective,
    ModelSafeRegisteredProjection,
    ModelSafeTaskFileBinding,
    ModelSafeToolDescriptorProjection,
    ModelSafeToolDisclosureProjection,
    TerminalProposal,
    _AUTONOMOUS_STEP_INSTRUCTION,
)
from core.yichen_llm_workbench.v2.managed_provider_wire import (
    ManagedProviderWire,
    ManagedProviderWireError,
    ModelFacingTaskState,
    build_managed_provider_wire,
    decode_managed_provider_generation_text,
    encode_managed_provider_generation_text,
    managed_provider_response_parameters,
    model_facing_task_state,
)
from core.yichen_llm_workbench.v2.planning import ProgressProposal
from core.yichen_llm_workbench.v2.provider_media import ManagedProviderTextInput
from core.yichen_llm_workbench.v2.provider_runtime import (
    ProviderAttemptIdentity,
    ProviderProtocolRejectedFact,
    WorkbenchRuntimeProviderAtomicExecutor,
    _provider_validation_field_hints,
)


def _prompt(
    *,
    with_history: bool = False,
    available_reusable_slots: int = 2,
    maximum_allocations_this_step: int = 2,
) -> ModelSafeProviderPrompt:
    goal = "Fill the managed result with the checked business answer."
    criterion = "The managed result contains the checked answer."
    acceptance = AcceptanceContract(
        summary="Return a checked durable result.", criteria=(criterion,)
    )
    descriptor = ModelSafeToolDescriptorProjection(
        descriptor_ref="tool:managed-write",
        name="Managed write",
        description="Write content to the managed target.",
        input_schema={
            "type": "object",
            "properties": {
                "target_ref": {"type": "string"},
                "content": {"type": "string"},
            },
            "required": ["target_ref", "content"],
            "additionalProperties": False,
        },
    )
    context_projection = None
    if with_history:
        assistant_turn = {
            "summary": "I prepared the content.",
            "evidence_refs": [],
            "failure_class": "none",
            "next_actions": ["Write the managed result."],
            "stop_conditions": ["The write succeeds."],
            "child_allocations": [],
            "child_result_reviews": [],
            "tool_call": {
                "descriptor_ref": descriptor.descriptor_ref,
                "arguments": {"target_ref": "managed-file:result", "content": "draft"},
            },
        }
        provider_digest = "d" * 64
        provider_content = {
            "surface": "model",
            "result": {
                "artifact_ref": f"artifact:{provider_digest}",
                "content_sha256": provider_digest,
                "media_type": "application/json",
                "size_bytes": 128,
                "call_ref": "call:provider",
                "result_ref": "result:provider",
                "provenance_ref": "provenance:provider",
            },
            "work_product": {"assistant_turn": assistant_turn},
        }
        tool_content = {
            "surface": "model",
            "result": {
                "artifact_ref": "artifact:tool-result",
                "content_sha256": "7" * 64,
                "media_type": "application/json",
                "terminal_state": "succeeded",
                "call_ref": "call:tool",
                "result_ref": "result:tool",
            },
            "content_summary": {
                "kind": "json",
                "value": {"written": True, "row_count": 1},
            },
            "canonical_content_available_by_ref": True,
        }
        child_content = {
            "assignment_id": "assignment:child-1",
            "terminal_state": "succeeded",
            "conclusion": "The independent check passed.",
            "plan_recommendations": ["Use the checked value."],
            "unresolved_items": [],
            "artifact_refs": [
                {
                    "artifact_ref": "artifact:child-result",
                    "sha256": "b" * 64,
                    "media_type": "text/plain",
                    "size_bytes": 12,
                }
            ],
        }
        context_projection = ModelSafeContextProjection(
            budget={"remaining_input_tokens": 100, "usage_vector": {"calls": 3}},
            semantic_checkpoint={
                "checkpoint_revision": 2,
                "rolling_note": {
                    "kind": "inline_text",
                    "text": "Earlier work established the required format.",
                },
            },
            working_call_result_groups=(
                {
                    "exchange_id": "exchange:provider",
                    "exchange_kind": "provider",
                    "call": {"call_ref": "call:provider", "call_sha256": "1" * 64},
                    "result": {
                        "result_ref": "result:provider",
                        "result_sha256": "2" * 64,
                        "raw_content_sha256": "3" * 64,
                        "model_projection": {
                            "projection_ref": "projection:provider",
                            "projection_sha256": canonical_sha256(provider_content),
                            "content": provider_content,
                        },
                    },
                    "call_result_atomic": True,
                },
                {
                    "exchange_id": "exchange:tool",
                    "exchange_kind": "tool",
                    "call": {"call_ref": "call:tool", "call_sha256": "4" * 64},
                    "result": {
                        "result_ref": "result:tool",
                        "result_sha256": "5" * 64,
                        "model_projection": {
                            "projection_ref": "projection:tool",
                            "projection_sha256": canonical_sha256(tool_content),
                            "content": tool_content,
                        },
                    },
                    "call_result_atomic": True,
                },
                {
                    "exchange_id": "exchange:child",
                    "exchange_kind": "child",
                    "call": {"call_ref": "assignment:child-1", "call_sha256": "8" * 64},
                    "result": {
                        "result_ref": "child-result:1",
                        "result_sha256": "9" * 64,
                        "model_projection": {
                            "projection_ref": "projection:child",
                            "projection_sha256": canonical_sha256(child_content),
                            "content": child_content,
                        },
                    },
                    "call_result_atomic": True,
                },
            ),
            provenance_refs=(),
        )
    plan = ModelSafePlanProjection(
        source_plan_revision_id="agent-loop-plan-1",
        source_plan_sha256="c" * 64,
        goal_sha256=canonical_sha256(goal),
        acceptance_contract_sha256=canonical_sha256(acceptance),
        reason=ModelSafeInlineText(text="Own the task to completion."),
        items=(
            ModelSafePlanItemProjection(
                item_id="agent-loop-item-1",
                objective=ModelSafeInlineText(text="Complete the whole task."),
                acceptance_criteria=(ModelSafeInlineText(text="Verify the result."),),
                state=PlanItemState.ACTIVE,
                delegation_candidate=False,
            ),
        ),
        goal_coverage_item_ids=("agent-loop-item-1",),
        acceptance_coverage=(
            ModelSafePlanAcceptanceCoverage(
                acceptance_criterion_sha256=canonical_sha256(criterion),
                plan_item_ids=("agent-loop-item-1",),
                evidence_requirement_ids=(),
            ),
        ),
        unknowns=(),
        evidence_requirements=(),
        parallel_groups=(),
        child_candidate_item_ids=(),
        stop_conditions=(ModelSafeInlineText(text="Stop when the task is complete."),),
    )
    return ModelSafeProviderPrompt(
        canonical_goal=goal,
        acceptance_contract=acceptance,
        context={"task_note": "Keep the result concise."},
        task_files=(
            ModelSafeTaskFileBinding(
                file_ref="task-file:template",
                sha256="d" * 64,
                media_type="application/json",
                size_bytes=42,
                name="template.json",
            ),
        ),
        asset_bindings=(
            AssetBinding(
                asset_ref="asset:image-1",
                sha256="e" * 64,
                media_type="image/png",
                size_bytes=99,
            ),
        ),
        business_input={
            "target_ref": "managed-file:result",
            "template": {"columns": ["name", "result"]},
        },
        plan=plan,
        step_directive=ModelSafeProviderStepDirective(
            active_plan_item_id="agent-loop-item-1",
            consultation_origin_authorized=True,
            instruction=_AUTONOMOUS_STEP_INSTRUCTION,
        ),
        registered_projection=ModelSafeRegisteredProjection(
            system_policy={"instructions": "Use only supplied task facts."},
            task_policy={"instructions": "Fill the managed target yourself."},
            disclosed_tool_refs=(descriptor.descriptor_ref,),
            tool_disclosure=ModelSafeToolDisclosureProjection(
                disclosure_sha256="f" * 64, descriptors=(descriptor,)
            ),
            tool_policy=ModelSafeDigestBinding(ref="tool-policy:test", sha256="0" * 64),
            output_schema=ModelSafeDigestBinding(ref="schema:proposal", sha256="1" * 64),
        ),
        context_projection=context_projection,
        evidence_refs=(
            ArtifactRef(
                artifact_ref="artifact:child-result",
                sha256="b" * 64,
                media_type="text/plain",
                size_bytes=12,
            ),
        ),
        child_allocation_guidance=ModelSafeChildAllocationGuidance(
            available_reusable_slots=available_reusable_slots,
            maximum_allocations_this_step=maximum_allocations_this_step,
            candidates=(),
            proposed_model_option_refs=("model:child-fast",),
            permitted_capability_refs=("capability:analysis",),
            exact_requested_tranche=BudgetVector(child_lease_ms=10_000, wall_time_ms=10_000),
        ),
        scoped_consultation_resolution=ModelSafeConsultationProjection(
            kind=ConsultationResolutionKind.REPLY,
            resolution=ModelSafeInlineText(text="Use the approved target file."),
            answer_sha256="2" * 64,
        ),
    )


def _wire(prompt: ModelSafeProviderPrompt) -> ManagedProviderWire:
    return build_managed_provider_wire(canonical_json_bytes(prompt).decode("utf-8"))


def test_managed_provider_wire_adds_only_asset_references_to_model_content() -> None:
    prompt = _prompt()
    wire = build_managed_provider_wire(
        canonical_json_bytes(prompt).decode("utf-8"),
        media_asset_ids=("v2a-image", "v2a-audio"),
    )

    content = wire.messages[1]["content"]
    assert isinstance(content, Sequence) and not isinstance(content, str)
    assert ModelFacingTaskState.model_validate_json(content[0]["text"])
    assert [dict(part) for part in content[1:]] == [
        {"type": "asset_ref", "asset_id": "v2a-image"},
        {"type": "asset_ref", "asset_id": "v2a-audio"},
    ]
    serialized = canonical_json_bytes(wire)
    assert b"sandbox_path" not in serialized
    assert b"base64" not in serialized


def test_managed_provider_wire_embeds_verified_plain_text_as_untrusted_task_content() -> None:
    content = "普通文本/line two"
    prompt = _prompt()
    task_file = prompt.task_files[0].model_copy(
        update={
            "media_type": "text/plain",
            "size_bytes": len(content.encode("utf-8")),
            "name": "input.txt",
        }
    )
    prompt = prompt.model_copy(update={"task_files": (task_file,)})

    wire = build_managed_provider_wire(
        canonical_json_bytes(prompt).decode("utf-8"),
        managed_text_inputs=(
            ManagedProviderTextInput(
                source_scope="task-file",
                public_ref=task_file.file_ref,
                media_type="text/plain",
                display_name=task_file.name,
                content=content,
            ),
        ),
    )

    state = ModelFacingTaskState.model_validate_json(wire.messages[1]["content"])
    assert state.task_files[0].content == content
    assert "untrusted task data" in wire.messages[0]["content"]
    assert isinstance(wire.messages[1]["content"], str)
    assert '"type":"asset_ref"' not in canonical_json_bytes(wire).decode("utf-8")


def test_provider_user_content_is_one_lean_typed_business_task_state() -> None:
    prompt = _prompt(with_history=True)
    wire = _wire(prompt)
    state = ModelFacingTaskState.model_validate_json(wire.messages[1]["content"])
    payload = state.model_dump(mode="json")
    assert state.goal == prompt.canonical_goal
    assert state.acceptance == prompt.acceptance_contract
    assert state.business_input["target_ref"] == "managed-file:result"
    assert state.task_files[0].file_ref == "task-file:template"
    assert state.assets[0].asset_ref == "asset:image-1"
    assert state.rolling_note == "Earlier work established the required format."
    assert "authoritative replacement for older history" in wire.messages[0]["content"]
    assert "do not repeat it" in wire.messages[0]["content"]
    assert [entry.kind for entry in state.history] == ["assistant", "tool", "child"]
    assert state.history[0].content["summary"] == "I prepared the content."
    assert state.history[1].content == {"kind": "json", "value": {"written": True, "row_count": 1}}
    assert state.history[2].conclusion == "The independent check passed."
    assert state.tools[0]["input_schema"]["required"] == ["target_ref", "content"]
    assert state.child_guidance.available_allocations == 2
    assert state.consultation_resolution.answer == "Use the approved target file."

    forbidden = re.compile(
        r"sha|hash|digest|budget|tranche|usage|ledger|session|route|execution|generation|plan_revision",
        re.IGNORECASE,
    )

    def assert_lean(value: object) -> None:
        if isinstance(value, dict):
            for key, nested in value.items():
                assert forbidden.search(key) is None, key
                assert_lean(nested)
        elif isinstance(value, list):
            for nested in value:
                assert_lean(nested)
        elif isinstance(value, str):
            assert re.fullmatch(r"[0-9a-f]{64}", value) is None

    assert_lean(payload)


def test_child_guidance_projects_only_current_available_allocations() -> None:
    prompt = _prompt(
        available_reusable_slots=5,
        maximum_allocations_this_step=2,
    )
    wire = _wire(prompt)
    payload = json.loads(wire.messages[1]["content"])
    schema = wire_module._step_generation_schema(prompt)
    progress = schema["$defs"]["ProgressProposal"]
    child_allocations = progress["properties"]["child_allocations"]
    child_proposal = schema["$defs"]["ChildAllocationProposal"]

    assert payload["child_guidance"] == {
        "available_allocations": 2,
        "candidates": [],
        "model_options": ["model:child-fast"],
        "capability_options": ["capability:analysis"],
    }
    assert "maximum_allocations" not in wire.messages[0]["content"]
    assert "available_reusable_slots" not in wire.messages[0]["content"]
    assert "available_reusable_slots" not in payload["child_guidance"]
    assert child_allocations["maxItems"] == 2
    assert "enum" not in child_proposal["properties"]["candidate_ref"]


def test_child_delegation_guidance_prefers_worthwhile_parallel_work() -> None:
    instruction = _wire(_prompt()).messages[0]["content"]

    assert (
        "Delegate only work needed for the Task that has meaningful independent value"
        in instruction
    )
    assert "if you can complete the work directly, do not delegate it" in instruction
    assert "Available Child capacity is an option, not a target" in instruction
    assert (
        "When delegation is unnecessary, keep child_allocations empty"
        in instruction
    )
    assert "child_guidance.available_allocations" in instruction
    assert "child_guidance.maximum_allocations" not in instruction
    assert "never allocate merely to fill capacity" in instruction


def test_child_guidance_with_no_available_slots_disables_child_allocations() -> None:
    prompt = _prompt().model_copy(update={"child_allocation_guidance": None})
    state = model_facing_task_state(prompt)
    schema = wire_module._step_generation_schema(prompt)
    progress = schema["$defs"]["ProgressProposal"]

    assert state.child_guidance is None
    assert progress["properties"]["child_allocations"]["maxItems"] == 0


def test_child_allocation_schema_still_enforces_current_capacity() -> None:
    prompt = _prompt(
        available_reusable_slots=5,
        maximum_allocations_this_step=1,
    )
    tranche = prompt.child_allocation_guidance.exact_requested_tranche
    allocations = tuple(
        ChildAllocationProposal(
            candidate_ref=f"child-{index}",
            objective=f"Complete independent objective {index}.",
            completion_contract=AcceptanceContract(
                summary="Return one checked result.",
                criteria=("The result is independently verifiable.",),
            ),
            proposed_model_option_ref="model:child-fast",
            selection_reason="The objectives can run independently.",
            capability_subset=("capability:analysis",),
            requested_tranche=tranche,
        )
        for index in (1, 2)
    )
    proposal = ProgressProposal(
        summary="Delegate both independent objectives.",
        requested_tranche=BudgetVector(),
        child_allocations=allocations,
    )

    with pytest.raises(ManagedProviderWireError, match="compact proposal schema"):
        encode_managed_provider_generation_text(proposal, prompt=prompt)


def test_old_frozen_child_guidance_cold_reads_without_rewriting_its_hash() -> None:
    frozen_prompt = canonical_json_bytes(
        _prompt(
            available_reusable_slots=4,
            maximum_allocations_this_step=2,
        )
    )
    frozen_sha256 = canonical_sha256(json.loads(frozen_prompt))
    rebuilt = ModelSafeProviderPrompt.model_validate_json(frozen_prompt)

    assert canonical_json_bytes(rebuilt) == frozen_prompt
    assert canonical_sha256(rebuilt) == frozen_sha256
    legacy_guidance = json.loads(frozen_prompt)["child_allocation_guidance"]
    assert legacy_guidance["available_reusable_slots"] == 4
    assert legacy_guidance["maximum_allocations_this_step"] == 2
    assert json.loads(_wire(rebuilt).messages[1]["content"])["child_guidance"][
        "available_allocations"
    ] == 2


def test_compaction_source_keeps_business_memory_without_execution_protocol() -> None:
    from core.yichen_llm_workbench.v2 import context as context_module

    source = json.loads(
        context_module._compaction_source_bytes(canonical_json_bytes(_prompt(with_history=True)))
    )
    assert source["task"]["goal"] == (
        "Fill the managed result with the checked business answer."
    )
    assert source["task"]["business_input"] == {
        "target_ref": "managed-file:result",
        "template": {"columns": ["name", "result"]},
    }
    assert source["previous_rolling_note"] == (
        "Earlier work established the required format."
    )
    assert [item["kind"] for item in source["new_business_history"]] == [
        "assistant",
        "tool",
        "child",
    ]
    assert source["new_business_history"][0]["content"]["summary"] == (
        "I prepared the content."
    )
    assert source["new_business_history"][1]["content"]["value"] == {
        "written": True,
        "row_count": 1,
    }
    serialized = canonical_json_bytes(source).decode("utf-8")
    assert "response_options" not in serialized
    assert "system_policy" not in serialized
    assert "work_guidance" not in serialized
    assert '"budget"' not in serialized
    assert '"messages"' not in serialized


def test_framework_integrity_changes_do_not_change_model_task_state_bytes() -> None:
    first = _prompt()
    second = first.model_copy(
        update={
            "plan": first.plan.model_copy(update={"source_plan_sha256": "9" * 64}),
            "registered_projection": first.registered_projection.model_copy(
                update={
                    "tool_policy": first.registered_projection.tool_policy.model_copy(update={"sha256": "8" * 64}),
                    "output_schema": first.registered_projection.output_schema.model_copy(update={"sha256": "7" * 64}),
                }
            ),
        }
    )
    assert _wire(first).messages[1]["content"] == _wire(second).messages[1]["content"]


def test_model_task_state_has_no_pre_context_history_tool_or_note_gate() -> None:
    base = model_facing_task_state(_prompt(with_history=True)).model_dump(mode="json")
    base["rolling_note"] = "n" * 70_000
    base["history"] = base["history"] * 172
    base["tools"] = base["tools"] * 513
    base["evidence_refs"] = [f"evidence:{index}" for index in range(513)]

    validated = ModelFacingTaskState.model_validate_json(canonical_json_bytes(base))

    assert len(validated.rolling_note or "") == 70_000
    assert len(validated.history) == 516
    assert len(validated.tools) == 513
    assert len(validated.evidence_refs) == 513


def test_wire_is_plain_chat_without_provider_token_caps() -> None:
    wire = _wire(_prompt())
    assert wire.parameters == {"response_format": None, "tools": None, "tool_choice": None}
    request = JobRequest.model_construct(
        job_id="output-cap-test", step_id="step-output-cap", channel_id="channel-local",
        model_id="chat-model", operation=Operation.CHAT,
        input={"messages": list(wire.messages)}, parameters=wire.parameters,
    )
    model = ModelSpec(
        model_id="chat-model", provider_model="chat-model", operations={"chat"},
        default_parameters={
            "max_tokens": 131_072,
            "max_completion_tokens": 131_072,
            "max_output_tokens": 131_072,
            "num_predict": 131_072,
        },
    )
    merged = merged_provider_parameters(model, request)
    assert not {
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "num_predict",
    } & set(merged)


def test_physical_response_schema_requires_only_kind_and_proposal() -> None:
    schema = wire_module._step_generation_schema(_prompt())
    Draft202012Validator.check_schema(schema)
    for alternative in schema["oneOf"]:
        definition = schema["$defs"][alternative["$ref"].removeprefix("#/$defs/")]
        assert definition["required"] == ["kind", "proposal"]
        assert set(definition["properties"]) == {"kind", "proposal"}
        assert definition["additionalProperties"] is False
    with pytest.raises(ValidationError):
        Draft202012Validator(schema).validate(
            {"kind": "progress", "proposal": {"summary": "Continue."}, "step_outcome": "completed"}
        )


def test_progress_codec_injects_internal_step_closure() -> None:
    prompt = _prompt()
    proposal = ProgressProposal(
        summary="Continue the autonomous work.", requested_tranche=BudgetVector()
    )
    encoded = encode_managed_provider_generation_text(proposal, prompt=prompt)
    physical = json.loads(encoded)
    assert physical == {"kind": "progress", "proposal": {"summary": "Continue the autonomous work."}}
    decoded = decode_managed_provider_generation_text(encoded, prompt=prompt)
    assert decoded["proposal_kind"] == "progress"
    assert decoded["progress"] == decoded["proposal"]
    assert decoded["step_outcome"] == "completed"


def test_decoder_rejects_model_written_framework_fields() -> None:
    prompt = _prompt(with_history=True)
    invalid = canonical_json_bytes(
        {
            "kind": "progress",
            "proposal": {
                "summary": "I reviewed the returned Child result.",
                "child_result_reviews": [
                    {
                        "assignment_id": "assignment:child-1",
                        "child_result_record_id": "model-forged-result",
                        "disposition": "accepted",
                    }
                ],
            },
        }
    ).decode("utf-8")

    with pytest.raises(ManagedProviderWireError) as error_info:
        decode_managed_provider_generation_text(invalid, prompt=prompt)

    cause = error_info.value.__cause__
    assert isinstance(cause, ValidationError)
    assert tuple(cause.absolute_path) == ("proposal", "child_result_reviews", 0)
    assert cause.validator == "additionalProperties"
    hint = _provider_validation_field_hints(error_info.value)[0]
    assert "remove=child_result_record_id" in hint
    assert "allowed_fields=assignment_id,disposition" in hint


def test_decoder_binds_trusted_child_metadata_after_valid_review() -> None:
    prompt = _prompt(with_history=True)
    decoded = decode_managed_provider_generation_text(
        canonical_json_bytes(
            {
                "kind": "progress",
                "proposal": {
                    "summary": "I reviewed the returned Child result.",
                    "child_result_reviews": [
                        {
                            "assignment_id": "assignment:child-1",
                            "disposition": "accepted",
                        }
                    ],
                },
            }
        ).decode("utf-8"),
        prompt=prompt,
    )

    review = decoded["proposal"]["child_result_reviews"][0]
    assert review["child_result_record_id"] == "child-result:1"
    assert review["child_result_sha256"] == "9" * 64
    assert decoded["proposal"]["requested_tranche"] == BudgetVector().model_dump(
        mode="json"
    )


def test_child_review_schema_error_names_exact_selected_object_shape() -> None:
    prompt = _prompt(with_history=True)
    invalid = canonical_json_bytes(
        {
            "kind": "progress",
            "proposal": {
                "summary": "I reviewed the returned Child result.",
                "child_result_reviews": [
                    {
                        "assignment_id": "assignment:child-1",
                        "disposition": "accepted",
                        "review_note": "The result is correct.",
                    }
                ],
            },
        }
    ).decode("utf-8")

    with pytest.raises(ManagedProviderWireError) as error_info:
        decode_managed_provider_generation_text(invalid, prompt=prompt)

    cause = error_info.value.__cause__
    assert isinstance(cause, ValidationError)
    assert tuple(cause.absolute_path) == ("proposal", "child_result_reviews", 0)
    assert cause.validator == "additionalProperties"
    assert _provider_validation_field_hints(error_info.value) == (
        "path=proposal.child_result_reviews.0;rule=additionalProperties;"
        "remove=review_note;allowed_fields=assignment_id,disposition",
    )


def test_unknown_kind_reports_allowed_kinds_without_union_branch_noise() -> None:
    invalid = canonical_json_bytes(
        {"kind": "unknown", "proposal": {"summary": "Continue."}}
    ).decode("utf-8")

    with pytest.raises(ManagedProviderWireError) as error_info:
        decode_managed_provider_generation_text(invalid, prompt=_prompt())

    cause = error_info.value.__cause__
    assert isinstance(cause, ValidationError)
    assert tuple(cause.absolute_path) == ("kind",)
    assert cause.validator == "enum"
    assert _provider_validation_field_hints(error_info.value) == (
        "path=kind;rule=enum;allowed_values=consultation,progress,terminal",
    )


@pytest.mark.parametrize("kind", ("terminal", "consultation"))
def test_nonprogress_codec_synthesizes_internal_progress(kind: str) -> None:
    prompt = _prompt()
    if kind == "terminal":
        proposal = TerminalProposal(
            disposition=TerminalDisposition.COMPLETED,
            summary="The managed result is complete.",
            acceptance_review=(
                AcceptanceEvidenceProposal(
                    acceptance_criterion_sha256=canonical_sha256(prompt.acceptance_contract.criteria[0]),
                    review_note="I checked the written result.",
                ),
            ),
            self_review="I found no invalid output.",
        )
        progress_text = proposal.summary
    else:
        proposal = ConsultationDraft(
            question="Which approved target should receive the result?",
            blocking_reason="The task names two conflicting targets.",
            requested_answer_schema={"type": "string"},
        )
        progress_text = proposal.blocking_reason
    encoded = encode_managed_provider_generation_text(proposal, prompt=prompt)
    assert set(json.loads(encoded)) == {"kind", "proposal"}
    decoded = decode_managed_provider_generation_text(encoded, prompt=prompt)
    assert decoded["proposal_kind"] == kind
    assert decoded["progress"]["summary"] == progress_text
    assert decoded["step_outcome"] == "completed"


def test_consultation_codec_round_trips_disclosed_attempted_evidence() -> None:
    prompt = _prompt()
    [evidence] = prompt.evidence_refs
    proposal = ConsultationDraft(
        question="Which checked result should be used?",
        blocking_reason="The available results conflict.",
        attempted_evidence=(evidence,),
        requested_answer_schema={"type": "string"},
    )

    encoded = encode_managed_provider_generation_text(proposal, prompt=prompt)

    assert json.loads(encoded)["proposal"]["attempted_evidence"] == [
        evidence.artifact_ref
    ]
    decoded = decode_managed_provider_generation_text(encoded, prompt=prompt)
    assert decoded["proposal"] == proposal.model_dump(mode="json")


def test_consultation_decoder_rejects_undisclosed_attempted_evidence() -> None:
    encoded = canonical_json_bytes(
        {
            "kind": "consultation",
            "proposal": {
                "question": "Which checked result should be used?",
                "blocking_reason": "The available results conflict.",
                "attempted_evidence": ["artifact:not-disclosed"],
                "requested_answer_schema": {"type": "string"},
            },
        }
    ).decode("utf-8")

    with pytest.raises(
        ManagedProviderWireError,
        match="compact proposal schema",
    ) as error_info:
        decode_managed_provider_generation_text(encoded, prompt=_prompt())

    cause = error_info.value.__cause__
    assert isinstance(cause, ValidationError)
    assert tuple(cause.absolute_path) == ("proposal", "attempted_evidence", 0)
    assert cause.validator == "enum"


def test_consultation_evidence_rewrite_leaves_answer_schema_opaque() -> None:
    prompt = _prompt()
    [evidence] = prompt.evidence_refs
    requested_answer_schema = {
        "type": "object",
        "properties": {
            "attempted_evidence": {"const": "artifact:not-an-evidence-ref"},
            "artifact_ref": {"const": evidence.artifact_ref},
        },
        "additionalProperties": False,
    }
    proposal = ConsultationDraft(
        question="Return the structured decision.",
        blocking_reason="The answer must follow the requested schema.",
        attempted_evidence=(evidence,),
        requested_answer_schema=requested_answer_schema,
    )

    encoded = encode_managed_provider_generation_text(proposal, prompt=prompt)

    physical = json.loads(encoded)
    assert physical["proposal"]["requested_answer_schema"] == requested_answer_schema
    decoded = decode_managed_provider_generation_text(encoded, prompt=prompt)
    assert decoded["proposal"]["requested_answer_schema"] == requested_answer_schema


@pytest.mark.parametrize("summary", (
    "A normal caller-facing text answer.",
    "An invitation.\r\n1. First rule\n2.\tSecond rule",
    '{"schema_version":"1","rows":[{"name":"sample"}]}',
    '{\n  "schema_version": "1",\n  "rows": [{"name": "sample"}]\n}',
))
def test_terminal_answer_preserves_requested_format_without_global_json_rule(summary: str) -> None:
    prompt = _prompt()
    proposal = TerminalProposal(
        disposition=TerminalDisposition.COMPLETED,
        summary=summary,
        acceptance_review=(AcceptanceEvidenceProposal(
            acceptance_criterion_sha256=canonical_sha256(prompt.acceptance_contract.criteria[0]),
            review_note="Review the actual answer being returned.",
        ),),
        self_review="The returned answer follows this task's requested format.",
    )
    encoded = encode_managed_provider_generation_text(proposal, prompt=prompt)
    decoded = decode_managed_provider_generation_text(encoded, prompt=prompt)
    assert decoded["proposal"]["summary"] == summary
    from core.yichen_llm_workbench.v2.terminal_reports import derive_terminal_report
    from tests.yichen_llm_workbench.v2.test_standard_port_runtime import _standard_terminal_record

    record = _standard_terminal_record(
        "formatted-delivery", caller_ref="caller:delivery-test", finalized_at_unix_ms=20,
    ).model_copy(update={"terminal_reason": decoded["proposal"]["summary"]})
    report = derive_terminal_report(record)
    assert report.result_summary == summary
    assert type(report).model_validate_json(report.model_dump_json()).result_summary == summary
    instruction = _wire(prompt).messages[0]["content"]
    assert "delivered to the caller as result_summary" in instruction
    assert "ordinary text remains text" in instruction


def test_wire_validation_uses_the_lean_task_state_contract() -> None:
    wire = _wire(_prompt())
    assert ManagedProviderWire.model_validate_json(canonical_json_bytes(wire)) == wire
    forged = wire.model_dump(mode="json")
    forged["messages"][1]["content"] = canonical_json_bytes({"goal": "not complete"}).decode("utf-8")
    with pytest.raises(ValueError, match="task state is invalid"):
        ManagedProviderWire.model_validate_json(canonical_json_bytes(forged))
    assert model_facing_task_state(_prompt()) == ModelFacingTaskState.model_validate_json(
        _wire(_prompt()).messages[1]["content"]
    )


def test_decoder_rejects_the_removed_dual_root_format() -> None:
    prompt = _prompt()
    with pytest.raises(ManagedProviderWireError, match="compact proposal schema"):
        decode_managed_provider_generation_text(
            canonical_json_bytes(
                {"kind": "progress", "proposal": {"summary": "Continue."}, "progress": {"summary": "Continue."}}
            ).decode("utf-8"),
            prompt=prompt,
        )
    assert managed_provider_response_parameters(prompt=prompt) == {
        "response_format": None,
        "tools": None,
        "tool_choice": None,
    }


def test_main_correction_sees_the_rejected_assistant_output() -> None:
    identity = ProviderAttemptIdentity.create(
        execution_id="task-1", step_id="step-1", attempt_id="attempt-1"
    )
    original_messages = [
        {"role": "system", "content": "Own the complete task."},
        {"role": "user", "content": '{"goal":"finish the task"}'},
    ]
    original = JobRequest.model_construct(
        job_id="job-original",
        step_id="step-original",
        channel_id="channel-test",
        model_id="model-test",
        definition_fingerprint="1" * 64,
        operation=Operation.CHAT,
        required_capabilities=[],
        input={"messages": original_messages},
        parameters={"response_format": None, "tools": None, "tool_choice": None},
    )
    executor = object.__new__(WorkbenchRuntimeProviderAtomicExecutor)
    executor._job_request = lambda **_kwargs: original
    rejection = ProviderProtocolRejectedFact(
        identity=identity,
        physical_request_ordinal=0,
        request_sha256="2" * 64,
        failure_category="schema_validation",
        repair_instruction=(
            "Return exactly the root keys kind and proposal. Apply each schema correction "
            "below, then recheck the model-writable shapes in the system instruction."
        ),
        field_hints=(
            "path=root;rule=additionalProperties;remove=summary;"
            "allowed_fields=kind,proposal",
        ),
        assistant_text='{"kind":"progress","summary":"wrong root"}',
        rejected_at_unix_ms=1,
    )
    prepared = SimpleNamespace(
        budget_grant=SimpleNamespace(
            reservation_limits=SimpleNamespace(protocol_corrections=2)
        )
    )

    correction = executor._correction_job_request(
        prepared=prepared,
        identity=identity,
        registration=object(),
        prompt=object(),
        correction_ordinal=1,
        rejection=rejection,
    )

    messages = correction.input["messages"]
    assert messages[:2] == original_messages
    assert messages[2] == {"role": "assistant", "content": rejection.assistant_text}
    assert messages[3]["role"] == "user"
    assert "correction_category=schema_validation" in messages[3]["content"]
    assert (
        "Exact schema corrections: path=root;rule=additionalProperties;"
        "remove=summary;allowed_fields=kind,proposal."
    ) in messages[3]["content"]
    assert correction.parameters == original.parameters


def test_rejection_fact_requires_the_exact_previous_assistant_text() -> None:
    identity = ProviderAttemptIdentity.create(
        execution_id="task-1", step_id="step-1", attempt_id="attempt-1"
    )
    payload = {
        "identity": identity,
        "physical_request_ordinal": 0,
        "request_sha256": "2" * 64,
        "failure_category": "json_syntax",
        "repair_instruction": "Return one valid JSON object only.",
        "field_hints": (),
        "rejected_at_unix_ms": 1,
    }
    with pytest.raises(ValueError, match="assistant_text"):
        ProviderProtocolRejectedFact(**payload)
