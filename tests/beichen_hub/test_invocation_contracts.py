import pytest
from pydantic import ValidationError

from core.beichen_hub import (
    LLMReplyEnvelope,
    OrphanEventSummary,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id


def test_reply_envelope_preserves_upstream_routing() -> None:
    envelope = LLMReplyEnvelope(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        gateway_generation=3,
        upstream_reply_to={"module": "caller", "id": 7},
        upstream_trace_id="upstream-trace",
    )
    assert envelope.protocol == "beichen.llm.reply.v1"
    assert envelope.upstream_reply_to["module"] == "caller"


def test_reply_envelope_rejects_non_json_upstream_address() -> None:
    with pytest.raises(ValidationError, match="JSON serializable"):
        LLMReplyEnvelope(
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            gateway_generation=1,
            upstream_reply_to=object(),
        )


def test_orphan_summary_contains_only_correlation_fields() -> None:
    summary = OrphanEventSummary(
        reason="unknown_invocation",
        event_type="task.completed",
        task_id="task-1",
        request_id="request-1",
    )
    assert "data" not in type(summary).model_fields
    assert "reply_to" not in type(summary).model_fields
