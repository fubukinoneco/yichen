from __future__ import annotations

from typing import Any

from ..contracts import canonical_json_hash


_EXACT_REPROPOSAL = frozenset({
    "beichen.memes.manage", "beichen.workbench.control.delete", "beichen.workbench.control.reload",
    "beichen.workbench.control.task_cancel", "engineering.fs.request_root_access",
    "engineering.fs.write_text", "engineering.fs.replace_text",
    # These two also need the original unexpired plan held by their gateway owner.
    "beichen.yichen.current_capabilities", "beichen.yichen.invoke_tool",
})


def approved_followup_hashes(capability_id: str, arguments: dict[str, Any], *,
                             exact_host_plan: bool) -> tuple[str, ...]:
    """Only owner contracts with a verified stable target can accept a new proposal."""
    original = canonical_json_hash(arguments)
    if exact_host_plan or capability_id in _EXACT_REPROPOSAL:
        return (original,)
    if capability_id == "beichen.notes.set_default":
        revision = arguments.get("expected_revision")
        fmt = arguments.get("format")
        if (set(arguments) == {"format", "expected_revision"}
                and fmt in ("docx", "ycnote") and type(revision) is int and 0 <= revision <= 2**31 - 2):
            # The native handler rechecks the owner's workspace and the preference CAS.
            alternate = "ycnote" if fmt == "docx" else "docx"
            return original, canonical_json_hash({"format": alternate, "expected_revision": revision})
    # Unknown actions must never inherit approval.
    return ()
