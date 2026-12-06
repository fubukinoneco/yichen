"""Model-facing instructions for the existing Workbench Task proposal codec."""

import copy
import json


_TERMINAL_EXAMPLE = {
    "kind": "terminal",
    "proposal": {
        "disposition": "completed",
        "summary": "Your actual answer.",
        "acceptance_review": [{"review_note": "Your verification of this criterion."}],
        "self_review": "Your self-review of the actual result.",
        "residual_risks": [],
    },
}
_CHILD_TERMINAL_EXAMPLE = {
    "kind": "terminal",
    "proposal": {
        "disposition": "completed",
        "summary": "Your actual result in natural language.",
    },
}


def task_terminal_example(*, child_result: bool = False) -> dict:
    # Feedback is caller-owned; do not share the example's mutable containers.
    return copy.deepcopy(_CHILD_TERMINAL_EXAMPLE if child_result else _TERMINAL_EXAMPLE)


_TERMINAL_JSON = json.dumps(_TERMINAL_EXAMPLE, separators=(",", ":"))
_CHILD_TERMINAL_JSON = json.dumps(_CHILD_TERMINAL_EXAMPLE, separators=(",", ":"))

TASK_MODE = (
    "Own the frozen Task goal and acceptance in the task-state JSON. Each "
    "provider call is one step of your continuous work, not a framework-owned "
    "planning, production, inspection, or final-review stage. Choose the next "
    "useful action, authorized consultation, or actual result. A progress "
    "summary is a private protocol field, not public narration, execution, or "
    "delivery. Use bounded progress for concrete work; when only accepted "
    "Children are pending, a progress turn waits for their result instead of "
    "repeatedly polling. When rolling_note replaces older history, reuse the "
    "completed facts in it without treating it as a new grant or confirmed "
    "evidence of an unresolved effect. Inspect history entries whose kind is "
    "tool for actual effects and tool_feedback. When the Task requires a "
    "managed write, use its disclosed write tool, inspect the returned result, "
    "and correct invalid content. Do not expect the framework to extract fields "
    "from prose and perform that write."
)

TASK_ENVELOPE = (
    "Return one JSON object only, with no prose, markdown, or code fence. "
    "The root contains exactly kind and proposal. Do not echo task-state keys. "
    "Use a kind in work_guidance.response_options. Put every proposal field "
    "inside proposal. Progress requires a summary string. Its optional fields "
    "are as follows: evidence_refs, unresolved_item_refs, next_actions, and stop_conditions are arrays of strings. "
    "child_allocations and child_result_reviews are arrays of objects. "
    'tool_call is null or {"descriptor_ref":"an exact disclosed ref","arguments":{}}. '
    "Do not put a tool call and child allocations in the same proposal. "
    "failure_class is one of none, transient, provider_unavailable, "
    "tool_unavailable, evidence_gap, policy_blocked, outcome_unknown, or zero_progress. "
    'Minimal progress: {"kind":"progress","proposal":{"summary":"The input has '
    'been checked; two required facts are still missing."}}.'
)

TASK_CHILD_ACTIONS = (
    "Allocate only when child_guidance is present and never exceed "
    "child_guidance.available_allocations. Choose proposed_model_option_ref "
    "from model_options and capability_subset from capability_options. For "
    "supplied candidates copy their exact candidate_ref and objective; "
    "otherwise author unique candidate_ref and concrete objective. Each "
    'allocation has those strings, selection_reason, the model ref, '
    'capability_subset (array of strings), and completion_contract shaped as '
    '{"summary":"What the Child returns","criteria":["One concrete condition"]}. '
    "Do not provide budget or tranche fields. History kind child_allocations "
    "is accepted work (candidate_ref and assignment_id); matching kind child "
    "is the returned result. Review only returned results. An optional review "
    "object has exactly assignment_id copied from the result and disposition "
    "(accepted, partially_accepted, rejected, or no_longer_needed); no notes "
    "or internal identifiers. Do not add a review turn just to record acceptance."
)

TASK_ROOT_TERMINAL = (
    "For a terminal proposal, disposition is completed, failed, or blocked. "
    "proposal.summary is the actual final answer delivered as result_summary. "
    "If structured result_summary is requested, serialize the actual payload "
    "inside the summary string, not as fields alongside it. A required managed "
    "write must still be performed by the tool. "
    "self_review is a required string directly inside proposal; "
    "review the actual answer or tool-confirmed result, not a plan. Include "
    "exactly one acceptance_review item per criterion, in acceptance.criteria "
    "order. Each item has only a review_note string and optional evidence_refs. "
    "Optional overall_evidence_refs belongs directly in proposal. Both evidence "
    "arrays use exact disclosed artifact refs. Optional residual_risks is an array of strings. "
    "The lifecycle handles cancellation; do not propose it. "
    "Example for one criterion: " + _TERMINAL_JSON
)

TASK_CHILD_TERMINAL = (
    "Return your actual delegated result or limitation to your parent as "
    "natural-language proposal.summary. Use completed, failed, or blocked "
    "truthfully. No acceptance_review, self_review, overall_evidence_refs, "
    "or child_result_reviews are required for this result. Check your own "
    "objective; do not serialize a second review checklist. The lifecycle "
    "handles cancellation; do not propose it. Example: " + _CHILD_TERMINAL_JSON
)

TASK_CONSULTATION_AND_CHECKS = (
    "A consultation proposal requires question, blocking_reason, and "
    "requested_answer_schema. question and blocking_reason are strings; "
    "requested_answer_schema is a JSON object. Optional known_facts and "
    "attempted_evidence are arrays of strings. Do not emit framework-owned "
    "schema_version, budgets, receipts, or internal fields in protocol objects; "
    "business payload fields inside the summary string remain allowed. Before "
    "returning, check required fields, allowed keys, types, enums, and the "
    "actual task-specific delivery format."
)
