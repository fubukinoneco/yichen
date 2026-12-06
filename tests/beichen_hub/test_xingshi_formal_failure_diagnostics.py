from __future__ import annotations

import inspect
from types import SimpleNamespace

import pytest

import core.beichen_hub.agent.runner as runner_module
from core.beichen_hub.agent.runner import AgentRunner
from core.beichen_hub.contracts import HubRunStatus
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.xingshi_graph.formal_analysis import XingshiFormalJobRef
from core.beichen_hub.xingshi_graph.formal_failure_diagnostics import (
    XingshiFormalFailureDiagnosticRequest,
    project_formal_failure_diagnostic,
)
from core.llm_core import EventType as LLMEventType


def _job_ref() -> XingshiFormalJobRef:
    return XingshiFormalJobRef(
        run_id="formal-run-1",
        job_id="formal-job-1",
        step_id="03-daily-event",
        attempt=1,
        timezone_name="Asia/Hong_Kong",
        window_start_unix_ms=1,
        window_end_exclusive_unix_ms=2,
        generation=1,
        source_fingerprint_sha256="a" * 64,
        target_journal_binding_sha256="b" * 64,
        beichen_run_id="run_" + "c" * 32,
        input_sha256="d" * 64,
    )


def _request() -> XingshiFormalFailureDiagnosticRequest:
    return XingshiFormalFailureDiagnosticRequest(
        job_ref=_job_ref(),
        workspace_id="workspace-1",
        actor_id="person-1",
    )


def _record(
    *,
    failure_code: str = "HUB-AGENT-MODEL-FAILED",
    failure_message: str = "REMOTE-005: connection secret=never-return",
    workspace_id: str = "workspace-1",
    actor_id: str = "person-1",
    terminal_metadata: dict[str, object] | None = None,
) -> SimpleNamespace:
    ref = _job_ref()
    metadata = {
        "workspace_id": workspace_id,
        "formal_job_id": ref.job_id,
        "formal_run_id": ref.run_id,
        "formal_step_id": ref.step_id,
        "formal_attempt": ref.attempt,
        "formal_timezone_name": ref.timezone_name,
        "formal_window_start_unix_ms": ref.window_start_unix_ms,
        "formal_window_end_exclusive_unix_ms": ref.window_end_exclusive_unix_ms,
        "formal_generation": ref.generation,
        "formal_supersedes_run_id": ref.supersedes_run_id,
        "formal_supersession_kind": ref.supersession_kind,
        "formal_source_fingerprint_sha256": ref.source_fingerprint_sha256,
        "formal_target_journal_binding_sha256": (
            ref.target_journal_binding_sha256
        ),
        "formal_input_sha256": ref.input_sha256,
    }
    return SimpleNamespace(
        state=SimpleNamespace(
            run_id=ref.beichen_run_id,
            status=HubRunStatus.FAILED,
            failure_code=failure_code,
            failure_message=failure_message,
        ),
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter="xingshi_formal",
                instance_id="formal-analysis-v1",
                metadata=metadata,
            ),
            actor=SimpleNamespace(
                external_id=actor_id,
                metadata={"workspace_id": workspace_id},
            ),
            session=SimpleNamespace(metadata={"workspace_id": workspace_id}),
        ),
        terminal_response_intent=SimpleNamespace(metadata=terminal_metadata or {}),
    )


def test_projection_extracts_only_the_strict_legacy_code() -> None:
    diagnostic = project_formal_failure_diagnostic(_record(), _request())

    assert diagnostic.model_dump(mode="json") == {
        "schema_version": 1,
        "read_only": True,
        "beichen_status": "failed",
        "outer_error_code": "HUB-AGENT-MODEL-FAILED",
        "typed_terminal": None,
        "legacy_terminal_error_code": "REMOTE-005",
        "detail_source": "legacy_runner_prefix_v1",
    }
    assert "secret" not in diagnostic.model_dump_json()


@pytest.mark.parametrize(
    "message",
    [
        "REMOTE-007: not approved",
        "remote-005: wrong case",
        "REMOTE-005 without separator",
        "prefix REMOTE-005: not at start",
        "Bearer should-never-leave",
    ],
)
def test_projection_never_guesses_an_untyped_legacy_message(message: str) -> None:
    diagnostic = project_formal_failure_diagnostic(
        _record(failure_message=message),
        _request(),
    )

    assert diagnostic.legacy_terminal_error_code is None
    assert diagnostic.detail_source == "legacy_untyped_unavailable"
    assert message not in diagnostic.model_dump_json()


def test_projection_prefers_typed_terminal_facts_without_reading_event_data() -> None:
    typed = {
        "schema_version": 1,
        "source": "llm_terminal_event_v1",
        "error_code": "REMOTE-004",
        "error_module": "REMOTE",
        "llm_error_retryable": True,
        "llm_attempt": 3,
        "queue_milliseconds": 125,
        "total_milliseconds": 9_500,
        "task_started_observed": True,
        "stream_started_observed": True,
        "stream_delta_observed": False,
        "stream_reset_observed": False,
        "task_progress_observed": True,
        "task_failed_observed": True,
        "event_history_truncated": False,
    }
    diagnostic = project_formal_failure_diagnostic(
        _record(
            failure_message="REMOTE-005: legacy secret",
            terminal_metadata={
                "model_failure_diagnostic": typed,
                "event_data": {"authorization": "never-return"},
            },
        ),
        _request(),
    )

    assert diagnostic.detail_source == "typed_terminal_event_v1"
    assert diagnostic.typed_terminal is not None
    assert diagnostic.typed_terminal.error_code == "REMOTE-004"
    assert diagnostic.legacy_terminal_error_code is None
    wire = diagnostic.model_dump_json()
    assert "authorization" not in wire
    assert "never-return" not in wire
    assert "legacy secret" not in wire


def test_projection_hides_unbounded_outer_codes() -> None:
    diagnostic = project_formal_failure_diagnostic(
        _record(failure_code="PRIVATE-provider-token", failure_message="sensitive"),
        _request(),
    )

    assert diagnostic.outer_error_code is None
    assert diagnostic.legacy_terminal_error_code is None
    assert diagnostic.detail_source == "not_applicable"
    assert "PRIVATE" not in diagnostic.model_dump_json()
    assert "sensitive" not in diagnostic.model_dump_json()


def test_runner_captures_only_bounded_typed_terminal_facts() -> None:
    terminal = SimpleNamespace(
        event_type=LLMEventType.TASK_FAILED,
        attempt=2,
        error=SimpleNamespace(
            code="REMOTE-003",
            module="REMOTE",
            retryable=True,
            message="provider secret",
            details={"headers": {"authorization": "secret"}},
        ),
        timing=SimpleNamespace(queue_seconds=0.125, total_seconds=12.5),
        data={"response_body": "secret"},
    )
    invocation = SimpleNamespace(
        terminal_event=terminal,
        events=[
            SimpleNamespace(event_type=LLMEventType.TASK_STARTED, data={"secret": 1}),
            SimpleNamespace(event_type=LLMEventType.STREAM_STARTED, data={"secret": 2}),
            SimpleNamespace(event_type=LLMEventType.TASK_PROGRESS, data={"secret": 3}),
            terminal,
        ],
        dropped_event_count=4,
    )

    diagnostic = AgentRunner._model_failure_diagnostic(invocation)

    assert diagnostic is not None
    assert diagnostic.error_code == "REMOTE-003"
    assert diagnostic.error_module == "REMOTE"
    assert diagnostic.llm_error_retryable is True
    assert diagnostic.llm_attempt == 2
    assert diagnostic.queue_milliseconds == 125
    assert diagnostic.total_milliseconds == 12_500
    assert diagnostic.task_started_observed is True
    assert diagnostic.stream_started_observed is True
    assert diagnostic.stream_delta_observed is False
    assert diagnostic.task_progress_observed is True
    assert diagnostic.task_failed_observed is True
    assert diagnostic.event_history_truncated is True
    wire = diagnostic.model_dump_json()
    assert "secret" not in wire
    assert "details" not in wire
    assert "data" not in wire


def test_runner_exposes_only_a_bounded_timeout_subtype() -> None:
    terminal = SimpleNamespace(
        event_type=LLMEventType.TASK_FAILED,
        attempt=1,
        error=SimpleNamespace(
            code="QUEUE-003",
            module="QUEUE",
            retryable=True,
            details={
                "timeout_subtype": "read",
                "authorization": "secret",
            },
        ),
        timing=SimpleNamespace(queue_seconds=0.0, total_seconds=300.0),
    )
    invocation = SimpleNamespace(
        terminal_event=terminal,
        events=[terminal],
        dropped_event_count=0,
    )

    diagnostic = AgentRunner._model_failure_diagnostic(invocation)

    assert diagnostic is not None
    assert diagnostic.timeout_subtype == "read"
    assert "authorization" not in diagnostic.model_dump_json()


def test_runner_omits_untyped_codes_and_out_of_range_timings() -> None:
    terminal = SimpleNamespace(
        event_type=LLMEventType.TASK_FAILED,
        attempt=1,
        error=SimpleNamespace(
            code="REMOTE-005",
            module="REMOTE",
            retryable=True,
        ),
        timing=SimpleNamespace(queue_seconds=float("nan"), total_seconds=90_000),
    )
    invocation = SimpleNamespace(
        terminal_event=terminal,
        events=[terminal],
        dropped_event_count=0,
    )
    diagnostic = AgentRunner._model_failure_diagnostic(invocation)
    assert diagnostic is not None
    assert diagnostic.queue_milliseconds is None
    assert diagnostic.total_milliseconds is None

    terminal.error.code = "PROVIDER-SECRET"
    assert AgentRunner._model_failure_diagnostic(invocation) is None
    terminal.error.code = "REMOTE-005"
    terminal.error.module = "MANAGER"
    assert AgentRunner._model_failure_diagnostic(invocation) is None


def test_runner_diagnostic_projection_failure_is_fail_open(monkeypatch) -> None:
    terminal = SimpleNamespace(
        event_type=LLMEventType.TASK_FAILED,
        attempt=1,
        error=SimpleNamespace(
            code="REMOTE-005",
            module="REMOTE",
            retryable=True,
        ),
        timing=SimpleNamespace(queue_seconds=0.1, total_seconds=1.0),
    )
    invocation = SimpleNamespace(
        terminal_event=terminal,
        events=[terminal],
        dropped_event_count=0,
    )

    def reject_projection(**_kwargs):
        raise ValueError("injected projection failure")

    monkeypatch.setattr(runner_module, "ModelFailureDiagnostic", reject_projection)
    diagnostic = AgentRunner._model_failure_diagnostic(invocation)
    directive = AgentRunner._fail(
        "HUB-AGENT-MODEL-FAILED",
        "The model could not complete the task.",
        "REMOTE-005: internal detail",
        model_failure_diagnostic=diagnostic,
    )

    assert diagnostic is None
    assert directive.failure_code == "HUB-AGENT-MODEL-FAILED"
    assert directive.model_failure_diagnostic is None


@pytest.mark.parametrize(
    ("workspace_id", "actor_id"),
    [("foreign-workspace", "person-1"), ("workspace-1", "foreign-person")],
)
def test_projection_rejects_workspace_or_original_actor_mismatch(
    workspace_id: str,
    actor_id: str,
) -> None:
    with pytest.raises(ValueError, match="failure_diagnostic_unavailable"):
        project_formal_failure_diagnostic(
            _record(workspace_id=workspace_id, actor_id=actor_id),
            _request(),
        )


class _Responder:
    def __init__(self) -> None:
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> bool:
        self.result = payload
        return True

    def fail(self, code: str, *, retryable: bool = False) -> bool:
        self.failure = (code, retryable)
        return True


def _sidecar_request(payload: dict[str, object]) -> SidecarRequest:
    return SidecarRequest(
        request_id="formal-failure-read",
        operation="xingshi.formal.failure_diagnostic",
        trace={
            "trace_id": "0123456789abcdef0123456789abcdef",
            "span_id": "0123456789abcdef",
        },
        payload=payload,
        max_output_bytes=4096,
    )


def test_sidecar_handler_uses_only_repository_get_and_never_poll_or_ack() -> None:
    reads: list[str] = []
    record = _record()

    def get(run_id: str) -> SimpleNamespace:
        reads.append(run_id)
        return record

    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = SimpleNamespace(
        runtime_state=SimpleNamespace(
            run_repository=SimpleNamespace(get=get),
        )
    )
    responder = _Responder()
    sidecar._handle_xingshi_formal_failure_diagnostic(
        _sidecar_request(_request().model_dump(mode="json")),
        responder,  # type: ignore[arg-type]
    )

    assert reads == [_job_ref().beichen_run_id]
    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["legacy_terminal_error_code"] == "REMOTE-005"

    handler_source = inspect.getsource(
        SidecarApplicationRuntime._handle_xingshi_formal_failure_diagnostic
    )
    for forbidden in (
        "_handle_xingshi_formal_poll",
        "_claim_xingshi_formal_responses",
        "ack_response",
        "save_prepared_outcome",
        "save_outcome",
        "submit_event",
        "cancel_run",
    ):
        assert forbidden not in handler_source


def test_sidecar_handler_makes_missing_and_mismatched_records_indistinguishable() -> None:
    failures: list[tuple[str, bool] | None] = []
    for get in (
        lambda _run_id: (_ for _ in ()).throw(KeyError("missing")),
        lambda _run_id: _record(workspace_id="foreign"),
    ):
        sidecar = object.__new__(SidecarApplicationRuntime)
        sidecar.application = SimpleNamespace(
            runtime_state=SimpleNamespace(run_repository=SimpleNamespace(get=get))
        )
        responder = _Responder()
        sidecar._handle_xingshi_formal_failure_diagnostic(
            _sidecar_request(_request().model_dump(mode="json")),
            responder,  # type: ignore[arg-type]
        )
        failures.append(responder.failure)

    assert failures == [
        ("xingshi.formal.failure_diagnostic_unavailable", False),
        ("xingshi.formal.failure_diagnostic_unavailable", False),
    ]
