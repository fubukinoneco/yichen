from datetime import datetime, timezone

from core.beichen_hub import (
    CompositeContextProvider,
    CurrentContentAdapter,
    JsonPersonaStateStore,
    PromptManager,
    PromptingConfig,
)
from core.beichen_hub.contracts import AgentSession, new_invocation_id, new_run_id
from core.beichen_hub.information_control import (
    GovernanceProjection,
    IdentityProjection,
    LegacyInboundEventAdapter,
    ModelProjectionDescription,
    ModelRole,
    ProjectionEvidence,
    ProjectionStatus,
    build_final_inbound,
    build_model_visible_information,
)
from core.beichen_hub.xingshi_graph.context_provider import HostFormalMemoryContextProvider
from core.llm_core import ChatMessage, ContentPart, ToolCall

from .runtime_factories import message_event


def _projection(event):
    normalized = LegacyInboundEventAdapter().adapt(event)
    now = datetime.now(timezone.utc)
    evidence = (ProjectionEvidence(provider="test", evidence_id="source-test"),)
    final = build_final_inbound(
        normalized,
        received_at=now,
        experience_order=1,
        standardized_at=now,
        identity=IdentityProjection(
            status=ProjectionStatus.UNRESOLVED, revision="identity-r1", evidence=evidence
        ),
        governance=GovernanceProjection(
            status=ProjectionStatus.UNRESOLVED, revision="governance-r1", evidence=evidence
        ),
        source_revision="source-r1",
    )
    return build_model_visible_information(
        projection_id="projection-1",
        source=final,
        role=ModelRole.USER,
        content=final.content,
        projection=ModelProjectionDescription(
            projection_version="test-v1",
            purpose="prompt-test",
            selected_part_ids=tuple(part.part_id for part in final.content),
            source_revisions=("source-r1",),
        ),
    )


class _FormalBridge:
    def __init__(self, current_id):
        self.calls = 0
        self.records = [
            self.record("memory-current", current_id, "CURRENT_BODY"),
            self.record("memory-prior", "prior-information", "PRIOR_BODY"),
            self.record("memory-other", "other-information", "OTHER_BODY"),
        ]

    @staticmethod
    def record(memory_id, source_id, text):
        return {
            "zone_schema_version": 1,
            "canonical_memory_id": memory_id,
            "path": {
                "ingress_domain": "external_channel",
                "stable_endpoint": "test-endpoint",
                "activity_scope": "test-session",
            },
            "memory_type": "inbound.human_message",
            "source_identity": {
                "actor": {"channel_account_id": "test-user"},
                "source": {"information_id": source_id},
                "identity_snapshot": None,
            },
            "body_parts": [{"kind": "text", "text": text}],
            "relations": [],
            "memory_status": {"state": "complete", "objective_report": None},
            "experienced_at": "2026-09-24T00:00:00Z",
            "revision": 1,
        }

    def request(self, run_id, method, payload):
        assert method == "xingshi.business.query"
        self.calls += 1
        return {
            "dataset": "formal_memory_context",
            "records": self.records,
            "limit": 50,
            "offset": 0,
            "next_offset": None,
            "output_bytes": 3000,
            "truncated": False,
        }


def test_projected_source_survives_session_persistence_without_changing_body():
    event = message_event("source-provenance", text="CURRENT_BODY")
    projection = _projection(event)
    message = CurrentContentAdapter().to_projected_user_message(
        projection, source_event=event
    )
    session = AgentSession(
        run_id=new_run_id(), root_event_id=event.event_id, prior_history=[message]
    )
    restored = AgentSession.model_validate_json(session.model_dump_json())
    assert restored.prior_history[0].context_source_information_id == (
        projection.source_information_id
    )
    assert restored.prior_history[0].content == [
        ContentPart(type="text", text="CURRENT_BODY")
    ]


def test_legacy_message_serialization_does_not_add_null_provenance():
    message = ChatMessage(
        role="user", content=[ContentPart(type="text", text="legacy")]
    )
    assert "context_source_information_id" not in message.model_dump(mode="json")


def test_prompt_dedup_restores_formal_source_after_history_compaction(tmp_path):
    event = message_event("source-dedup", text="CURRENT_BODY")
    projection = _projection(event)
    bridge = _FormalBridge(projection.source_information_id)
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(
            providers=(HostFormalMemoryContextProvider(bridge),)
        ),
    )
    prior = ChatMessage(
        role="user",
        content=[ContentPart(type="text", text="PRIOR_BODY")],
        context_source_information_id="prior-information",
    )
    continuation = [
        ChatMessage(
            role="assistant",
            tool_calls=[ToolCall(call_id="call-1", name="test_tool", arguments={})],
        ),
        ChatMessage(
            role="tool", tool_call_id="call-1",
            content=[ContentPart(type="text", text='{"status":"succeeded"}')],
        ),
    ]
    frozen = manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        current_information=projection,
        prior_messages=[prior],
        continuation_messages=continuation,
    )
    assert len(frozen.context.selected) == 3
    assert set(frozen.context.query.excluded_information_ids) == {
        projection.source_information_id, "prior-information"
    }
    before = manager.assemble_frozen(frozen, persist_snapshot=False)
    assert "CURRENT_BODY" not in before.snapshot.system_prompt
    assert "PRIOR_BODY" not in before.snapshot.system_prompt
    assert "OTHER_BODY" in before.snapshot.system_prompt
    assert before.messages[-2:] == continuation

    compacted = manager.bind_compacted_history(frozen, [], continuation)
    after = manager.assemble_frozen(compacted, persist_snapshot=False)
    assert "CURRENT_BODY" not in after.snapshot.system_prompt
    assert "PRIOR_BODY" in after.snapshot.system_prompt
    assert "OTHER_BODY" in after.snapshot.system_prompt
    assert after.messages[-2:] == continuation
    assert bridge.calls == 1


def test_runner_rebudgets_memory_restored_by_history_compaction(tmp_path, monkeypatch):
    from core.beichen_hub import AgentConfig, HubRunStatus
    from core.beichen_hub.agent.messages import estimate_request_tokens
    from .test_agent_runner import build_runtime, core_admin_message_event, final_output, wait_until

    limit = 12_000
    runtime, gateway, recorder, runner, _ = build_runtime(
        tmp_path,
        [final_output("completed")],
        agent_config=AgentConfig(max_context_tokens=limit, reserved_output_tokens=256),
    )
    bridge = _FormalBridge("unused")
    bridge.records = [
        bridge.record("large-formal-copy", "large-prior-source", "LARGE_" * 30_000)
    ]
    runner._prompt_manager.context_retriever = CompositeContextProvider(
        providers=(HostFormalMemoryContextProvider(bridge),),
        max_characters=2_097_152,
    )
    acquire = runner.session_repository.acquire

    def acquire_with_prior(**kwargs):
        lease = acquire(**kwargs)
        if not lease.session.prior_history:
            runner._save(
                lease,
                lease.session.model_copy(update={"prior_history": [
                    ChatMessage(
                        role="user",
                        content=[ContentPart(type="text", text="LARGE_" * 30_000)],
                        context_source_information_id="large-prior-source",
                    ),
                    ChatMessage(
                        role="assistant", content=[ContentPart(type="text", text="prior reply")]
                    ),
                ]}),
            )
        return lease

    monkeypatch.setattr(runner.session_repository, "acquire", acquire_with_prior)
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("restored-memory-budget"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status in {
            HubRunStatus.COMPLETED, HubRunStatus.FAILED
        })
        state = runtime.get_run(submitted.run_id)
        assert state.status == HubRunStatus.COMPLETED, state.failure_code
        assert len(gateway.requests) == 1
        request = gateway.requests[0]
        assert estimate_request_tokens(request.input.messages, request.tools) <= limit
        assert "large-formal-copy" not in request.input.messages[0].content[0].text
        assert bridge.calls == 1
        assert any(event["event"] == "agent.history_compacted" for event in recorder.process_events)
    finally:
        runtime.stop()
