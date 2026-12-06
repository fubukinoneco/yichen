from __future__ import annotations

import json
from collections.abc import Mapping, Sequence

from .artifacts import (
    ArtifactDescriptor,
    OutputProjectionPolicy,
    OutputProjectorRegistry,
    ProjectionDraft,
    validate_model_projection_business_payload,
    validate_model_projection_business_text,
    validate_model_projection_payload,
)
from .contracts import JsonValue, canonical_json_bytes, _thaw_json_containers
from .planning import ProgressProposal


PROVIDER_WORK_PRODUCT_PROJECTOR_REF = "workbench.provider-work-product.v1"
PROVIDER_WORK_PRODUCT_PROJECTOR_REVISION = 1


_ASSISTANT_TURN_KEYS = frozenset(
    {
        "summary", "evidence_refs", "failure_class", "next_actions",
        "stop_conditions", "child_allocations", "child_result_reviews", "tool_call",
    }
)
_CHILD_ALLOCATION_KEYS = frozenset(
    {
        "candidate_ref", "objective", "completion_contract", "selection_reason",
        "proposed_model_option_ref", "capability_subset",
    }
)
_COMPLETION_CONTRACT_KEYS = frozenset(
    {"summary", "criteria", "forbidden_outcomes", "output_schema_ref"}
)
_PROVIDER_PROJECTION_KEYS = frozenset({"surface", "result", "work_product"})
_PROVIDER_RESULT_KEYS = frozenset(
    {
        "artifact_ref", "content_sha256", "media_type", "size_bytes",
        "call_ref", "result_ref", "provenance_ref",
    }
)


def _plain_json(value: object) -> JsonValue:
    return json.loads(canonical_json_bytes(value))


def _assistant_turn_from_progress(proposal: ProgressProposal) -> dict[str, JsonValue]:
    """Project only the business-visible content authored for one agent turn."""

    allocations: list[JsonValue] = []
    for allocation in proposal.child_allocations:
        contract = allocation.completion_contract
        allocations.append(
            {
                "candidate_ref": allocation.candidate_ref,
                "objective": allocation.objective,
                "completion_contract": {
                    "summary": contract.summary,
                    "criteria": list(contract.criteria),
                    "forbidden_outcomes": list(contract.forbidden_outcomes),
                    "output_schema_ref": contract.output_schema_ref,
                },
                "proposed_model_option_ref": allocation.proposed_model_option_ref,
                "selection_reason": allocation.selection_reason,
                "capability_subset": list(allocation.capability_subset),
            }
        )
    tool_call: JsonValue = None
    if proposal.tool_call is not None:
        tool_call = {
            "descriptor_ref": proposal.tool_call.descriptor_ref,
            "arguments": _thaw_json_containers(proposal.tool_call.arguments),
        }
    turn: dict[str, JsonValue] = {
        "summary": proposal.summary,
        "evidence_refs": [item.artifact_ref for item in proposal.evidence_refs],
        "failure_class": proposal.failure_class.value,
        "next_actions": list(proposal.next_actions),
        "stop_conditions": list(proposal.stop_conditions),
        "child_allocations": allocations,
        "child_result_reviews": [
            {"assignment_id": item.assignment_id, "disposition": item.disposition.value}
            for item in proposal.child_result_reviews
        ],
        "tool_call": tool_call,
    }
    return turn


def provider_assistant_turn(canonical_payload: bytes) -> dict[str, JsonValue] | None:
    """Recover one nonterminal Main response without framework-added protocol fields."""

    envelope = json.loads(canonical_payload)
    if not isinstance(envelope, Mapping) or envelope.get("outcome_kind") != "succeeded":
        return None
    output = envelope.get("provider_output")
    data = output.get("data") if isinstance(output, Mapping) else None
    if (
        not isinstance(data, Mapping)
        or data.get("proposal_kind") != "progress"
    ):
        return None
    proposal = data.get("proposal")
    if not isinstance(proposal, Mapping):
        return None
    parsed = ProgressProposal.model_validate(proposal, strict=False)
    return _assistant_turn_from_progress(parsed)


def _is_string_sequence(value: object) -> bool:
    return (
        isinstance(value, Sequence)
        and not isinstance(value, (str, bytes, bytearray))
        and all(isinstance(item, str) for item in value)
    )


def validate_provider_assistant_turn(value: object) -> None:
    """Validate the sole durable model-facing shape for a prior Main turn."""

    if not isinstance(value, Mapping) or set(value) != _ASSISTANT_TURN_KEYS:
        raise ValueError("provider assistant turn shape is invalid")
    if not isinstance(value["summary"], str) or not value["summary"]:
        raise ValueError("provider assistant turn summary is invalid")
    for field in ("evidence_refs", "next_actions", "stop_conditions"):
        if not _is_string_sequence(value[field]):
            raise ValueError(f"provider assistant turn {field} is invalid")
    if not isinstance(value["failure_class"], str):
        raise ValueError("provider assistant turn failure class is invalid")
    allocations = value["child_allocations"]
    if not isinstance(allocations, Sequence) or isinstance(
        allocations, (str, bytes, bytearray)
    ):
        raise ValueError("provider assistant turn Child allocations are invalid")
    for allocation in allocations:
        if not isinstance(allocation, Mapping) or set(allocation) != _CHILD_ALLOCATION_KEYS:
            raise ValueError("provider assistant turn Child allocation shape is invalid")
        if any(
            not isinstance(allocation[field], str) or not allocation[field]
            for field in (
                "candidate_ref", "objective", "proposed_model_option_ref",
                "selection_reason",
            )
        ) or not _is_string_sequence(allocation["capability_subset"]):
            raise ValueError("provider assistant turn Child allocation is invalid")
        contract = allocation["completion_contract"]
        if not isinstance(contract, Mapping) or set(contract) != _COMPLETION_CONTRACT_KEYS:
            raise ValueError("provider assistant turn completion contract shape is invalid")
        if (
            not isinstance(contract["summary"], str)
            or not _is_string_sequence(contract["criteria"])
            or not _is_string_sequence(contract["forbidden_outcomes"])
            or (
                contract["output_schema_ref"] is not None
                and not isinstance(contract["output_schema_ref"], str)
            )
        ):
            raise ValueError("provider assistant turn completion contract is invalid")
    reviews = value["child_result_reviews"]
    if not isinstance(reviews, Sequence) or isinstance(
        reviews, (str, bytes, bytearray)
    ):
        raise ValueError("provider assistant turn Child reviews are invalid")
    for review in reviews:
        if (
            not isinstance(review, Mapping)
            or set(review) != {"assignment_id", "disposition"}
            or not all(isinstance(item, str) and item for item in review.values())
        ):
            raise ValueError("provider assistant turn Child review is invalid")
    tool_call = value["tool_call"]
    if tool_call is not None and (
        not isinstance(tool_call, Mapping)
        or set(tool_call) != {"descriptor_ref", "arguments"}
        or not isinstance(tool_call["descriptor_ref"], str)
        or not isinstance(tool_call["arguments"], Mapping)
    ):
        raise ValueError("provider assistant turn tool call is invalid")

    business_text = [
        value["summary"],
        *value["next_actions"],
        *value["stop_conditions"],
    ]
    controlled: dict[str, JsonValue] = {
        "evidence_refs": list(value["evidence_refs"]),
        "failure_class": value["failure_class"],
        "child_allocations": [],
        "child_result_reviews": _plain_json(value["child_result_reviews"]),
        "tool_call": (
            None
            if tool_call is None
            else {"descriptor_ref": tool_call["descriptor_ref"]}
        ),
    }
    controlled_allocations = controlled["child_allocations"]
    assert isinstance(controlled_allocations, list)
    for allocation in allocations:
        contract = allocation["completion_contract"]
        assert isinstance(contract, Mapping)
        business_text.extend(
            (
                allocation["objective"],
                allocation["selection_reason"],
                contract["summary"],
                *contract["criteria"],
                *contract["forbidden_outcomes"],
            )
        )
        controlled_allocations.append(
            {
                "candidate_ref": allocation["candidate_ref"],
                "proposed_model_option_ref": allocation["proposed_model_option_ref"],
                "capability_subset": list(allocation["capability_subset"]),
                "output_schema_ref": contract["output_schema_ref"],
            }
        )
    for item in business_text:
        validate_model_projection_business_text(item)
    if tool_call is not None:
        validate_model_projection_business_payload(tool_call["arguments"])
    validate_model_projection_payload(controlled)


def validate_provider_work_product_projection(value: object) -> None:
    """Validate one provider projection by its registered field semantics."""

    if not isinstance(value, Mapping) or set(value) != _PROVIDER_PROJECTION_KEYS:
        raise ValueError("provider work-product projection shape is invalid")
    result = value["result"]
    if (
        value["surface"] != "model"
        or not isinstance(result, Mapping)
        or set(result) != _PROVIDER_RESULT_KEYS
    ):
        raise ValueError("provider work-product result metadata is invalid")
    digest = result["content_sha256"]
    if (
        not isinstance(digest, str)
        or len(digest) != 64
        or any(character not in "0123456789abcdef" for character in digest)
        or result["artifact_ref"] != f"artifact:{digest}"
        or not isinstance(result["size_bytes"], int)
        or isinstance(result["size_bytes"], bool)
        or result["size_bytes"] < 0
        or any(
            not isinstance(result[field], str) or not result[field]
            for field in (
                "media_type", "call_ref", "result_ref", "provenance_ref",
            )
        )
    ):
        raise ValueError("provider work-product result metadata is invalid")
    validate_model_projection_payload(
        {"surface": value["surface"], "result": _plain_json(result)}
    )
    product = value["work_product"]
    if product is None:
        return
    if not isinstance(product, Mapping) or set(product) != {"assistant_turn"}:
        raise ValueError("provider work-product content is invalid")
    validate_provider_assistant_turn(product["assistant_turn"])


class _ProviderWorkProductProjector:
    def project(
        self, *, descriptor: ArtifactDescriptor, canonical_payload: bytes,
        policy: OutputProjectionPolicy,
    ) -> ProjectionDraft:
        assistant_turn = provider_assistant_turn(canonical_payload)
        return self._project(descriptor=descriptor, assistant_turn=assistant_turn)

    def project_prepared(self, *, descriptor, prepared, policy) -> ProjectionDraft:
        from .provider_runtime import ProviderCanonicalResultEnvelope

        source = prepared.source
        if type(source) is ProviderCanonicalResultEnvelope:
            payload = source.accepted_managed_payload()
            assistant_turn = (
                _assistant_turn_from_progress(payload.proposal)
                if payload.proposal_kind == "progress" else None
            )
            return self._project(descriptor=descriptor, assistant_turn=assistant_turn)
        return self.project(descriptor=descriptor, canonical_payload=prepared.encoded, policy=policy)

    def _project(self, *, descriptor, assistant_turn) -> ProjectionDraft:
        result = {
            "artifact_ref": descriptor.artifact.artifact_ref,
            "content_sha256": descriptor.artifact.sha256,
            "media_type": descriptor.artifact.media_type,
            "size_bytes": descriptor.artifact.size_bytes,
            "call_ref": descriptor.call_ref,
            "result_ref": descriptor.result_ref,
            "provenance_ref": descriptor.provenance.provenance_ref,
        }
        work_product = (
            {"assistant_turn": assistant_turn} if assistant_turn is not None else None
        )
        return ProjectionDraft(
            model={
                "surface": "model", "result": result,
                "work_product": work_product,
            },
            ledger={
                "surface": "ledger", "result": result,
                "descriptor_sha256": descriptor.descriptor_sha256,
            },
            ui_diagnostic={
                "surface": "ui_diagnostic", "result": result,
                "has_work_product": assistant_turn is not None,
            },
        )


def register_provider_work_product_projector(registry: OutputProjectorRegistry) -> None:
    policy = OutputProjectionPolicy.create(
        policy_ref="policy:provider-work-product-v1", policy_revision=1,
        model_max_bytes=1024 * 1024, secondary_model_max_bytes=1024 * 1024,
        ledger_max_bytes=4096, ui_max_bytes=4096,
        text_head_characters=1024, text_tail_characters=512,
    )
    registry.register(
        projector_ref=PROVIDER_WORK_PRODUCT_PROJECTOR_REF,
        projector_revision=PROVIDER_WORK_PRODUCT_PROJECTOR_REVISION,
        projector=_ProviderWorkProductProjector(), policy=policy,
    )
