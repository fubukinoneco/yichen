"""In-memory producer cases consumed by the native typed diagnostic boundary."""
from __future__ import annotations

import json

from core.beichen_hub.contracts import HubRunStatus
from core.beichen_hub.xingshi_graph.formal_failure_diagnostics import project_formal_failure_diagnostic
from tests.beichen_hub.test_xingshi_formal_failure_diagnostics import _record, _request


def fixtures():
    typed = {"schema_version": 1, "source": "llm_terminal_event_v1",
        "error_code": "QUEUE-003", "error_module": "QUEUE", "llm_error_retryable": True,
        "llm_attempt": 2, "timeout_subtype": "read", "queue_milliseconds": 3,
        "total_milliseconds": 5, "task_started_observed": True,
        "stream_started_observed": True, "stream_delta_observed": False,
        "stream_reset_observed": False, "task_progress_observed": False,
        "task_failed_observed": True, "event_history_truncated": False}
    cases = {}
    for name, status, code, metadata in (
        ("completed", HubRunStatus.COMPLETED, None, {"model_failure_diagnostic": typed}),
        ("cancelled", HubRunStatus.CANCELLED, None, {}),
        ("typed_model_failure", HubRunStatus.FAILED, "HUB-AGENT-MODEL-FAILED", {"model_failure_diagnostic": typed}),
        ("budget_timeout", HubRunStatus.TIMED_OUT, "HUB-AGENT-MODEL-BUDGET-EXCEEDED", {}),
        ("legacy_model_failure", HubRunStatus.FAILED, "HUB-AGENT-MODEL-FAILED", {}),
    ):
        record = _record(terminal_metadata=metadata)
        record.state.status, record.state.failure_code = status, code
        cases[name] = project_formal_failure_diagnostic(record, _request()).model_dump(mode="json")
    try:
        project_formal_failure_diagnostic(_record(actor_id="foreign-owner"), _request())
    except ValueError:
        cases["owner_mismatch_rejected"] = True
    else:
        raise AssertionError("foreign owner must not produce a diagnostic")
    assert "secret" not in json.dumps(cases)
    return cases


if __name__ == "__main__":
    print(json.dumps(fixtures(), allow_nan=False, separators=(",", ":")))
