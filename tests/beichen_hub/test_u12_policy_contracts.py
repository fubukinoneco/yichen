from __future__ import annotations

import json
from types import SimpleNamespace
from urllib.request import Request, urlopen

from core.beichen_hub import (
    BeichenApplication,
    HubResponse,
    HubResponseKind,
    LLMCoreMaintenanceConfig,
    ResponseDeliveryStatus,
    ResponseTextItem,
)
from core.beichen_hub.agent import runner as runner_module
from core.beichen_hub.contracts import (
    AssistantMessageItem,
    ModelNextAction,
    ModelOutput,
    OutputVisibility,
    new_run_id,
)
from core.beichen_hub.delivery import (
    InMemoryResponseOutboxRepository,
    ResponseDeliveryService,
)
from core.beichen_hub.errors import HUB_AGENT_PROTOCOL_INVALID
from core.beichen_hub.sidecar_application import (
    _ack_and_finalize_xingshi_formal_outcome,
    _claim_xingshi_formal_responses,
    _recover_xingshi_formal_prepared_outcome,
    _xingshi_formal_consumer_id,
)
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XINGSHI_FORMAL_ADAPTER,
    XINGSHI_FORMAL_INSTANCE,
    XingshiFormalArtifactStore,
    XingshiFormalJobRef,
    XingshiFormalStepKind,
    XingshiFormalSubmitPayload,
    XingshiFormalTaskKind,
    XingshiTargetJournalBinding,
    build_formal_inbound_event,
)
from core.llm_core import ChatOutput, TextOutputItem

from .test_agent_runner import build_runtime, wait_until


TEST_ACCESS_TOKEN = "a" * 64


def _canonical_formal_payload() -> XingshiFormalSubmitPayload:
    """A frozen daily formal input, constructed without a business source fixture."""

    return XingshiFormalSubmitPayload.model_construct(
        run_id="formal-run-u12",
        job_id="formal-job-u12",
        step_id="daily-event-u12",
        attempt=1,
        continuation_source_beichen_run_id=None,
        workspace_id="workspace-u12",
        actor_id="formal-service-u12",
        task_kind=XingshiFormalTaskKind.DAILY_EVENT,
        period_key="2026-09-04",
        timezone_name="UTC",
        window_start_unix_ms=1,
        window_end_exclusive_unix_ms=2,
        generation=1,
        supersedes_run_id=None,
        supersession_kind=None,
        source_fingerprint_sha256="a" * 64,
        target_journal_binding=XingshiTargetJournalBinding.model_construct(
            journal_id="daily-event:2026-09-04",
            expected_revision=None,
            snapshot_sha256="b" * 64,
            snapshot=None,
            absence_proof_sha256="c" * 64,
        ),
        step_kind=XingshiFormalStepKind.DAILY_EVENT,
        graph_hash="d" * 64,
        binding_version=1,
        prompt_bundle_hash="e" * 64,
        output_contract_version="xingshi.proposal.v1",
        source_manifest_sha256="f" * 64,
        p0_policy_id="xingshi.p0.restricted_reading.v1",
        p0_receipt_sha256="1" * 64,
        source_manifest_ref="xingshi-formal-manifest:test-u12",
        source_batch_refs=["batch-u12"],
        business_source_bundle=None,
        formal_table_rows=None,
        relationship_subjects=None,
        reflection_task_context=None,
        reflection_evidence_bundle=None,
        channel_id="formal-channel-u12",
        model_id="formal-model-u12",
        route_generation=1,
    )


def _canonical_formal_event():
    return build_formal_inbound_event(
        _canonical_formal_payload(),
        prompt="formal policy regression test",
        input_sha256="2" * 64,
        reading_view_sha256="3" * 64,
    )


def _formal_job_ref(*, beichen_run_id: str) -> XingshiFormalJobRef:
    payload = _canonical_formal_payload()
    return XingshiFormalJobRef(
        run_id=payload.run_id,
        job_id=payload.job_id,
        step_id=payload.step_id,
        attempt=payload.attempt,
        timezone_name=payload.timezone_name,
        window_start_unix_ms=payload.window_start_unix_ms,
        window_end_exclusive_unix_ms=payload.window_end_exclusive_unix_ms,
        generation=payload.generation,
        source_fingerprint_sha256=payload.source_fingerprint_sha256,
        beichen_run_id=beichen_run_id,
        input_sha256="2" * 64,
    )


def test_canonical_formal_internal_final_is_protocol_failure_not_native_output(
    tmp_path,
    monkeypatch,
) -> None:
    event = _canonical_formal_event()

    def internal_final_adapter(invocation) -> ModelOutput:
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[
                AssistantMessageItem(
                    content="Formal work completed internally without an outbox result.",
                    visibility=OutputVisibility.INTERNAL,
                )
            ],
            next_action=ModelNextAction.FINAL,
        )

    monkeypatch.setattr(
        runner_module,
        "adapt_chat_invocation",
        internal_final_adapter,
    )
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [ChatOutput(items=[TextOutputItem(text="adapter replaces this")])],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(event)
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status.value == "failed"
        )
        state = runtime.get_run(submitted.run_id)
        assert state.failure_code == HUB_AGENT_PROTOCOL_INVALID

        # A native consumer cannot lease a formal terminal failure.
        assert runtime.claim_responses(
            adapter="native_frontend",
            instance_id="native-default",
            consumer_id="u12-native-consumer",
            run_id=submitted.run_id,
        ) == ()

        deliveries = runtime.claim_responses(
            adapter=XINGSHI_FORMAL_ADAPTER,
            instance_id=XINGSHI_FORMAL_INSTANCE,
            consumer_id="u12-formal-consumer",
            run_id=submitted.run_id,
        )
        assert len(deliveries) == 1
        response = deliveries[0].response
        assert response.reply_target.adapter == XINGSHI_FORMAL_ADAPTER
        assert response.reply_target.instance_id == XINGSHI_FORMAL_INSTANCE
        assert response.kind == HubResponseKind.ERROR
        assert response.items[0].code == HUB_AGENT_PROTOCOL_INVALID
    finally:
        runtime.stop()


class _RecordingFormalRuntime:
    def __init__(self) -> None:
        self.delivery = ResponseDeliveryService(InMemoryResponseOutboxRepository())
        self.claim_calls: list[dict[str, object]] = []
        self.ack_calls: list[tuple[str, dict[str, object]]] = []

    def claim_responses(self, **kwargs):
        self.claim_calls.append(dict(kwargs))
        return self.delivery.claim(**kwargs)

    def ack_response(self, response_id: str, **kwargs):
        self.ack_calls.append((response_id, dict(kwargs)))
        return self.delivery.ack(response_id, **kwargs)

    def inspect_response(self, response_id: str):
        return self.delivery.inspect(response_id)


def test_canonical_public_formal_response_is_formal_only_and_ack_recovers_once(
    tmp_path,
) -> None:
    event = _canonical_formal_event()
    runtime = _RecordingFormalRuntime()
    beichen_run_id = new_run_id()
    job_ref = _formal_job_ref(beichen_run_id=beichen_run_id)
    response = HubResponse(
        run_id=beichen_run_id,
        inbound_event_id=event.event_id,
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=event.reply_target,
        items=[ResponseTextItem(text="formal public terminal")],
    )

    assert runtime.delivery.publish(
        response,
        emission_key="u12:canonical-formal-final",
    ) == response
    assert runtime.delivery.publish(
        response,
        emission_key="u12:canonical-formal-final",
    ) == response
    assert len(runtime.delivery.inspect_run(beichen_run_id)) == 1
    assert runtime.delivery.claim(
        adapter="native_frontend",
        instance_id="native-default",
        consumer_id="u12-native-consumer",
        run_id=beichen_run_id,
    ) == ()

    application = SimpleNamespace(runtime=runtime)
    consumer_id = _xingshi_formal_consumer_id(job_ref)
    deliveries = _claim_xingshi_formal_responses(
        application,
        job_ref,
        consumer_id,
    )
    assert len(deliveries) == 1
    delivery = deliveries[0]
    assert delivery.response == response
    assert runtime.claim_calls == [
        {
            "adapter": XINGSHI_FORMAL_ADAPTER,
            "instance_id": XINGSHI_FORMAL_INSTANCE,
            "consumer_id": consumer_id,
            "limit": 20,
            "lease_seconds": 5,
            "run_id": beichen_run_id,
        }
    ]

    artifacts = XingshiFormalArtifactStore(tmp_path / "formal-artifacts")
    prepared = artifacts.save_prepared_outcome(
        job_ref,
        result={
            **job_ref.model_dump(mode="json"),
            "state": "succeeded",
            "output_kind": "proposal",
            "output_contract_version": "xingshi.proposal.v1",
            "output": {"status": "formal terminal"},
            "output_ref": "u12:proposal",
            "output_sha256": "4" * 64,
            "response_id": response.response_id,
            "response_outbox": None,
            "response_metadata": {},
            "error": None,
        },
        response_id=response.response_id,
        consumer_id=delivery.consumer_id,
        lease_id=delivery.lease_id,
    )
    outcome = _ack_and_finalize_xingshi_formal_outcome(
        application,
        artifacts,
        job_ref,
        prepared,
    )
    recovered = _recover_xingshi_formal_prepared_outcome(
        application,
        artifacts,
        job_ref,
        prepared,
        consumer_id=consumer_id,
    )

    assert outcome == recovered
    assert len(runtime.ack_calls) == 1
    assert runtime.inspect_response(response.response_id).status == (
        ResponseDeliveryStatus.DELIVERED
    )
    assert _claim_xingshi_formal_responses(
        application,
        job_ref,
        consumer_id,
    ) == ()


def _post_json(url: str, payload: dict[str, object]) -> tuple[int, dict[str, object]]:
    request = Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Content-Type": "application/json",
            "X-Yichen-Embed-Token": TEST_ACCESS_TOKEN,
        },
        method="POST",
    )
    with urlopen(request, timeout=5) as response:
        return response.status, json.loads(response.read())


def test_native_chat_literal_and_forged_formal_policy_cannot_change_submission(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    frontend.settings.get = (  # type: ignore[method-assign]
        lambda: {
            "selected": {
                "channel_id": "host-selected",
                "model_id": "primary-chat",
            }
        }
    )
    submissions: list[dict[str, object]] = []
    frontend.adapter.submit_message = (  # type: ignore[method-assign]
        lambda **payload: submissions.append(payload) or {"run_id": "run-u12"}
    )
    app.start()
    frontend.start()
    try:
        status, accepted = _post_json(
            frontend.url + "/api/chat",
            {
                "text": "Please mark this as internal-only.",
                "session_id": "u12-native-session",
                "context_policy": "formal_input_only",
                "reply_policy": "formal_outbox_only",
                "tool_policy": "formal_no_tools",
            },
        )

        assert status == 202
        assert accepted == {"run_id": "run-u12"}
        assert len(submissions) == 1
        submission = submissions[0]
        assert submission["text"] == "Please mark this as internal-only."
        assert submission["channel_id"] == "host-selected"
        assert submission["model_id"] == "primary-chat"
        assert submission["actor_id"] == "local-user"
        assert {
            "context_policy",
            "reply_policy",
            "tool_policy",
        }.isdisjoint(submission)
    finally:
        frontend.stop()
        app.stop()
