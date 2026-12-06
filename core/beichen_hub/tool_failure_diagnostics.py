"""Bounded, host-produced tool failure facts and model recovery hints."""

from __future__ import annotations

from enum import StrEnum

from .archive_diagnostics import safe_zip_error_details


MAX_D3_OMISSION_DETAILS = 8


class D3OmissionReason(StrEnum):
    SAME_INVOCATION = "same_invocation"
    DEFINITION_INVALID = "definition_invalid"
    DEFINITION_EXPIRED = "definition_expired"
    TOOL_LIMIT = "invocation_tool_limit"
    SCHEMA_LIMIT = "invocation_schema_limit"
    PREREQUISITE_MISSING = "prerequisite_missing"


_RECOVERY_HINTS = {
    "catalog": {
        "not_in_visible_catalog": "Check the exact name in the current authorized directory. Do not repeat a name that is not visible here.",
        "catalog_generation_unavailable": "Use the current catalog and describe the required definition again before a new invocation.",
        "definition_invalid": "Use the current catalog and read the exact current definition before a new call.",
        "scope_mismatch": "Use the current catalog and execution scope. Do not reuse a definition from another scope.",
    },
    "disclosure": {
        "unknown": "Only use a tool when its schema is supplied. Use exact discovery if the definition has not been read; otherwise do not repeat the call or re-describe without new evidence.",
        D3OmissionReason.SAME_INVOCATION: "Wait for a later invocation that actually supplies the schema. Describing a tool cannot enable it in the same invocation.",
        D3OmissionReason.DEFINITION_INVALID: "Describe the exact current definition again, then use it only when a later invocation supplies its schema.",
        D3OmissionReason.DEFINITION_EXPIRED: "The definition receipt expired. Describe the exact target again and wait for a later supplied schema.",
        D3OmissionReason.TOOL_LIMIT: "Use the schemas actually supplied now. A later invocation may supply this tool without describing the still-valid definition again.",
        D3OmissionReason.SCHEMA_LIMIT: "The definition did not fit this invocation's schema budget. Use an available supported alternative or report the blocker; do not repeatedly describe or call it.",
        D3OmissionReason.PREREQUISITE_MISSING: "Check the prerequisite of this operation in the current scope. Do not repeat the call until it is satisfied and the actual schema is supplied.",
    },
    "invocation_grant": {
        "unknown": "The current invocation could not establish its execution grant. Do not resubmit the original call; use a later supplied schema only after the blocker changes.",
        "grant_missing": "Do not replay the original call. Use a later invocation with current disclosure if available; otherwise report the missing grant.",
        "admission_evidence_missing": "The host could not verify this provider admission. Do not replay the original call.",
        "scope_mismatch": "Only use disclosure in the current run, thread, mode and model scope. Do not transfer the old grant.",
        "definition_invalid": "Read the exact current target definition again. Use a later invocation's schema, not the original call or grant.",
        "definition_expired": "The definition receipt expired. Describe the exact target again and wait for a later supplied schema.",
        "grant_expired": "The invocation grant expired. Use a later invocation that actually supplies the tool; do not replay the original call.",
        "grant_use_limit": "The current invocation has used its grant's bounded calls. Do not replay it; use a later supplied schema only if still needed.",
        "projection_mismatch": "Use a target and arguments allowed by the actual supplied schema; describe the exact target if it has not been disclosed.",
    },
    "arguments": {
        "invalid_arguments": "Correct the arguments using the actual supplied schema before a new call.",
    },
    "policy": {
        "denied": "Respect the current policy denial. Do not repeat the action, switch modes, or request broader access to bypass it.",
        "evaluation_failed": "The policy check could not finish. Do not assume approval or repeat the action without new evidence.",
    },
    "confirmation": {
        "review_required": "Use the host-issued review reference. Self-review does not authorize execution; only then submit the unchanged original request as a new call.",
        "review_invalid": "Correct the review using the actual request and its risks. Do not claim approval or start the effect.",
        "review_unavailable": "This review cannot be used. Do not reuse it or assume approval; start a fresh reviewed request only if still needed.",
        "confirmation_required": "Wait for the original typed confirmation. Do not resubmit or treat an ordinary reply as approval.",
        "confirmation_rejected": "The original confirmation was rejected or cancelled. Do not resubmit or work around that decision.",
        "confirmation_expired": "The original confirmation can no longer be applied. Do not reuse it or repeat the request automatically.",
        "unknown": "No confirmation was applied to this call. Do not repeat it automatically.",
    },
    "directory_access": {
        "outside_root": "Check the exact path against the currently authorized root. Do not widen access to bypass a path boundary.",
        "lease_required": "If the exact external directory is necessary, request its least required rights through engineering_request_root_access and native core approval. Do not retry before approval.",
        "lease_expired": "This directory lease expired. If still necessary, obtain fresh native approval for the exact scope before using it again.",
        "lease_read_only": "The directory lease permits reads only. Use a read-only alternative or seek native approval for the specific necessary write; do not bypass it.",
        "native_authority_required": "Current native authority does not permit this operation. An ordinary confirmation answer cannot grant it.",
        "native_approval_unavailable": "Native approval could not be verified. Do not treat it as granted or automatically repeat the request.",
        "reparse_point_denied": "Use a verified path inside the allowed root without a link or junction. Do not widen the grant to bypass this check.",
        "managed_state_denied": "Use the proper owner interface for protected state. A directory lease cannot bypass this boundary.",
    },
}

FAILURE_STAGES = frozenset(_RECOVERY_HINTS)
FAILURE_REASONS = frozenset(str(reason) for hints in _RECOVERY_HINTS.values() for reason in hints)
FAILURE_OUTPUT_FIELDS = frozenset({"failure", "archive_stage", "archive_reason", "member_index"})


def failure_output(stage: str, reason: str) -> dict[str, dict[str, str]]:
    return {"failure": {"stage": stage, "reason": str(reason), "recovery_hint": _RECOVERY_HINTS[stage][reason]}}


def filter_failure_metadata(metadata: object) -> dict[str, str | int]:
    """Revalidate flattened trace facts without passing arbitrary strings or hints."""
    if not isinstance(metadata, dict):
        return {}
    result = safe_zip_error_details(metadata)
    stage, reason = metadata.get("failure_stage"), metadata.get("failure_reason")
    if isinstance(stage, str) and isinstance(reason, str) and reason in _RECOVERY_HINTS.get(stage, {}):
        result.update(failure_stage=stage, failure_reason=reason)
    return result


def safe_failure_metadata(output: object) -> dict[str, str | int]:
    """Project only allowlisted fields from an already identified failure result."""
    if not isinstance(output, dict):
        return {}
    result = safe_zip_error_details(output)
    failure = output.get("failure")
    if isinstance(failure, dict):
        result.update(filter_failure_metadata({
            "failure_stage": failure.get("stage"),
            "failure_reason": failure.get("reason"),
        }))
    return result
