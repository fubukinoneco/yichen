from __future__ import annotations

from typing import Literal, Self

from pydantic import Field, model_validator

from .contracts import (
    BudgetVector,
    WorkbenchV2Contract,
)


PROVIDER_NEUTRAL_CONTEXT_ESTIMATOR_REF = (
    "workbench.context-token-estimate.utf8-bytes-div3.v1"
)

def estimate_provider_neutral_context_tokens_from_size(size_bytes: int) -> int:
    """Estimate context tokens without making a provider tokenizer authoritative.

    This deterministic soft estimate drives Workbench checkpoint/compaction
    timing only. It is not provider admission, billing, or actual usage.
    """

    if type(size_bytes) is not int or size_bytes < 0:
        raise ValueError("context size must be a non-negative integer")
    return (size_bytes + 2) // 3


class ModelSafeChildCandidateChoice(WorkbenchV2Contract):
    """One already-frozen PlanItem the Main may propose as Child work."""

    candidate_ref: str = Field(min_length=1, max_length=192)
    objective_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class ModelSafeChildAllocationGuidance(WorkbenchV2Contract):
    """Controller-derived Child capacity; the model authors autonomous objectives."""

    schema_version: Literal["1.0"] = "1.0"
    available_reusable_slots: int = Field(ge=1, le=64)
    maximum_allocations_this_step: int = Field(ge=1, le=64)
    candidates: tuple[ModelSafeChildCandidateChoice, ...] = Field(
        default=(), max_length=64
    )
    proposed_model_option_refs: tuple[str, ...] = Field(min_length=1, max_length=512)
    permitted_capability_refs: tuple[str, ...] = Field(default=(), max_length=512)
    exact_requested_tranche: BudgetVector

    @model_validator(mode="after")
    def validate_guidance(self) -> Self:
        candidate_refs = tuple(item.candidate_ref for item in self.candidates)
        if len(set(candidate_refs)) != len(candidate_refs):
            raise ValueError("Child guidance candidate refs must be unique")
        if len(set(self.proposed_model_option_refs)) != len(
            self.proposed_model_option_refs
        ):
            raise ValueError("Child guidance model refs must be unique")
        if self.permitted_capability_refs != tuple(
            sorted(set(self.permitted_capability_refs))
        ):
            raise ValueError("Child guidance capabilities must be sorted and unique")
        choice_limit = (
            self.available_reusable_slots
            if not self.candidates
            else min(self.available_reusable_slots, len(self.candidates))
        )
        if self.maximum_allocations_this_step > choice_limit:
            raise ValueError("Child guidance allocation count exceeds live choices")
        if self.exact_requested_tranche.is_zero():
            raise ValueError("Child guidance requires a non-zero exact tranche")
        return self


class ContextLimitSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    provider_neutral_estimator_ref: Literal[
        "workbench.context-token-estimate.utf8-bytes-div3.v1"
    ] = PROVIDER_NEUTRAL_CONTEXT_ESTIMATOR_REF
    configured_target_tokens: int = Field(ge=1)
    selected_context_limit_tokens: int = Field(ge=1)
    effective_input_limit_tokens: int = Field(ge=0)
    compaction_trigger_tokens: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_limit(self) -> Self:
        selected = self.configured_target_tokens
        if self.selected_context_limit_tokens != selected:
            raise ValueError("context limit differs from the Workbench target")
        if self.effective_input_limit_tokens != selected:
            raise ValueError("effective context limit differs from the selected width")
        if self.compaction_trigger_tokens != selected:
            raise ValueError("compaction trigger does not match frozen policy")
        return self
