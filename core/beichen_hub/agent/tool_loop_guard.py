from __future__ import annotations

from dataclasses import dataclass

from ..contracts.agent import MAX_AGENT_TOOL_EVIDENCE, AgentToolLoopGuard, AgentToolLoopObservation
from ..contracts.capability import (
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilitySideEffect,
    ToolExecutionResult,
    ToolExecutionStatus,
    canonical_json_hash,
)
from ..contracts.model_output import ToolCallItem
from ..errors import (
    HUB_AGENT_REPEATED_TOOL_CALL,
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_CAPABILITY_CATALOG_MISMATCH,
    HUB_CAPABILITY_CATALOG_STALE,
    HUB_CAPABILITY_POLICY_DENIED,
    HUB_CAPABILITY_UNKNOWN,
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_MANAGED_STATE_DENIED,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_NOT_FOUND,
    HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
    HUB_ENGINEERING_PATH_TYPE_INVALID,
    HUB_ENGINEERING_READ_LIMIT_EXCEEDED,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HUB_ENGINEERING_ROOT_ACCESS_EXPIRED,
    HUB_ENGINEERING_ROOT_ACCESS_REQUIRED,
    HUB_ENGINEERING_ROOT_READ_ONLY,
)
from ..tool_failure_diagnostics import safe_failure_metadata


_FILE_BLOCKERS = frozenset({
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_MANAGED_STATE_DENIED,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_NOT_FOUND,
    HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
    HUB_ENGINEERING_PATH_TYPE_INVALID,
    HUB_ENGINEERING_READ_LIMIT_EXCEEDED,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HUB_ENGINEERING_ROOT_ACCESS_EXPIRED,
    HUB_ENGINEERING_ROOT_ACCESS_REQUIRED,
    HUB_ENGINEERING_ROOT_READ_ONLY,
})
_DISCLOSURE_BLOCKERS = frozenset({
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_CAPABILITY_CATALOG_MISMATCH,
    HUB_CAPABILITY_CATALOG_STALE,
    HUB_CAPABILITY_POLICY_DENIED,
    HUB_CAPABILITY_UNKNOWN,
})
_STABLE_FAILURE_STAGES = frozenset({"catalog", "disclosure", "invocation_grant", "arguments", "policy"})
_TRANSIENT_FAILURES = frozenset({"evaluation_failed", "same_invocation", "grant_expired", "grant_use_limit"})
_ASYNC_STATES = frozenset({
    "accepted", "awaiting_child", "in_progress", "pending", "queued", "running", "waiting", "working",
})
_READ_EFFECTS = frozenset({CapabilitySideEffect.NONE, CapabilitySideEffect.READ})


@dataclass(frozen=True, slots=True)
class ToolLoopReview:
    state: AgentToolLoopGuard
    interrupted: bool


def _operation(
    catalog: CapabilityCatalogSnapshot, definition: CapabilityDefinition | None, call: ToolCallItem,
) -> str:
    return canonical_json_hash((
        catalog.work_mode_id,
        catalog.control_mode.value,
        definition.capability_id if definition is not None else None,
        call.tool_name,
        definition.definition_hash if definition is not None else None,
        call.arguments,
    ))


def repeated_tool_call_ids(
    state: AgentToolLoopGuard, calls: list[ToolCallItem], catalog: CapabilityCatalogSnapshot,
) -> frozenset[str]:
    repeated = {key for key, observation in state.observations.items() if observation.matches == 2}
    if not repeated:
        return frozenset()
    definitions = {item.llm_name: item for item in catalog.capabilities}
    return frozenset(
        call.tool_call_id for call in calls
        if _operation(catalog, definitions.get(call.tool_name), call) in repeated
    )


def observe_tool_batch(
    state: AgentToolLoopGuard,
    calls: list[ToolCallItem],
    results: list[ToolExecutionResult],
    catalog: CapabilityCatalogSnapshot,
) -> ToolLoopReview:
    observations = dict(state.observations)
    definitions = {item.llm_name: item for item in catalog.capabilities}
    interrupted = set()
    made_progress = False
    for call, result in zip(calls, results, strict=True):
        definition = definitions.get(call.tool_name)
        if (
            result.tool_call_id != call.tool_call_id
            or result.llm_name != call.tool_name
            or (result.capability_id is not None and (
                definition is None or result.capability_id != definition.capability_id
            ))
        ):
            continue
        if result.status == ToolExecutionStatus.SKIPPED:
            continue
        key = _operation(catalog, definition, call)
        previous = observations.pop(key, None)
        if result.status == ToolExecutionStatus.DENIED and result.error_code == HUB_AGENT_REPEATED_TOOL_CALL:
            if previous is not None:
                observations[key] = previous.model_copy(update={"reviewed": True})
            interrupted.add(key)
            continue
        if result.status == ToolExecutionStatus.SUCCEEDED:
            made_progress = True
            if _effect_may_have_changed_state(definition, result.output):
                # Rechecking a read after a real mutation is not the same loop.
                observations.clear()
                continue
        outcome = _stable_outcome(definition, result)
        if outcome is None:
            continue
        if previous is not None and previous.outcome == outcome:
            observations[key] = (
                previous if previous.invocation_id == result.invocation_id
                else previous.model_copy(update={"invocation_id": result.invocation_id, "matches": 2})
            )
        else:
            observations[key] = AgentToolLoopObservation(outcome=outcome, invocation_id=result.invocation_id)

    if len(observations) > MAX_AGENT_TOOL_EVIDENCE:
        observations = dict(tuple(observations.items())[-MAX_AGENT_TOOL_EVIDENCE:])
    # Every newly interrupted operation earns a corrective model turn. If the
    # model still proposes only blocked or unsuccessful work, stop the run.
    stalled = bool(interrupted) and not made_progress and all(
        key in observations and (previous := state.observations.get(key)) is not None and previous.reviewed
        for key in interrupted
    )
    return ToolLoopReview(
        AgentToolLoopGuard(observations=observations, stopped=stalled),
        interrupted=bool(interrupted),
    )


def _effect_may_have_changed_state(definition: CapabilityDefinition | None, output: object) -> bool:
    return (definition is not None and definition.side_effect not in _READ_EFFECTS
            and not (isinstance(output, dict) and output.get("disposition") == "no_effect"))


def _stable_outcome(definition: CapabilityDefinition | None, result: ToolExecutionResult) -> str | None:
    code = result.error_code
    output = result.output
    if result.status == ToolExecutionStatus.SUCCEEDED and definition is not None:
        if result.protocol_continuation is not None or result.model_attachments or result.response_attachments:
            return None
        if isinstance(output, dict):
            states = (output.get(field) for field in ("state", "status", "outcome"))
            if any(isinstance(value, str) and value in _ASYNC_STATES for value in states):
                return None
            if definition.capability_id == "beichen.describe_capability":
                pin = output.get("content_pin")
                if isinstance(pin, dict) and isinstance(pin.get("ref_id"), str):
                    version = pin.get("definition_hash") or pin.get("version")
                    if isinstance(version, str):
                        return canonical_json_hash((result.status.value, pin["ref_id"], version))
        return canonical_json_hash((result.status.value, output))
    if result.status not in {ToolExecutionStatus.DENIED, ToolExecutionStatus.FAILED}:
        return None
    safe = safe_failure_metadata(output)
    if (
        definition is not None and definition.capability_id.startswith("engineering.")
        and code in _FILE_BLOCKERS and safe.get("archive_reason") != "archive_io_error"
    ) or (
        code in _DISCLOSURE_BLOCKERS and safe.get("failure_stage") in _STABLE_FAILURE_STAGES
        and safe.get("failure_reason") not in _TRANSIENT_FAILURES
    ):
        return canonical_json_hash((result.status.value, code, safe))
    return None
