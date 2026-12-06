"""Current-task proposal boundary, without historical transaction identities."""
from __future__ import annotations

import copy
import json
import re
from dataclasses import dataclass
from itertools import islice
from typing import Literal

from jsonschema import Draft202012Validator
from pydantic import Field, field_validator

from .contracts import BudgetVector, ChildAllocationProposal, TerminalDisposition, WorkbenchV2Contract, canonical_sha256, validate_delivery_text
from .managed_provider_wire import (
    _COMPACT_PAYLOAD_SCHEMA, _PAYLOAD_SCHEMA, _expand_compact_value,
    _kind_selected_generation_schema, _normalize_model_generated_value,
    _parse_managed_provider_text, _rewrite_generation_evidence_refs,
    ManagedProviderWireError,
)
from .planning import ProgressProposal
from .main_agent import TerminalProposal
from .consultation import ConsultationDraft
from .prompting import task_terminal_example


def _current_schema():
    schema = copy.deepcopy(_COMPACT_PAYLOAD_SCHEMA)
    definitions = schema["$defs"]
    for name, fields in (
        ("ProgressProposal", ("requested_tranche", "requested_compaction_target_tokens")),
        ("ChildAllocationProposal", ("requested_tranche",)),
        ("ChildResultReviewProposal", ("child_result_record_id", "child_result_sha256")),
        ("AcceptanceEvidenceProposal", ("acceptance_criterion_sha256",)),
    ):
        definition = definitions[name]
        for field in fields:
            definition["properties"].pop(field, None)
        definition["required"] = [field for field in definition["required"] if field not in fields]
    definitions["ArtifactRef"] = {"type": "string", "minLength": 1}
    # Reviews bind to criteria by position; identical wording is not a duplicate
    # identity after the framework-owned criterion hashes leave the wire.
    definitions["TerminalProposal"]["properties"]["acceptance_review"].pop("uniqueItems", None)
    return schema


_SCHEMA = _current_schema()
_VALIDATORS = {kind: Draft202012Validator(_kind_selected_generation_schema(_SCHEMA, {"kind": kind}))
               for kind in ("progress", "terminal", "consultation")}

_KNOWN_FIELDS = {"kind", "proposal"} | {
    key for definition in _SCHEMA["$defs"].values()
    for key in definition.get("properties", {})
}
class CurrentChildResult(WorkbenchV2Contract):
    """A child's reported result, not a verified root acceptance record."""

    disposition: Literal[TerminalDisposition.COMPLETED, TerminalDisposition.FAILED, TerminalDisposition.BLOCKED]
    summary: str = Field(min_length=1, max_length=16_384)

    @field_validator("summary")
    @classmethod
    def validate_summary(cls, value):
        return validate_delivery_text(value, field_name="summary")


_CHILD_TERMINAL_VALIDATOR = Draft202012Validator({
    "type": "object", "additionalProperties": False, "required": ["kind", "proposal"],
    "properties": {"kind": {"const": "terminal"}, "proposal": CurrentChildResult.model_json_schema()},
})


class CurrentProposalError(ManagedProviderWireError):
    def __init__(self, issues):
        super().__init__("proposal schema is invalid")
        self.issues = issues


def _safe_path(parts):
    # Unknown keys and instance values can contain secrets or arbitrary instructions.
    return "$" + "".join(f"[{part}]" if isinstance(part, int) else
        "." + (part if part in _KNOWN_FIELDS else "<key>") for part in list(parts)[:12])


def _schema_issue(error):
    path = list(error.absolute_path)
    rule = error.validator
    expected = "Match the disclosed schema."
    if rule == "required":
        # Match only schema-authored names; never forward jsonschema's raw message.
        missing = next(key for key in error.validator_value
            if error.message == f"{key!r} is a required property")
        path.append(missing)
        required_type = error.schema.get("properties", {}).get(missing, {}).get("type")
        expected = "Required field at this location." + (" Expected JSON type: " + required_type if isinstance(required_type, str) else "")
    elif rule == "additionalProperties":
        extras = set(error.instance) - set(error.schema.get("properties", {}))
        if len(extras) == 1:
            path.append(next(iter(extras)))
        expected = "Remove unexpected fields; allowed fields: " + ", ".join(error.schema.get("properties", {}))
    elif rule == "type":
        expected = "Expected JSON type: " + str(error.validator_value)
    elif rule in {"enum", "const"}:
        expected = "Allowed value(s): " + json.dumps(error.validator_value)
    elif rule in {"minLength", "maxLength", "minItems", "maxItems", "uniqueItems", "pattern"}:
        expected = rule + ": " + str(error.validator_value)
    return {"path": _safe_path(path), "rule": rule, "expected": expected[:600]}


def current_protocol_feedback(error, *, child_result=False):
    """Bounded repair guidance, without exception reprs or model-authored values."""
    cause = error.__cause__
    if isinstance(error, CurrentProposalError):
        issues = error.issues
    elif isinstance(cause, json.JSONDecodeError):
        issues = [{"path": "$", "rule": "json_syntax", "line": cause.lineno,
            "column": cause.colno, "expected": "One complete JSON object with all delimiters closed; no prose or code fences."}]
    else:
        safe_reasons = {
            "proposal kind is not allowed", "evidence reference was not disclosed",
            "child result was not disclosed", "tool was not disclosed",
            "child capacity is unavailable", "child allocation exceeds disclosed scope",
            "acceptance review does not cover each criterion",
            "managed provider result contains a duplicate object key",
            "managed provider result contains a non-finite number",
            "managed provider result root is not an object",
        }
        reason = str(error)
        issues = [{"path": "$", "rule": "protocol", "expected": reason if reason in safe_reasons
            else "Match the disclosed field types, scope, and proposal constraints."}]
    instruction = (
        "Return one corrected JSON response, not a patch. Match the reported issues. "
        "The terminal example shows shape only. "
        + ("For a Child terminal result, use disposition and a natural-language summary."
           if child_result else "For a terminal result, self_review belongs directly to proposal.")
    )
    return {"error": "provider_protocol_invalid", "issues": issues, "instruction": instruction,
        "terminal_shape_example": task_terminal_example(child_result=child_result)}


@dataclass(frozen=True, slots=True)
class ApprovedChildAllocation:
    allocation: ChildAllocationProposal
    skill_offer: object | None = None


@dataclass(frozen=True, slots=True)
class CurrentProposal:
    proposal_kind: str
    proposal: ProgressProposal | TerminalProposal | ConsultationDraft | CurrentChildResult
    child_reviews: tuple[dict, ...] = ()
    model_content: dict | None = None
    approved_child_allocations: tuple[ApprovedChildAllocation, ...] = ()

    def model_dump(self, *, mode="json"):
        if self.model_content is not None:
            return self.model_content
        proposal = self.proposal.model_dump(mode=mode)
        if self.child_reviews:
            proposal["child_result_reviews"] = list(self.child_reviews)
        return {"kind": self.proposal_kind, "proposal": proposal}


def accept_current_proposal(text, *, state, evidence=(), child_tranche: BudgetVector | None = None,
                            child_result=False, sequence_skill_offers=()):
    """Validate only explicit structured instructions, never natural prose paths."""
    parsed = _parse_managed_provider_text(text)
    parsed = _normalize_model_generated_value(parsed, _SCHEMA, definitions=_SCHEMA["$defs"])
    if not isinstance(parsed, dict) or parsed.get("kind") not in state.work_guidance.response_options:
        raise ManagedProviderWireError("proposal kind is not allowed")
    kind = parsed["kind"]
    model_content = copy.deepcopy(parsed)
    offered_skills = []
    by_ref = {offer.pin.content_pin: offer for offer in sequence_skill_offers}
    # This selector is model intent only. The original allocation checks and
    # runtime-owned tranche still decide whether a child can start.
    if kind == "progress" and isinstance(parsed.get("proposal"), dict):
        values = parsed["proposal"].get("child_allocations", ())
        if isinstance(values, list):
            for allocation in values:
                selected = None
                if isinstance(allocation, dict) and "skill_ref" in allocation:
                    ref = allocation.pop("skill_ref")
                    if type(ref) is not str or ref not in by_ref:
                        raise ManagedProviderWireError("child allocation exceeds disclosed scope")
                    selected = by_ref[ref]
                offered_skills.append(selected)
    if (child_result and kind == "terminal" and isinstance(parsed.get("proposal"), dict)
            and set(parsed["proposal"]) <= {"disposition", "summary"}):
        errors = list(islice(_CHILD_TERMINAL_VALIDATOR.iter_errors(parsed), 4))
        if errors:
            raise CurrentProposalError([_schema_issue(error) for error in errors])
        return CurrentProposal(kind, CurrentChildResult.model_validate(parsed["proposal"], strict=False),
                               model_content=copy.deepcopy(parsed))
    errors = list(islice(_VALIDATORS[kind].iter_errors(parsed), 4))
    if errors:
        raise CurrentProposalError([_schema_issue(error) for error in errors])
    disclosed = {item.artifact_ref: item for item in evidence}

    def hydrate(reference):
        if reference not in disclosed or reference not in state.evidence_refs:
            raise ManagedProviderWireError("evidence reference was not disclosed")
        return disclosed[reference].model_dump(mode="json")

    parsed = _rewrite_generation_evidence_refs(parsed, hydrate)
    proposal = parsed["proposal"]
    child_reviews = ()
    if kind == "progress":
        child_reviews = tuple(proposal.pop("child_result_reviews", ()))
        children = {item.assignment_id for item in state.history if item.kind == "child"}
        if any(item["assignment_id"] not in children for item in child_reviews):
            raise ManagedProviderWireError("child result was not disclosed")
        call = proposal.get("tool_call")
        if call is not None and call["descriptor_ref"] not in {item["descriptor_ref"] for item in state.tools}:
            raise ManagedProviderWireError("tool was not disclosed")
        allocations = proposal.get("child_allocations", ())
        guidance = state.child_guidance
        if allocations:
            if guidance is None or child_tranche is None or len(allocations) > guidance.available_allocations:
                raise ManagedProviderWireError("child capacity is unavailable")
            candidates = {item.candidate_ref: item.objective for item in guidance.candidates}
            for allocation in allocations:
                if (allocation["proposed_model_option_ref"] not in guidance.model_options
                        or not set(allocation.get("capability_subset", ())) <= set(guidance.capability_options)
                        or (candidates and candidates.get(allocation["candidate_ref"]) != allocation["objective"])):
                    raise ManagedProviderWireError("child allocation exceeds disclosed scope")
                allocation["requested_tranche"] = child_tranche.model_dump(mode="json")
    elif kind == "terminal":
        reviews = proposal["acceptance_review"]
        if len(reviews) != len(state.acceptance.criteria):
            raise ManagedProviderWireError("acceptance review does not cover each criterion")
        for criterion, review in zip(state.acceptance.criteria, reviews, strict=True):
            review["acceptance_criterion_sha256"] = canonical_sha256(criterion)
    definition = _PAYLOAD_SCHEMA["$defs"][_PAYLOAD_SCHEMA["discriminator"]["mapping"][kind].split("/")[-1]]
    expanded = _expand_compact_value(proposal, definition["properties"]["proposal"])
    model = {"progress": ProgressProposal, "terminal": TerminalProposal, "consultation": ConsultationDraft}[kind]
    accepted = model.model_validate(expanded, strict=False)
    approved = tuple(ApprovedChildAllocation(item, selected)
                     for item, selected in zip(accepted.child_allocations, offered_skills, strict=True)) if (
                         kind == "progress" and accepted.child_allocations) else ()
    return CurrentProposal(kind, accepted, child_reviews, model_content, approved)
