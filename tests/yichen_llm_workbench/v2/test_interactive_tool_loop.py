from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveToolCall
from core.yichen_llm_workbench.v2.agent_runtime.tool_loop import ToolLoopGuard


def test_loop_requires_exact_descriptor_and_canonical_arguments():
    guard = ToolLoopGuard()
    operation = guard.identity(InteractiveToolCall("descriptor:files.read", "read", {"path": "a", "offset": 0}, "a"))
    reordered = guard.identity(InteractiveToolCall("descriptor:files.read", "read", {"offset": 0, "path": "a"}, "b"))
    similar = guard.identity(InteractiveToolCall("descriptor:files.read_page", "read_page", {"path": "a", "offset": 0}, "c"))
    other_page = guard.identity(InteractiveToolCall("descriptor:files.read", "read", {"path": "a", "offset": 1}, "d"))
    assert operation == reordered
    guard.observe(operation, {"lines": ["same"], "done": True})
    assert not guard.stalled(operation)
    guard.observe(reordered, {"done": True, "lines": ["same"]})
    assert guard.stalled(operation)
    assert not guard.stalled(similar)
    assert not guard.stalled(other_page)


def test_a_changed_result_or_user_steer_clears_stall_evidence():
    guard = ToolLoopGuard()
    operation = ("descriptor:files.read", "argument-digest")
    for revision in (1, 2, 3):
        guard.observe(operation, {"revision": revision})
        assert not guard.stalled(operation)
    guard.observe(operation, {"revision": 3})
    assert guard.stalled(operation)
    guard.review_requested = True
    guard.reset()
    assert not guard.stalled(operation) and not guard.review_requested


def test_receipt_refs_do_not_hide_repetition_but_pending_work_and_business_refs_do():
    guard = ToolLoopGuard()
    operation = ("descriptor:files.read", "argument-digest")
    result = {"surface": "model", "outcome_known": True, "status": "succeeded"}
    for attempt in ("a", "b"):
        guard.observe(operation, {**result, "result_ref": attempt, "result": {"result_ref": "business-ref"}})
    assert guard.stalled(operation)
    for attempt in ("c", "d"):
        guard.observe(operation, {**result, "result_ref": attempt, "result": {"state": "running"}})
    assert not guard.stalled(operation)
    for ref in ("old", "new"):
        guard.observe(operation, {**result, "result_ref": "receipt", "result": {"result_ref": ref}})
    assert not guard.stalled(operation)
