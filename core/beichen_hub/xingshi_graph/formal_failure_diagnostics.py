from __future__ import annotations

import re
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, field_validator

from core.beichen_hub.contracts import HubRunStatus, ModelFailureDiagnostic
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalJobRef,
    validate_formal_run_record,
)


_LEGACY_MODEL_ERROR_PREFIX = re.compile(
    r"^(MANAGER-(?:001|002|003)|MSG-(?:001|002)|QUEUE-(?:002|003)|"
    r"REMOTE-(?:001|002|003|004|005|006)|TASK-CANCELLED): "
)

# Run failures historically persisted an unconstrained message. Only known Hub
# contract codes are allowed to cross this diagnostic boundary.
_VISIBLE_OUTER_FAILURE_CODES = frozenset(
    {
        "HUB-AGENT-ACTIVE-TIME-EXCEEDED",
        "HUB-AGENT-MODEL-BUDGET-EXCEEDED",
        "HUB-AGENT-MODEL-FAILED",
        "HUB-AGENT-MODEL-INVOCATION-UNCERTAIN",
        "HUB-AGENT-PROTOCOL-INVALID",
        "HUB-AGENT-TOOL-BUDGET-EXCEEDED",
        "HUB-AGENT-TOOL-FAILURE-LIMIT",
        "HUB-AGENT-TRANSCRIPT-LIMIT",
        "HUB-INPUT-QUEUE-FULL",
        "HUB-LLM-CORE-RESTARTED",
        "HUB-LLM-GATEWAY-NOT-RUNNING",
        "HUB-LLM-GATEWAY-STOPPED",
        "HUB-LLM-INVOCATION-TIMEOUT",
        "HUB-LLM-ROUTER-FAILED",
        "HUB-LLM-SUBMIT-FAILED",
        "HUB-PROCESSOR-FAILED",
        "HUB-RESPONSE-OUTBOX-WRITE-FAILED",
        "HUB-RESPONSE-QUEUE-FULL",
        "HUB-RUNTIME-DEGRADED-INGRESS-DENIED",
        "HUB-RUNTIME-NOT-RUNNING",
    }
)


class XingshiFormalFailureDiagnosticRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    job_ref: XingshiFormalJobRef
    workspace_id: str = Field(min_length=1, max_length=160)
    actor_id: str = Field(min_length=1, max_length=160)

    @field_validator("workspace_id", "actor_id")
    @classmethod
    def validate_owner_identifier(cls, value: str) -> str:
        if value != value.strip() or any(character.isspace() for character in value):
            raise ValueError("formal failure diagnostic owner is invalid")
        return value


class XingshiFormalFailureDiagnostic(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1] = 1
    read_only: Literal[True] = True
    beichen_status: Literal[
        "queued",
        "running",
        "waiting_for_input",
        "waiting_for_confirmation",
        "completed",
        "failed",
        "cancelled",
        "timed_out",
    ]
    outer_error_code: str | None = None
    typed_terminal: ModelFailureDiagnostic | None = None
    legacy_terminal_error_code: str | None = None
    detail_source: Literal[
        "typed_terminal_event_v1",
        "legacy_runner_prefix_v1",
        "legacy_untyped_unavailable",
        "not_applicable",
    ]


def project_formal_failure_diagnostic(
    record: Any,
    request: XingshiFormalFailureDiagnosticRequest,
) -> XingshiFormalFailureDiagnostic:
    """Validate the exact formal binding and expose only bounded failure codes."""

    validate_formal_run_record(record, request.job_ref)
    event = record.root_event
    source_metadata = event.source.metadata
    actor_metadata = event.actor.metadata
    session_metadata = event.session.metadata
    if (
        str(record.state.run_id) != request.job_ref.beichen_run_id
        or source_metadata.get("workspace_id") != request.workspace_id
        or event.actor.external_id != request.actor_id
        or actor_metadata.get("workspace_id") != request.workspace_id
        or session_metadata.get("workspace_id") != request.workspace_id
    ):
        raise ValueError("xingshi.formal.failure_diagnostic_unavailable")

    status = record.state.status
    if not isinstance(status, HubRunStatus):
        raise ValueError("xingshi.formal.failure_diagnostic_unavailable")
    raw_outer = record.state.failure_code
    outer = raw_outer if raw_outer in _VISIBLE_OUTER_FAILURE_CODES else None
    legacy_code: str | None = None
    typed_terminal: ModelFailureDiagnostic | None = None
    detail_source: Literal[
        "typed_terminal_event_v1",
        "legacy_runner_prefix_v1",
        "legacy_untyped_unavailable",
        "not_applicable",
    ] = "not_applicable"
    if status == HubRunStatus.FAILED and raw_outer == "HUB-AGENT-MODEL-FAILED":
        intent = record.terminal_response_intent
        metadata = getattr(intent, "metadata", None)
        candidate = (
            metadata.get("model_failure_diagnostic")
            if isinstance(metadata, dict)
            else None
        )
        try:
            typed_terminal = ModelFailureDiagnostic.model_validate(candidate)
        except Exception:
            typed_terminal = None
        if typed_terminal is not None:
            detail_source = "typed_terminal_event_v1"
        else:
            detail_source = "legacy_untyped_unavailable"
            failure_message = record.state.failure_message
            if isinstance(failure_message, str):
                match = _LEGACY_MODEL_ERROR_PREFIX.match(failure_message)
                if match is not None:
                    legacy_code = match.group(1)
                    detail_source = "legacy_runner_prefix_v1"

    return XingshiFormalFailureDiagnostic(
        beichen_status=status.value,
        outer_error_code=outer,
        typed_terminal=typed_terminal,
        legacy_terminal_error_code=legacy_code,
        detail_source=detail_source,
    )
