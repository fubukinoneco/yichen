from __future__ import annotations

import threading
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.providers import ProviderAbortResult
from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    BudgetPolicySnapshot,
)
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    ArtifactRef,
    BudgetVector,
    ChildAllocationProposal,
    StepOutcome,
    TerminalDisposition,
    canonical_json_bytes,
)
from core.yichen_llm_workbench.v2.main_agent import (
    AcceptanceEvidenceProposal,
    ProviderProposalProjection,
    TerminalProposal,
)
from core.yichen_llm_workbench.v2.managed_provider_wire import (
    ManagedProviderWire,
    ModelFacingTaskState,
    decode_managed_provider_generation_text,
    managed_provider_response_schema_sha256,
)
from core.yichen_llm_workbench.v2.planning import (
    ProgressProposal,
    ToolCallProposal,
)
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
)
from tests.yichen_llm_workbench.v2.legacy_context_fixture import _large_budget_policy


def _artifact() -> ArtifactRef:
    return ArtifactRef(
        artifact_ref="artifact:tool-loop-seed",
        sha256="1" * 64,
        media_type="application/json",
        size_bytes=2,
    )


def _continuation_request() -> BudgetVector:
    return BudgetVector(
        wall_time_ms=120_000,
        active_time_ms=120_000,
        tool_cost_units=1_000,
        search_queries=10,
        page_reads=10,
        site_rate_units=10,
        model_retries=10,
        tool_retries=10,
        protocol_corrections=10,
        child_lease_ms=10_000,
        artifact_bytes=5_000_000,
        model_projection_bytes=5_000_000,
        step_working_set_bytes=5_000_000,
        database_write_bytes=5_000_000,
    )


def _multi_step_budget_policy() -> BudgetPolicySnapshot:
    base = _large_budget_policy(settings_revision=8)
    continuation = BudgetLimitVector.model_validate(
        _continuation_request().model_dump(mode="json")
    )
    hard = BudgetLimitVector.from_overrides(
        wall_time_ms=1_000_000,
        active_time_ms=1_000_000,
        tool_cost_units=10_000,
        search_queries=100,
        page_reads=100,
        site_rate_units=100,
        model_retries=100,
        tool_retries=100,
        protocol_corrections=100,
        main_lease_ms=1_000_000,
        child_lease_ms=1_000_000,
        artifact_bytes=30_000_000,
        model_projection_bytes=30_000_000,
        ui_projection_bytes=1_000_000,
        step_working_set_bytes=30_000_000,
        database_write_bytes=30_000_000,
    )
    step = continuation.model_copy(update={"main_lease_ms": 120_000})
    return BudgetPolicySnapshot.create(
        policy_ref="policy:test-production-tool-loop",
        settings_revision=base.settings_revision,
        admission_task_settings_sha256=(
            base.admission_task_settings_sha256
        ),
        hard_limits=hard,
        # This production-loop fixture funds several Steps plus one nested tool
        # Attempt up front; B06 still constrains every reservation by root hard
        # remaining and reviews each continuation independently.
        initial_soft_tranche=hard,
        maximum_step_attempt_reservation=step,
        # The managed Child capacity is three Step-sized tranches.  Keep the
        # fixture's continuation envelope large enough for that framework-only
        # aggregate instead of relying on provider telemetry dimensions.
        maximum_continuation_tranche=hard,
        closure_tranche=base.closure_tranche,
        minimum_marginal_value_bps=base.minimum_marginal_value_bps,
        soft_warning_remaining_bps=base.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=base.fuse_on_unknown_dimensions,
    )


def _progress(*, tool_call: ToolCallProposal | None = None) -> ProgressProposal:
    return ProgressProposal(
        summary="Advance the bounded production tool-loop check.",
        evidence_refs=(_artifact(),),
        unresolved_item_refs=(),
        requested_tranche=_continuation_request(),
        next_actions=("Continue the autonomous agent loop.",),
        stop_conditions=("Stop if the durable tool binding changes.",),
        tool_call=tool_call,
    )


def test_provider_projection_rejects_illegal_tool_call_combinations() -> None:
    tool_call = ToolCallProposal(
        descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
        arguments={
            "query": "primary record",
            "intent": {
                "purpose": "Locate the primary record",
                "unknowns": ["Where is the record?"],
            },
            "query_cluster": ["primary record"],
        },
    )
    allocation = ChildAllocationProposal(
        candidate_ref="candidate:one",
        objective="Complete one bounded Child assignment.",
        completion_contract=AcceptanceContract(
            summary="Return one result.",
            criteria=("Commit one durable result.",),
        ),
        proposed_model_option_ref="model:test",
        selection_reason="The frozen Plan marks this as a Child candidate.",
        requested_tranche=BudgetVector(wall_time_ms=1),
    )
    with pytest.raises(ValidationError, match="call a tool and allocate Children"):
        _progress(tool_call=tool_call).model_copy(
            update={"child_allocations": (allocation,)}
        )

    evidence = _artifact()
    terminal = TerminalProposal(
        disposition=TerminalDisposition.COMPLETED,
        summary="The bounded check is complete.",
        acceptance_review=(
            AcceptanceEvidenceProposal(
                acceptance_criterion_sha256="2" * 64,
                evidence_refs=(evidence,),
                review_note="The durable evidence was checked.",
            ),
        ),
        overall_evidence_refs=(evidence,),
        self_review="The terminal proposal was checked.",
    )
    with pytest.raises(ValidationError, match="only a progress proposal"):
        ProviderProposalProjection(
            proposal=terminal,
            progress=_progress(tool_call=tool_call),
            step_outcome=StepOutcome.COMPLETED,
            decoder_ref="decoder:test",
        )
    with pytest.raises(ValidationError, match="Extra inputs are not permitted"):
        ToolCallProposal.model_validate(
            {
                **tool_call.model_dump(mode="json"),
                "authority_ref": "model:forged-authority",
            }
        )


def _receipt_copy(receipt, **changes):
    values = {
        field_name: getattr(receipt, field_name)
        for field_name in type(receipt).model_fields
    }
    values.update(changes)
    return SimpleNamespace(**values)




def _usage() -> dict[str, int]:
    values = dict.fromkeys(BudgetVector.model_fields, 0)
    values.update(input_tokens=2, output_tokens=1, total_tokens=3)
    return values


class _ProductionToolLoopProvider:
    def __init__(self) -> None:
        self.kernel = None
        self.calls: list[str] = []
        self.step_ids: list[str] = []
        self.prompts: list[dict[str, object]] = []
        self.next_step_entered = threading.Event()
        self.release = threading.Event()
        self.shutdown = threading.Event()

    @staticmethod
    def _response(*, proposal: ProgressProposal):
        compact = proposal.model_dump(mode="json")
        compact.pop("schema_version", None)
        if compact.get("tool_call") is not None:
            compact["tool_call"].pop("schema_version", None)
        compact.pop("requested_tranche", None)
        compact.pop("requested_compaction_target_tokens", None)
        text = canonical_json_bytes(
            {"kind": "progress", "proposal": compact}
        ).decode("utf-8")
        decoded = decode_managed_provider_generation_text(text)
        assert decoded["proposal_kind"] == "progress"
        return {
            "data": {"text": text},
            "artifacts": [],
            "usage": _usage(),
        }

    def execute(self, request, _model):
        assert isinstance(request.input["messages"], list)
        wire = ManagedProviderWire(
            response_schema_sha256=managed_provider_response_schema_sha256(),
            messages=tuple(request.input["messages"]),
            parameters=dict(request.parameters),
        )
        task_state = ModelFacingTaskState.model_validate_json(
            wire.messages[1]["content"]
        )
        prompt = task_state.model_dump(mode="json")
        self.calls.append(request.job_id)
        self.step_ids.append(request.step_id)
        self.prompts.append(prompt)
        kernel = self.kernel
        assert kernel is not None

        if len(self.calls) == 1:
            assert {item["name"] for item in prompt["tools"]} == {
                "web.open",
                "web.search",
            }
            assert {item["descriptor_ref"] for item in prompt["tools"]} == {
                WEB_SEARCH_DESCRIPTOR_REF,
                WEB_OPEN_DESCRIPTOR_REF,
            }
            call = ToolCallProposal(
                descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
                arguments={
                    "query": "primary record",
                    "intent": {
                        "purpose": "Locate the primary record",
                        "unknowns": ["Where is the record?"],
                    },
                    "query_cluster": ["different record"],
                },
            )
            progress = _progress().model_copy(
                update={
                    "evidence_refs": (),
                    "tool_call": call,
                }
            )
            return self._response(
                proposal=progress,
            )

        self.next_step_entered.set()
        self.release.wait(timeout=10)
        if self.shutdown.is_set():
            raise RuntimeError("test provider interrupted for kernel shutdown")
        progress = _progress().model_copy(
            update={"evidence_refs": ()}
        )
        return self._response(proposal=progress)

    def abort(self) -> ProviderAbortResult:
        self.shutdown.set()
        self.release.set()
        return ProviderAbortResult(
            provider_interrupted=True,
            resources_released=True,
            diagnostic="test provider released",
        )

    def close(self) -> None:
        self.release.set()


