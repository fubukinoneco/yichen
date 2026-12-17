"""Compare two live owner policies for a human-approved, annotated proposal.

This is not an authorization entry point: the caller owns the one-use decision,
revalidates the original proposal and checks its turn, epoch and policy stamps.
"""

from .agents import AGENT_DESCRIPTOR_REF
from .contracts import ToolCapability
from .engineering_tools import ENGINEERING_TOOLS
from .storage import canonical
from .tools import SIBLING_CREATE_DESCRIPTOR_REF
from .workbench_conversation_control import ACTION_REFS


def _fixed(mapping, varying):
    return canonical({key: value for key, value in mapping.items() if key not in varying})


def same_approved_effect(ref, approved_args, proposed_args, approved_policy, proposed_policy):
    policies = (approved_policy, proposed_policy)
    if not all(isinstance(p, ToolCapability) and p.disposition in {"covered", "approvable"}
               and p.effect_revision and type(p.preview) is dict and not p.hard_deny_reason for p in policies):
        return False
    guards = ("disposition", "custom", "requires_human_approval", "review_risk",
              "review_risk_reason", "review_risk_revision")
    if any(canonical(getattr(approved_policy, k)) != canonical(getattr(proposed_policy, k)) for k in guards):
        return False
    if type(approved_args) is not dict or type(proposed_args) is not dict:
        return False
    before, after = (p.preview for p in policies)
    action = ACTION_REFS.get(ref)
    spec = ENGINEERING_TOOLS.get(ref)
    field, projections = None, set()
    if action:
        if before.get("operation") != action or after.get("operation") != action:
            return False
        if action in {"send", "draft_edit"}:
            field, projections = "text", {"text_excerpt", "text_characters", "text_truncated", "text_sha256"}
        elif action == "draft_patch":
            field, projections = "replace", {"replace_excerpt", "replace_characters", "replace_truncated", "replace_sha256"}
        elif action == "create":
            field, projections = "title", {"title"}
        elif action in {"history", "agents", "targets", "draft_read"}:
            field, projections = "limit", {"limit"}
    elif ref == SIBLING_CREATE_DESCRIPTOR_REF and approved_policy.effect_revision == proposed_policy.effect_revision:
        field, projections = "title", {"title"}
    elif ref == AGENT_DESCRIPTOR_REF and approved_args.get("action") in {"send", "continue"}:
        if before.get("action") != approved_args["action"]:
            return False
        field, projections = "text", {"text_excerpt"}
    elif spec and approved_policy.effect_revision == proposed_policy.effect_revision:
        if before.get("operation") != spec.action or not before.get("target"):
            return False
        if spec.action in {"write_text", "append_text"}:
            field = "content"
            projections = {"content_preview", "content_truncated", "content_sha256", "content_characters"}
        elif spec.action == "replace_text":
            field = "replacements"
            projections = {"replacements_preview", "replacements_truncated", "replacements_sha256"}
    if not field or _fixed(before, projections) != _fixed(after, projections):
        return False
    if _fixed(approved_args, {field}) != _fixed(proposed_args, {field}):
        return False
    if field == "limit":
        # The owner's validated preview supplies the default for an omitted limit.
        old, new = before.get("limit"), after.get("limit")
        return (type(old) is int and type(new) is int and 0 < new <= old and
                canonical(approved_args.get(field, old)) == canonical(old) and
                canonical(proposed_args.get(field, new)) == canonical(new))
    if field not in approved_args or field not in proposed_args:
        return False
    old, new = approved_args[field], proposed_args[field]
    if field == "replacements":
        return (type(old) is list and type(new) is list and 0 < len(old) == len(new) and
                all(type(x) is dict and type(y) is dict and x.keys() == y.keys() == {"old", "new", "expected_count"}
                    and type(x["new"]) is str and type(y["new"]) is str and _fixed(x, {"new"}) == _fixed(y, {"new"})
                    for x, y in zip(old, new)))
    return type(old) is str and type(new) is str
