from __future__ import annotations

import time
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    HubResponse,
    HubResponseKind,
    HubRunStatus,
    ReplyTarget,
    ResponseDeliveryStatus,
    ResponseErrorItem,
    new_event_id,
    new_run_id,
)
from core.beichen_hub.delivery import (
    InMemoryResponseOutboxRepository,
    ResponseDeliveryService,
)
from core.beichen_hub.errors import (
    HUB_AGENT_MODEL_FAILED,
    HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
    HUB_AGENT_TOOL_FAILURE_LIMIT,
)
from core.beichen_hub.run_repository import TerminalResponseIntent
from core.beichen_hub.sidecar_application import (
    SidecarApplicationRuntime,
    _ack_and_finalize_xingshi_formal_outcome,
    _claim_xingshi_formal_responses,
    _recover_xingshi_formal_prepared_outcome,
    _xingshi_formal_consumer_id,
    _xingshi_formal_failure_disposition,
    _xingshi_formal_record_failure_disposition,
    _xingshi_formal_response_error_code,
    _xingshi_formal_response_result,
    _xingshi_formal_terminal_error_code,
    _xingshi_formal_terminal_response_metadata,
    _validate_xingshi_formal_continuation,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XINGSHI_FORMAL_ADAPTER,
    XINGSHI_FORMAL_INSTANCE,
    XingshiFormalArtifactStore,
    XingshiFormalJobRef,
)


class _Runtime:
    def __init__(self) -> None:
        self.delivery = ResponseDeliveryService(InMemoryResponseOutboxRepository())

    def claim_responses(self, **kwargs):
        return self.delivery.claim(**kwargs)

    def ack_response(self, response_id: str, **kwargs):
        return self.delivery.ack(response_id, **kwargs)

    def inspect_response(self, response_id: str):
        return self.delivery.inspect(response_id)


class _PollResponder:
    def __init__(self) -> None:
        self.result = None
        self.failure = None

    def complete(self, payload):
        self.result = payload
        return True

    def fail(self, code: str, *, retryable: bool = False):
        self.failure = (code, retryable)
        return True


def _fixture(tmp_path):
    runtime = _Runtime()
    beichen_run_id = new_run_id()
    job_ref = XingshiFormalJobRef(
        run_id="formal-run",
        job_id="formal-job",
        step_id="formal-step",
        attempt=1,
        timezone_name="UTC",
        window_start_unix_ms=1,
        window_end_exclusive_unix_ms=2,
        beichen_run_id=beichen_run_id,
        input_sha256="a" * 64,
    )
    response = HubResponse(
        run_id=beichen_run_id,
        inbound_event_id=new_event_id(),
        sequence=1,
        kind=HubResponseKind.ERROR,
        reply_target=ReplyTarget(
            adapter=XINGSHI_FORMAL_ADAPTER,
            instance_id=XINGSHI_FORMAL_INSTANCE,
            address={"job_id": job_ref.job_id},
        ),
        items=[
            ResponseErrorItem(
                code=HUB_AGENT_MODEL_FAILED,
                message="Provider is temporarily unavailable.",
                retryable=False,
            )
        ],
    )
    runtime.delivery.publish(response, emission_key="formal-error")
    return (
        SimpleNamespace(runtime=runtime),
        XingshiFormalArtifactStore(tmp_path / "artifacts"),
        job_ref,
        response,
    )


def _claim(application, job_ref, *, lease_seconds: float = 5):
    consumer_id = _xingshi_formal_consumer_id(job_ref)
    return application.runtime.delivery.claim(
        adapter=XINGSHI_FORMAL_ADAPTER,
        instance_id=XINGSHI_FORMAL_INSTANCE,
        consumer_id=consumer_id,
        limit=1,
        lease_seconds=lease_seconds,
        run_id=job_ref.beichen_run_id,
    )[0]


def _prepared(artifacts, job_ref, delivery):
    failure = _xingshi_formal_failure_disposition(
        HubRunStatus.FAILED,
        _xingshi_formal_response_error_code(delivery.response),
    )
    result = _xingshi_formal_response_result(
        job_ref,
        state="failed",
        output_contract_version="xingshi.proposal.v1",
        response_id=delivery.response.response_id,
        response_metadata=delivery.response.metadata,
        error={"code": failure.code, "retryable": failure.step_retryable},
    )
    return artifacts.save_prepared_outcome(
        job_ref,
        result=result,
        response_id=delivery.response.response_id,
        consumer_id=delivery.consumer_id,
        lease_id=delivery.lease_id,
    )


def _model_failure_metadata() -> dict[str, object]:
    return {
        "model_failure_diagnostic": {
            "schema_version": 1,
            "source": "llm_terminal_event_v1",
            "error_code": "REMOTE-005",
            "error_module": "REMOTE",
            "llm_error_retryable": True,
            "llm_attempt": 2,
            "timeout_subtype": "read",
            "queue_milliseconds": 125,
            "total_milliseconds": 12_500,
            "task_started_observed": True,
            "stream_started_observed": True,
            "stream_delta_observed": False,
            "stream_reset_observed": False,
            "task_progress_observed": True,
            "task_failed_observed": True,
            "event_history_truncated": False,
        }
    }


def test_crash_before_prepared_persistence_leaves_response_reclaimable(
    tmp_path,
) -> None:
    application, artifacts, job_ref, response = _fixture(tmp_path)
    _claim(application, job_ref, lease_seconds=0.01)

    assert artifacts.load_prepared_outcome(job_ref) is None
    time.sleep(0.02)
    redelivery = _claim_xingshi_formal_responses(
        application,
        job_ref,
        _xingshi_formal_consumer_id(job_ref),
    )

    assert redelivery[0].response.response_id == response.response_id


def test_pending_artifact_absence_is_cached_until_same_store_save(
    tmp_path,
    monkeypatch,
) -> None:
    _, artifacts, job_ref, _ = _fixture(tmp_path)
    path_calls = {"outcome": 0, "prepared": 0}
    original_outcome_path = artifacts._outcome_path
    original_prepared_path = artifacts._prepared_outcome_path

    def outcome_path(ref):
        path_calls["outcome"] += 1
        return original_outcome_path(ref)

    def prepared_path(ref):
        path_calls["prepared"] += 1
        return original_prepared_path(ref)

    monkeypatch.setattr(artifacts, "_outcome_path", outcome_path)
    monkeypatch.setattr(artifacts, "_prepared_outcome_path", prepared_path)

    assert artifacts.load_outcome(job_ref) is None
    assert artifacts.load_outcome(job_ref) is None
    assert artifacts.load_prepared_outcome(job_ref) is None
    assert artifacts.load_prepared_outcome(job_ref) is None
    assert path_calls == {"outcome": 1, "prepared": 1}

    prepared = artifacts.save_prepared_outcome(
        job_ref,
        result={"response_id": "response-1"},
        response_id="response-1",
        consumer_id="consumer-1",
        lease_id="lease-1",
    )
    prepared["result"]["response_id"] = "caller mutation"
    assert artifacts.load_prepared_outcome(job_ref)["result"]["response_id"] == (
        "response-1"
    )
    assert path_calls["prepared"] == 2

    outcome = artifacts.save_outcome(job_ref, {"state": "failed"})
    outcome["state"] = "caller mutation"
    assert artifacts.load_outcome(job_ref)["state"] == "failed"
    assert path_calls["outcome"] == 2


def test_crash_after_prepared_persistence_recovers_ack_and_finalizes(
    tmp_path,
) -> None:
    application, artifacts, job_ref, response = _fixture(tmp_path)
    prepared = _prepared(
        artifacts,
        job_ref,
        _claim(application, job_ref),
    )

    outcome = _recover_xingshi_formal_prepared_outcome(
        application,
        artifacts,
        job_ref,
        prepared,
        consumer_id=_xingshi_formal_consumer_id(job_ref),
    )

    assert outcome is not None
    assert outcome["state"] == "failed"
    assert outcome["error"]["retryable"] is True
    assert (
        application.runtime.inspect_response(response.response_id).status
        == ResponseDeliveryStatus.DELIVERED
    )


def test_crash_after_ack_receipt_before_finalize_is_idempotent(
    tmp_path,
) -> None:
    application, artifacts, job_ref, _ = _fixture(tmp_path)
    prepared = _prepared(
        artifacts,
        job_ref,
        _claim(application, job_ref),
    )
    intent = prepared["ack_intent"]
    ack = application.runtime.ack_response(
        intent["response_id"],
        consumer_id=intent["consumer_id"],
        lease_id=intent["lease_id"],
    )
    artifacts.save_ack_receipt(job_ref, ack.model_dump(mode="json"))

    outcome = _recover_xingshi_formal_prepared_outcome(
        application,
        artifacts,
        job_ref,
        prepared,
        consumer_id=_xingshi_formal_consumer_id(job_ref),
    )

    assert outcome is not None
    assert outcome == artifacts.load_outcome(job_ref)
    assert artifacts.finalize_prepared_outcome(job_ref) == outcome


def test_crash_after_ack_before_ack_receipt_recovers_from_outbox_state(
    tmp_path,
) -> None:
    application, artifacts, job_ref, _ = _fixture(tmp_path)
    prepared = _prepared(
        artifacts,
        job_ref,
        _claim(application, job_ref),
    )
    intent = prepared["ack_intent"]
    application.runtime.ack_response(
        intent["response_id"],
        consumer_id=intent["consumer_id"],
        lease_id=intent["lease_id"],
    )

    outcome = _recover_xingshi_formal_prepared_outcome(
        application,
        artifacts,
        job_ref,
        prepared,
        consumer_id=_xingshi_formal_consumer_id(job_ref),
    )

    assert outcome is not None
    assert outcome["response_outbox"]["status"] == "delivered"


def test_formal_failure_disposition_is_independent_of_response_delivery_path(
    tmp_path,
) -> None:
    _, _, _, retryable_response = _fixture(tmp_path)
    response_failure = _xingshi_formal_failure_disposition(
        HubRunStatus.FAILED,
        _xingshi_formal_response_error_code(retryable_response),
    )
    assert response_failure.code == HUB_AGENT_MODEL_FAILED
    assert response_failure.step_retryable is True

    terminal_metadata = _model_failure_metadata()
    record = SimpleNamespace(
        state=SimpleNamespace(
            status=HubRunStatus.FAILED,
            failure_code=HUB_AGENT_MODEL_FAILED,
            cancellation_reason=None,
        ),
        terminal_response_intent=TerminalResponseIntent(
            kind=HubResponseKind.ERROR,
            items=retryable_response.items,
            metadata=terminal_metadata,
            emission_key="error:formal-run",
        ),
    )
    delivered = _xingshi_formal_record_failure_disposition(
        record,
        retryable_response,
    )
    fallback = _xingshi_formal_record_failure_disposition(record)
    assert delivered == fallback
    assert delivered.code == HUB_AGENT_MODEL_FAILED
    assert delivered.step_retryable is True
    assert delivered.continuable is True
    assert _xingshi_formal_terminal_response_metadata(record) == terminal_metadata

    permanent = retryable_response.model_copy(
        update={
            "items": [
                ResponseErrorItem(
                    code="xingshi.formal.output_contract_invalid",
                    message="Invalid schema.",
                    retryable=False,
                )
            ]
        }
    )
    permanent_failure = _xingshi_formal_failure_disposition(
        HubRunStatus.FAILED,
        _xingshi_formal_response_error_code(permanent),
    )
    assert permanent_failure.code == "xingshi.formal.output_contract_invalid"
    assert permanent_failure.step_retryable is False
    unknown = retryable_response.model_copy(
        update={
            "items": [
                ResponseErrorItem(
                    code="provider.unavailable",
                    message="Unknown provider error.",
                    retryable=True,
                )
            ]
        }
    )
    unknown_failure = _xingshi_formal_failure_disposition(
        HubRunStatus.FAILED,
        _xingshi_formal_response_error_code(unknown),
    )
    assert unknown_failure.code == "provider.unavailable"
    assert unknown_failure.step_retryable is False
    assert _xingshi_formal_failure_disposition(
        HubRunStatus.TIMED_OUT,
        "xingshi.formal.execution_failed",
    ).step_retryable
    assert not _xingshi_formal_failure_disposition(
        HubRunStatus.FAILED,
        "xingshi.formal.output_contract_invalid",
    ).step_retryable
    uncertain = _xingshi_formal_failure_disposition(
        HubRunStatus.FAILED,
        HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
    )
    assert uncertain.step_retryable is False
    assert uncertain.continuable is True


@pytest.mark.parametrize("with_outbox", [True, False], ids=["outbox", "fallback"])
def test_formal_poll_handler_uses_one_terminal_failure_policy(
    tmp_path,
    with_outbox: bool,
    monkeypatch,
) -> None:
    runtime = _Runtime()
    job_ref = XingshiFormalJobRef(
        run_id="formal-run-handler",
        job_id="formal-job-handler",
        step_id="formal-step-handler",
        attempt=2,
        timezone_name="UTC",
        window_start_unix_ms=10,
        window_end_exclusive_unix_ms=20,
        beichen_run_id=new_run_id(),
        input_sha256="d" * 64,
    )
    source_metadata = {
        "formal_job_id": job_ref.job_id,
        "formal_run_id": job_ref.run_id,
        "formal_step_id": job_ref.step_id,
        "formal_attempt": job_ref.attempt,
        "formal_timezone_name": job_ref.timezone_name,
        "formal_window_start_unix_ms": job_ref.window_start_unix_ms,
        "formal_window_end_exclusive_unix_ms": (
            job_ref.window_end_exclusive_unix_ms
        ),
        "formal_generation": job_ref.generation,
        "formal_supersedes_run_id": job_ref.supersedes_run_id,
        "formal_supersession_kind": job_ref.supersession_kind,
        "formal_source_fingerprint_sha256": job_ref.source_fingerprint_sha256,
        "formal_target_journal_binding_sha256": (
            job_ref.target_journal_binding_sha256
        ),
        "formal_input_sha256": job_ref.input_sha256,
        "formal_reading_view_sha256": "e" * 64,
        "formal_output_contract_version": "xingshi.proposal.v1",
    }
    metadata = _model_failure_metadata()
    items = [
        ResponseErrorItem(
            code=HUB_AGENT_MODEL_FAILED,
            message="Model attempt failed.",
            retryable=False,
        )
    ]
    record = SimpleNamespace(
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter=XINGSHI_FORMAL_ADAPTER,
                instance_id=XINGSHI_FORMAL_INSTANCE,
                metadata=source_metadata,
            )
        ),
        state=SimpleNamespace(
            status=HubRunStatus.FAILED,
            failure_code=HUB_AGENT_MODEL_FAILED,
            cancellation_reason=None,
        ),
        terminal_response_intent=TerminalResponseIntent(
            kind=HubResponseKind.ERROR,
            items=items,
            metadata=metadata,
            emission_key="error:formal-run-handler",
        ),
    )

    reads: list[str] = []

    def get(run_id: str):
        reads.append(run_id)
        assert run_id == job_ref.beichen_run_id
        return record

    forbidden_calls: list[str] = []

    def forbidden(name: str):
        def call(*_args, **_kwargs):
            forbidden_calls.append(name)
            raise AssertionError(f"poll must not call {name}")

        return call

    application = SimpleNamespace(
        runtime=runtime,
        runtime_state=SimpleNamespace(
            run_repository=SimpleNamespace(get=get),
        ),
        submit_event=forbidden("submit_event"),
        restart=forbidden("restart"),
        new_run=forbidden("new_run"),
    )
    artifacts = XingshiFormalArtifactStore(tmp_path / "handler-artifacts")
    monkeypatch.setattr(artifacts, "load_reading_view", lambda _sha256: {})

    if with_outbox:
        runtime.delivery.publish(
            HubResponse(
                run_id=job_ref.beichen_run_id,
                inbound_event_id=new_event_id(),
                sequence=1,
                kind=HubResponseKind.ERROR,
                reply_target=ReplyTarget(
                    adapter=XINGSHI_FORMAL_ADAPTER,
                    instance_id=XINGSHI_FORMAL_INSTANCE,
                    address={"job_id": job_ref.job_id},
                ),
                items=items,
                metadata=metadata,
            ),
            emission_key="formal-handler-error",
        )

    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = application
    sidecar.xingshi_formal_artifacts = artifacts
    responder = _PollResponder()
    sidecar._handle_xingshi_formal_poll(
        SidecarRequest(
            request_id=f"formal-handler-{with_outbox}",
            operation="xingshi.formal.poll",
            trace={},
            payload=job_ref.model_dump(mode="json"),
            max_output_bytes=65_536,
        ),
        responder,  # type: ignore[arg-type]
    )

    assert reads == [job_ref.beichen_run_id]
    assert forbidden_calls == []
    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["state"] == "failed"
    assert responder.result["error"] == {
        "code": HUB_AGENT_MODEL_FAILED,
        "retryable": True,
    }
    assert responder.result["response_metadata"] == metadata
    if with_outbox:
        assert isinstance(responder.result["response_id"], str)
        assert responder.result["response_outbox"]["status"] == "delivered"
    else:
        assert responder.result["response_id"] is None
        assert responder.result["response_outbox"] is None


def test_pending_formal_poll_does_not_reload_frozen_reading_view(
    tmp_path,
    monkeypatch,
) -> None:
    runtime = _Runtime()
    job_ref = XingshiFormalJobRef(
        run_id="formal-run-pending",
        job_id="formal-job-pending",
        step_id="formal-step-pending",
        attempt=1,
        timezone_name="UTC",
        window_start_unix_ms=10,
        window_end_exclusive_unix_ms=20,
        beichen_run_id=new_run_id(),
        input_sha256="d" * 64,
    )
    source_metadata = {
        "formal_job_id": job_ref.job_id,
        "formal_run_id": job_ref.run_id,
        "formal_step_id": job_ref.step_id,
        "formal_attempt": job_ref.attempt,
        "formal_timezone_name": job_ref.timezone_name,
        "formal_window_start_unix_ms": job_ref.window_start_unix_ms,
        "formal_window_end_exclusive_unix_ms": (
            job_ref.window_end_exclusive_unix_ms
        ),
        "formal_generation": job_ref.generation,
        "formal_supersedes_run_id": job_ref.supersedes_run_id,
        "formal_supersession_kind": job_ref.supersession_kind,
        "formal_source_fingerprint_sha256": job_ref.source_fingerprint_sha256,
        "formal_target_journal_binding_sha256": (
            job_ref.target_journal_binding_sha256
        ),
        "formal_input_sha256": job_ref.input_sha256,
        "formal_reading_view_sha256": "e" * 64,
        "formal_output_contract_version": "xingshi.proposal.v1",
    }
    record = SimpleNamespace(
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter=XINGSHI_FORMAL_ADAPTER,
                instance_id=XINGSHI_FORMAL_INSTANCE,
                metadata=source_metadata,
            )
        ),
        state=SimpleNamespace(status=HubRunStatus.RUNNING),
    )
    application = SimpleNamespace(
        runtime=runtime,
        runtime_state=SimpleNamespace(
            run_repository=SimpleNamespace(get=lambda _run_id: record),
        ),
    )
    artifacts = XingshiFormalArtifactStore(tmp_path / "pending-artifacts")

    def fail_read(_sha256):
        raise AssertionError("pending poll must not reload reading view")

    monkeypatch.setattr(artifacts, "load_reading_view", fail_read)
    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = application
    sidecar.xingshi_formal_artifacts = artifacts
    responder = _PollResponder()

    sidecar._handle_xingshi_formal_poll(
        SidecarRequest(
            request_id="formal-handler-pending",
            operation="xingshi.formal.poll",
            trace={},
            payload=job_ref.model_dump(mode="json"),
            max_output_bytes=65_536,
        ),
        responder,  # type: ignore[arg-type]
    )

    assert responder.failure is None
    assert responder.result["state"] == "pending"


def test_terminal_intent_preserves_timed_out_formal_error_code() -> None:
    record = SimpleNamespace(
        state=SimpleNamespace(failure_code=None, cancellation_reason=None),
        terminal_response_intent=TerminalResponseIntent(
            kind=HubResponseKind.ERROR,
            items=[
                ResponseErrorItem(
                    code=HUB_AGENT_TOOL_FAILURE_LIMIT,
                    message="Too many consecutive tool batches failed.",
                    retryable=True,
                )
            ],
            emission_key="timeout:formal-run",
        ),
    )

    assert _xingshi_formal_terminal_error_code(record) == HUB_AGENT_TOOL_FAILURE_LIMIT
    assert _xingshi_formal_terminal_error_code(
        SimpleNamespace(
            state=SimpleNamespace(failure_code=None, cancellation_reason=None),
            terminal_response_intent=None,
        )
    ) == "xingshi.formal.execution_failed"


def test_formal_retry_continuation_requires_exact_retryable_source_binding() -> None:
    source_run_id = new_run_id()
    binding = "b" * 64
    metadata = {
        "workspace_id": "workspace-1",
        "formal_job_id": "job-1",
        "formal_run_id": "formal-run-1",
        "formal_step_id": "03-daily-event",
        "formal_generation": 1,
        "formal_attempt": 1,
        "formal_continuation_binding_sha256": binding,
    }
    record = SimpleNamespace(
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter=XINGSHI_FORMAL_ADAPTER,
                instance_id=XINGSHI_FORMAL_INSTANCE,
                metadata=metadata,
            )
        ),
        state=SimpleNamespace(
            status=HubRunStatus.TIMED_OUT,
            failure_code=None,
            cancellation_reason=None,
        ),
        terminal_response_intent=None,
    )

    class Repository:
        def get(self, run_id: str):
            assert run_id == source_run_id
            return record

    application = SimpleNamespace(
        runtime_state=SimpleNamespace(run_repository=Repository())
    )
    payload = SimpleNamespace(
        continuation_source_beichen_run_id=source_run_id,
        workspace_id="workspace-1",
        job_id="job-1",
        run_id="formal-run-1",
        step_id="03-daily-event",
        generation=1,
        attempt=2,
    )
    assert (
        _validate_xingshi_formal_continuation(
            application,
            payload,
            continuation_binding_sha256=binding,
        )
        == source_run_id
    )

    payload.attempt = 1
    with pytest.raises(ValueError, match="continuation_source_invalid"):
        _validate_xingshi_formal_continuation(
            application,
            payload,
            continuation_binding_sha256=binding,
        )
    payload.attempt = 2
    with pytest.raises(ValueError, match="continuation_source_invalid"):
        _validate_xingshi_formal_continuation(
            application,
            payload,
            continuation_binding_sha256="c" * 64,
        )

    record.state.status = HubRunStatus.CANCELLED
    record.state.cancellation_reason = "xingshi_formal_retry_continuation"
    assert (
        _validate_xingshi_formal_continuation(
            application,
            payload,
            continuation_binding_sha256=binding,
        )
        == source_run_id
    )
    record.state.cancellation_reason = "xingshi_formal_cancelled"
    with pytest.raises(ValueError, match="continuation_source_invalid"):
        _validate_xingshi_formal_continuation(
            application,
            payload,
            continuation_binding_sha256=binding,
        )

    record.state.status = HubRunStatus.FAILED
    record.state.cancellation_reason = None
    record.state.failure_code = HUB_AGENT_MODEL_INVOCATION_UNCERTAIN
    assert (
        _validate_xingshi_formal_continuation(
            application,
            payload,
            continuation_binding_sha256=binding,
        )
        == source_run_id
    )
    record.state.failure_code = "xingshi.formal.output_contract_invalid"
    with pytest.raises(ValueError, match="continuation_source_invalid"):
        _validate_xingshi_formal_continuation(
            application,
            payload,
            continuation_binding_sha256=binding,
        )


def test_immediate_two_phase_ack_path_persists_final_outcome(
    tmp_path,
) -> None:
    application, artifacts, job_ref, _ = _fixture(tmp_path)
    prepared = _prepared(
        artifacts,
        job_ref,
        _claim(application, job_ref),
    )

    outcome = _ack_and_finalize_xingshi_formal_outcome(
        application,
        artifacts,
        job_ref,
        prepared,
    )

    assert outcome["state"] == "failed"
    assert outcome["response_outbox"]["status"] == "delivered"
