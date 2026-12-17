from dataclasses import replace

from core.conversation_framework.approval_adjustments import same_approved_effect
from core.conversation_framework.contracts import ToolCapability
from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS, RUN_COMMAND_REF, WRITE_TEXT_REF
from core.conversation_framework.workbench_conversation_control import ACTION_REFS


def test_annotated_approval_allows_rewording_not_a_new_recipient_or_effect_class():
    ref = next(k for k, v in ACTION_REFS.items() if v == "send")
    args = {"project_id": "P", "conversation_id": "B", "owner_epoch": 1, "text": "original"}
    edited = {**args, "text": "three points"}
    p = ToolCapability("approvable", {"operation": "send", "source_project_id": "P",
                       "text_excerpt": "original"}, "user_approval", "old-effect", review_risk="medium")
    q = replace(p, effect_revision="amended-effect", preview={**p.preview, "text_excerpt": edited["text"]})
    assert same_approved_effect(ref, args, edited, p, q)
    for change in ({"conversation_id": "C"}, {"owner_epoch": True}, {"attachment_ids": ["x"]}):
        assert not same_approved_effect(ref, args, {**edited, **change}, p, q)
    for changed_policy in (replace(q, review_risk="high"), replace(q, disposition="denied"),
                           replace(q, preview={**q.preview, "source_project_id": "Q"})):
        assert not same_approved_effect(ref, args, edited, p, changed_policy)


def test_read_bound_can_decrease_but_not_expand_or_move():
    ref = next(k for k, v in ACTION_REFS.items() if v == "history")
    args = {"conversation_id": "B", "limit": 8, "cursor": "original"}
    def check(**changes):
        amended = {**args, **changes}
        p = ToolCapability("approvable", {"operation": "history", **args}, effect_revision="old")
        q = replace(p, preview={"operation": "history", **amended}, effect_revision="new")
        return same_approved_effect(ref, args, amended, p, q)
    assert check(limit=2)
    assert not check(limit=9)
    assert not check(limit=True)
    assert not check(limit=2, cursor="next")
    p = ToolCapability("approvable", {"operation": "history", "limit": 16}, effect_revision="old")
    q = replace(p, preview={"operation": "history", "limit": 2}, effect_revision="new")
    assert same_approved_effect(ref, {"conversation_id": "B"}, {"conversation_id": "B", "limit": 2}, p, q)


def test_file_pin_and_untyped_effects_do_not_transfer():
    args = {"path": "notes.txt", "expected_sha256": None, "content": "old"}
    edited = {**args, "content": "new"}
    p = ToolCapability("approvable", {"operation": "write_text", "target": "notes.txt",
                       "content_preview": "old"}, effect_revision="target-pin")
    q = replace(p, preview={**p.preview, "content_preview": "new"})
    assert same_approved_effect(WRITE_TEXT_REF, args, edited, p, q)
    assert not same_approved_effect(WRITE_TEXT_REF, args, edited, p, replace(q, effect_revision="new-pin"))
    assert not same_approved_effect(WRITE_TEXT_REF, args, {**edited, "path": "other.txt"}, p, q)
    assert not same_approved_effect(RUN_COMMAND_REF, args, edited, p, q)


def test_patch_can_change_the_replacement_but_not_what_is_replaced():
    ref = next(k for k, v in ENGINEERING_TOOLS.items() if v.action == "replace_text")
    entry = {"old": "row A", "expected_count": 1, "new": "full version"}
    args = {"path": "note.txt", "expected_sha256": "revision", "replacements": [entry]}
    p = ToolCapability("approvable", {"operation": "replace_text", "target": "note.txt"}, effect_revision="pin")
    def check(**changes):
        edited = {**args, "replacements": [{**entry, **changes}]}
        return same_approved_effect(ref, args, edited, p, p)
    assert check(new="short version")
    assert not check(old="other row")
    assert not check(expected_count=2)
