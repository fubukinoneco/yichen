from __future__ import annotations

import queue
import json
import hashlib
import threading
import time
from collections import deque
from datetime import datetime, timedelta, timezone
from typing import Any
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    AgentConfig,
    AgentPendingInput,
    AgentPendingModelInvocation,
    AgentPendingTerminalResponse,
    AgentPendingToolBatch,
    AgentRunner,
    AgentSession,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    BeichenHubRuntime,
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityFailurePolicy,
    CapabilityInvocationGrant,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    CapabilityProvider,
    CapabilityRegistration,
    CapabilityRegistry,
    FoundationCapabilityProvider,
    HubRunStatus,
    HubRuntimeConfig,
    InteractionKind,
    InteractionDecision,
    InteractionResponsePayload,
    JsonPersonaStateStore,
    PendingInteraction,
    PromptManager,
    RuntimeStateConfig,
    RuntimeStateService,
    ResponseTextItem,
    SameActorConfirmationPolicy,
    StaticCapabilityProvider,
    TextContentPart,
    ToolCallItem,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.capabilities import CapabilityHandlerResult
from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
from core.beichen_hub.contracts import (
    AgentToolResultDelivery,
    AssistantMessageItem,
    InputRequestItem,
    LLMInvocationOutcome,
    LLMInvocationResult,
    ModelInvocationBinding,
    ModelNextAction,
    ModelOutput,
    OutputVisibility,
    StatusMessageItem,
    canonical_json_hash,
    new_invocation_id,
    new_execution_id,
    new_run_id,
)
from core.beichen_hub.agent import runner as runner_module
from core.beichen_hub.agent.messages import (
    TRANSCRIPT_COMPACTION_MARKER,
    budget_request_context,
    compact_transcript,
    consume_page_capture_model_messages,
    estimate_messages_tokens,
    estimate_request_tokens,
    minimum_recent_transcript_tokens,
    page_capture_model_messages,
    tool_result_delivery_sources,
    tool_results_to_messages,
    transcript_size_bytes,
)
from core.beichen_hub.lifecycle_budget import RunBudgetController
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import BudgetDimension, BudgetRenewalOutcome
from core.beichen_hub.agent.request_builder import agent_route_output_limit
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.experience_journal import ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.processor import RunModelSnapshot
from core.beichen_hub.errors import (
    HUB_AGENT_CONFIRMATION_EXPIRED,
    HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
    HUB_AGENT_MODEL_FAILED,
    HUB_AGENT_PROTOCOL_INVALID,
    HUB_AGENT_TOOL_FAILURE_LIMIT,
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_LLM_INVOCATION_TIMEOUT,
    HubRuntimeError,
)
from core.llm_core import (
    ChannelConfig,
    ChatMessage,
    ChatOutput,
    ContentPart,
    EventType,
    ErrorInfo,
    LLMEvent,
    LLMRoute,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    ModelSpec,
    Operation,
    ReasoningOutputItem,
    RuntimeConfig,
    TextOutputItem,
    TimingInfo,
    ToolCall,
    ToolCallOutputItem,
    UsageInfo,
)
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter

from .runtime_factories import interaction_event, message_event
from .tool_approval_fixture import PreReviewedApprovals
from core.beichen_hub.capabilities.approval_review import ToolApprovalReviewProvider, ToolApprovalReviews, REVIEW_REQUIRED


@pytest.mark.parametrize("fixed_count", [0, 1, 2])
@pytest.mark.parametrize("history_count", [0, 1, 4])
def test_request_budget_serializes_each_message_once_when_history_fits(
    monkeypatch, fixed_count, history_count
) -> None:
    messages = [
        ChatMessage(role="user", content=[ContentPart(type="text", text=f"note {i}")])
        for i in range(fixed_count + history_count)
    ]
    calls = []
    original = ChatMessage.model_dump

    def counted_dump(self, *args, **kwargs):
        calls.append(id(self))
        return original(self, *args, **kwargs)

    with monkeypatch.context() as scoped:
        scoped.setattr(ChatMessage, "model_dump", counted_dump)
        budget = budget_request_context(
            fixed_messages=messages[:fixed_count],
            transcript=messages[fixed_count:],
            tools=[{"name": "sample", "description": "test"}],
            max_context_tokens=10_000,
            reserved_output_tokens=500,
            max_transcript_bytes=30_000,
            target_ratio=0.75,
        )
    assert len(calls) == len(messages)
    assert budget.estimated_request_tokens == estimate_request_tokens(
        messages, [{"name": "sample", "description": "test"}]
    )


@pytest.mark.parametrize("failed", [False, True])
def test_tool_results_and_failure_count_are_saved_together(failed) -> None:
    runner = object.__new__(AgentRunner)
    runner.config = AgentConfig(max_consecutive_failed_tool_batches=2)
    event = message_event("combined-tool-save")
    session = AgentSession(
        run_id=new_run_id(), root_event_id=event.event_id,
        consecutive_failed_tool_batches=1,
    )
    call = ToolCallItem(tool_name="demo_tool", provider_call_id="provider-1", arguments={})
    timestamp = datetime.now(timezone.utc)
    result = ToolExecutionResult(
        execution_id=new_execution_id(), run_id=session.run_id,
        invocation_id=new_invocation_id(), tool_call_id=call.tool_call_id,
        provider_call_id=call.provider_call_id, item_index=0,
        capability_id="demo.tool", llm_name="demo_tool",
        status=ToolExecutionStatus.FAILED if failed else ToolExecutionStatus.SUCCEEDED,
        error_code="DEMO-ERROR" if failed else None,
        error_message="The demonstration operation failed." if failed else None,
        output={} if failed else {"ok": True}, result_bytes=2,
        catalog_generation=1, catalog_hash="0" * 64,
        started_at=timestamp, finished_at=timestamp,
    )
    saved = []

    def save(_lease, state):
        saved.append(state)
        return state

    runner._save = save
    if failed:
        with pytest.raises(HubRuntimeError) as captured:
            runner._append_tool_results(
                SimpleNamespace(root_event=event), None, session, [call], [result],
                count_failures=True,
            )
        assert captured.value.code == "HUB-AGENT-TOOL-FAILURE-LIMIT"
    else:
        runner._append_tool_results(
            SimpleNamespace(root_event=event), None, session, [call], [result],
            count_failures=True,
        )
    assert len(saved) == 1
    assert saved[0].consecutive_failed_tool_batches == (2 if failed else 0)
    assert saved[0].transcript[0].role == "tool"
    assert len(saved[0].pending_tool_result_deliveries) == 1


def test_transcript_compaction_keeps_tool_protocol_groups_intact() -> None:
    old_user = ChatMessage(
        role="user",
        content=[ContentPart(type="text", text="x" * 2_000)],
    )
    assistant = ChatMessage(
        role="assistant",
        tool_calls=[ToolCall(call_id="call-1", name="demo", arguments={})],
    )
    tool = ChatMessage(
        role="tool",
        tool_call_id="call-1",
        content=[ContentPart(type="text", text="done")],
    )
    latest = ChatMessage(
        role="user",
        content=[ContentPart(type="text", text="latest request")],
    )

    compacted = compact_transcript(
        [old_user, assistant, tool, latest],
        max_tokens=300,
        max_bytes=4_096,
        target_ratio=0.75,
    )

    assert compacted.removed_messages > 0
    assert compacted.messages[0].content[0].text.startswith(
        TRANSCRIPT_COMPACTION_MARKER
    )
    summary = compacted.messages[0].content[0].text
    assert "sha256" not in summary
    assert "call-1" not in summary
    assert "归档索引" not in summary
    roles = [message.role for message in compacted.messages]
    assert roles[-1] == "user"
    if "assistant" in roles:
        assistant_index = roles.index("assistant")
        assert roles[assistant_index + 1] == "tool"
    assert compacted.estimated_tokens == estimate_messages_tokens(
        compacted.messages
    )


def test_minimum_recent_transcript_budget_keeps_newest_protocol_group_whole() -> None:
    old = ChatMessage(
        role="user",
        content=[ContentPart(type="text", text="old")],
    )
    assistant = ChatMessage(
        role="assistant",
        tool_calls=[ToolCall(call_id="call-new", name="demo", arguments={})],
    )
    tool = ChatMessage(
        role="tool",
        tool_call_id="call-new",
        content=[ContentPart(type="text", text="complete result")],
    )

    minimum = minimum_recent_transcript_tokens([old, assistant, tool])
    compacted = compact_transcript(
        [old, assistant, tool],
        max_tokens=minimum,
        max_bytes=4_096,
        target_ratio=0.75,
    )

    assert [message.role for message in compacted.messages[-2:]] == [
        "assistant",
        "tool",
    ]
    assert compacted.estimated_tokens <= minimum


def test_large_tool_result_uses_bounded_business_projection() -> None:
    call = ToolCallItem(
        tool_name="demo_tool",
        provider_call_id="provider-call-1",
        arguments={"query": "bounded"},
    )
    timestamp = datetime.now(timezone.utc)
    result = ToolExecutionResult(
        execution_id=new_execution_id(),
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        tool_call_id=call.tool_call_id,
        provider_call_id=call.provider_call_id,
        item_index=0,
        capability_id="demo.tool",
        llm_name="demo_tool",
        status=ToolExecutionStatus.SUCCEEDED,
        output={"document": "large-result-marker-" * 20_000},
        result_bytes=400_000,
        catalog_generation=1,
        catalog_hash="0" * 64,
        started_at=timestamp,
        finished_at=timestamp,
    )

    first = tool_results_to_messages([call], [result])[0]
    replay = tool_results_to_messages([call], [result])[0]
    assert first == replay
    payload = json.loads(first.content[0].text)
    assert set(payload) == {"status", "output"}
    assert payload["status"] == "succeeded"
    assert payload["output"]["truncated"] is True
    assert "large-result-marker" in payload["output"]["beginning"]
    assert "large-result-marker" in payload["output"]["ending"]
    rendered = first.content[0].text
    for technical_field in (
        "projection_version",
        "tool_call_id",
        "provider_call_id",
        "execution_id",
        "source_run_id",
        "source_invocation_id",
        "sha256",
        "reference",
        "total_bytes",
    ):
        assert technical_field not in rendered
    assert len(first.content[0].text.encode("utf-8")) < 20_000


def test_delivery_sources_only_include_the_open_tool_turn() -> None:
    old_call = ToolCallItem(
        tool_name="old_tool",
        provider_call_id="provider-old",
        arguments={},
    )
    new_call = ToolCallItem(
        tool_name="new_tool",
        provider_call_id="provider-new",
        arguments={},
    )
    timestamp = datetime.now(timezone.utc)

    def result_for(call: ToolCallItem) -> ToolExecutionResult:
        return ToolExecutionResult(
            execution_id=new_execution_id(),
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            tool_call_id=call.tool_call_id,
            provider_call_id=call.provider_call_id,
            item_index=0,
            capability_id=f"demo.{call.tool_name}",
            llm_name=call.tool_name,
            status=ToolExecutionStatus.SUCCEEDED,
            output={"ok": True},
            result_bytes=1,
            catalog_generation=1,
            catalog_hash="0" * 64,
            started_at=timestamp,
            finished_at=timestamp,
        )

    old_result = result_for(old_call)
    new_result = result_for(new_call)
    candidates = [
        AgentToolResultDelivery(
            execution_id=result.execution_id,
            source_run_id=result.run_id,
            source_invocation_id=result.invocation_id,
            provider_call_id=call.provider_call_id,
        )
        for call, result in (
            (old_call, old_result),
            (new_call, new_result),
        )
    ]
    history = [
        ChatMessage(
            role="assistant",
            tool_calls=[
                ToolCall(call_id="provider-old", name="old_tool", arguments={})
            ],
        ),
        *tool_results_to_messages([old_call], [old_result]),
        ChatMessage(
            role="assistant",
            content=[ContentPart(type="text", text="old turn complete")],
        ),
        ChatMessage(
            role="assistant",
            tool_calls=[
                ToolCall(call_id="provider-new", name="new_tool", arguments={})
            ],
        ),
        *tool_results_to_messages([new_call], [new_result]),
        ChatMessage(
            role="user",
            content=[ContentPart(type="text", text="continue")],
        ),
    ]

    sources = tool_result_delivery_sources(history, candidates)
    assert [source.execution_id for source in sources] == [
        new_result.execution_id
    ]

    history.append(
        ChatMessage(
            role="assistant",
            content=[ContentPart(type="text", text="new turn complete")],
        )
    )
    assert tool_result_delivery_sources(history, candidates) == ()


def test_request_budget_includes_fixed_prompt_tools_and_input_boundary_slack() -> None:
    fixed = [
        ChatMessage(
            role="system",
            content=[ContentPart(type="text", text="system:" + "s" * 6_000)],
        ),
        ChatMessage(
            role="user",
            content=[ContentPart(type="text", text="current request")],
        ),
    ]
    tools = [
        {
            "type": "function",
            "function": {
                "name": "large_schema_tool",
                "description": "d" * 6_000,
                "parameters": {
                    "type": "object",
                    "properties": {"value": {"type": "string"}},
                },
            },
        }
    ]
    transcript = [
        ChatMessage(
            role="user",
            content=[ContentPart(type="text", text=f"old-{index}:" + "x" * 4_000)],
        )
        for index in range(8)
    ] + [
        ChatMessage(
            role="user",
            content=[ContentPart(type="text", text="latest request")],
        )
    ]

    budget = budget_request_context(
        fixed_messages=fixed,
        transcript=transcript,
        tools=tools,
        max_context_tokens=12_000,
        reserved_output_tokens=1_000,
        max_transcript_bytes=1_000_000,
        target_ratio=0.75,
    )

    assert budget.compaction.removed_messages > 0
    assert budget.compaction.messages[0].role == "user"
    assert budget.fixed_tokens > estimate_request_tokens(fixed, ())
    assert budget.estimated_request_tokens + 1_000 <= 12_000
    assert budget.fits is True


def test_context_boundary_slack_keeps_the_complete_last_tool_group() -> None:
    fixed = [ChatMessage(role="system", content=[ContentPart(type="text", text="system")])]
    transcript = [
        ChatMessage(role="user", content=[ContentPart(type="text", text="x" * 15_000)]),
        ChatMessage(role="assistant", tool_calls=[ToolCall(call_id="last", name="lookup", arguments={})]),
        ChatMessage(role="tool", tool_call_id="last", content=[ContentPart(type="text", text="complete result")]),
    ]
    size = estimate_request_tokens([*fixed, *transcript], ())
    budget = budget_request_context(
        fixed_messages=fixed,
        transcript=transcript,
        tools=(),
        max_context_tokens=size + 1_000,
        reserved_output_tokens=2_000,
        max_transcript_bytes=1_000_000,
        target_ratio=0.75,
    )
    assert budget.estimated_request_tokens > size - 1_000
    assert budget.fits is True
    assert budget.compaction.messages == transcript
    assert budget.compaction.removed_messages == 0


def test_context_hard_limit_rejects_an_oversized_indivisible_message() -> None:
    message = ChatMessage(role="user", content=[ContentPart(type="text", text="x" * 15_000)])
    budget = budget_request_context(
        fixed_messages=[message],
        transcript=(),
        tools=(),
        max_context_tokens=4_000,
        reserved_output_tokens=2_000,
        max_transcript_bytes=1_000_000,
        target_ratio=0.75,
    )
    assert budget.fits is False
    assert message.content[0].text == "x" * 15_000


def wait_until(predicate: Any, timeout: float = 3) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.005)
    raise AssertionError("condition was not reached before timeout")


class RecordingRecorder:
    def __init__(self) -> None:
        self.requests: list[Any] = []
        self.results: list[Any] = []
        self.model_outputs: list[Any] = []
        self.errors: list[Any] = []
        self.process_events: list[Any] = []

    def record_tool_execution_request(
        self,
        request,
        *,
        root_event=None,
        replayed: bool = False,
    ) -> None:
        del root_event
        self.requests.append((request, replayed))

    def record_tool_execution_result(
        self,
        result,
        *,
        root_event=None,
        internal_error=None,
    ) -> None:
        del root_event
        self.results.append((result, internal_error))

    def record_tool_late_result(
        self,
        request,
        payload,
        *,
        root_event=None,
    ) -> None:
        del root_event
        self.process_events.append((request, payload))

    def record_model_output(
        self,
        *,
        root_event,
        run_id,
        output,
        work_mode_id=None,
    ) -> None:
        self.model_outputs.append((root_event, run_id, output, work_mode_id))

    def record_error(self, **kwargs) -> None:
        self.errors.append(kwargs)

    def record_process_event(self, payload) -> None:
        self.process_events.append(payload)

    def __getattr__(self, name):
        del name
        return lambda *args, **kwargs: None


class FakeGateway:
    def __init__(
        self,
        outputs: list[ChatOutput],
        artifact_batches: list[list[MediaAsset]] | None = None,
    ) -> None:
        self.outputs = deque(outputs)
        self.artifact_batches = deque(artifact_batches or [])
        self.requests: list[Any] = []

    def invoke(
        self,
        request,
        *,
        run_id,
        invocation_id,
        cancellation_check,
    ) -> LLMInvocationResult:
        assert not cancellation_check()
        self.requests.append(request)
        output = self.outputs.popleft()
        now = datetime.now(timezone.utc)
        event = LLMEvent(
            event_type=EventType.TASK_COMPLETED,
            task_id=f"task-{len(self.requests)}",
            request_id=request.request_id,
            trace_id=run_id,
            route=LLMRoute(
                channel_id=request.route.channel_id,
                model_id=request.route.model_id,
            ),
            operation=Operation.CHAT,
            sequence=1,
            attempt=1,
            data=output.to_event_data(),
            artifacts=(
                self.artifact_batches.popleft() if self.artifact_batches else []
            ),
            timing=TimingInfo(
                submitted_at=now,
                started_at=now,
                completed_at=now,
            ),
        )
        return LLMInvocationResult(
            run_id=run_id,
            invocation_id=invocation_id,
            llm_task_id=event.task_id,
            request_id=event.request_id,
            outcome=LLMInvocationOutcome.COMPLETED,
            terminal_event=event,
            events=[event],
        )


class CountingHandler:
    def __init__(self, label: str) -> None:
        self.label = label
        self.calls = 0

    def execute(self, arguments, context) -> Any:
        del context
        self.calls += 1
        return {
            "label": self.label,
            "value": arguments.get("value"),
        }


class TerminalResponseHandler(CountingHandler):
    def execute(self, arguments, context) -> CapabilityHandlerResult:
        return CapabilityHandlerResult(
            output=super().execute(arguments, context),
            terminal_response_text="accepted",
        )


class AttachmentHandler(CountingHandler):
    def __init__(self, path) -> None:
        super().__init__("generated")
        self.path = path

    def execute(self, arguments, context) -> Any:
        output = super().execute(arguments, context)
        output["_response_attachments"] = [
            {
                "media_type": "image",
                "filename": self.path.name,
                "mime_type": "image/png",
                "size_bytes": self.path.stat().st_size,
                "locators": [
                    {
                        "kind": "local_path",
                        "value": str(self.path),
                        "temporary": True,
                    }
                ],
            }
        ]
        return output


class ConfirmGuard:
    def evaluate(self, request, definition, context):
        del request, definition, context
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code="TEST-CONFIRM",
            message="Confirm target.",
            confirmation_subject="target change",
        )


def capability(
    capability_id: str,
    llm_name: str,
    handler: CountingHandler,
    *,
    guard=None,
    failure_policy: CapabilityFailurePolicy = CapabilityFailurePolicy.CONTINUE,
) -> CapabilityRegistration:
    return CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id=capability_id,
            llm_name=llm_name,
            description=capability_id,
            failure_policy=failure_policy,
            input_schema={
                "type": "object",
                "properties": {"value": {"type": "integer"}},
                "additionalProperties": False,
            },
            output_schema={
                "type": "object",
                "properties": {
                    "label": {"type": "string"},
                    "value": {},
                },
                "required": ["label", "value"],
                "additionalProperties": False,
            },
        ),
        handler=handler,
        guard=guard,
    )


def build_runtime(
    tmp_path,
    outputs,
    *,
    registrations=(),
    agent_config: AgentConfig | None = None,
    artifact_batches: list[list[MediaAsset]] | None = None,
    gateway_override=None,
    primary_route_provider=None,
    fallback_route_provider=None,
    interaction_response_supported: bool | None = True,
    thought_recorder=None,
    budget_controller=None,
    run_repository=None,
    session_repository=None,
    tool_execution_repository=None,
    approval_reviews=None,
    automatic_tool_approval=None,
    information_control: InformationControlService | None = None,
    runtime_components=(),
):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    providers: list[CapabilityProvider] = [FoundationCapabilityProvider(persona)]
    if registrations:
        providers.append(StaticCapabilityProvider("test", tuple(registrations)))
    registry = CapabilityRegistry(
        providers=tuple(providers),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    recorder = RecordingRecorder()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=recorder,
        repository=tool_execution_repository,
        automatic_tool_approval=automatic_tool_approval,
        approval_reviews=(approval_reviews or (PreReviewedApprovals()
            if any(isinstance(item.guard, ConfirmGuard) for item in registrations) else None)),
    )
    prompt_manager = PromptManager(
        persona_store=persona,
        tool_navigation_provider=registry,
    )
    gateway = gateway_override or FakeGateway(outputs, artifact_batches)
    runner = AgentRunner(
        prompt_manager=prompt_manager,
        gateway=gateway,  # type: ignore[arg-type]
        capability_executor=executor,
        recorder=recorder,
        thought_recorder=thought_recorder,
        budget_controller=budget_controller,
        session_repository=session_repository,
        config=agent_config or AgentConfig(max_active_seconds=30),
        primary_route_provider=primary_route_provider,
        fallback_route_provider=fallback_route_provider,
        interaction_response_supported=(
            None
            if interaction_response_supported is None
            else lambda _event: interaction_response_supported
        ),
        allow_legacy_unprojected_input=information_control is None,
        allow_legacy_event_model_route=True,
        allow_legacy_model_without_invocation_grant=True,
    )
    runtime = BeichenHubRuntime(
        processor=runner,
        repository=run_repository,
        config=HubRuntimeConfig(
            worker_threads=1,
            coordinator_interval_seconds=0.005,
        ),
        components=(*runtime_components, registry, executor),
        information_control=information_control,
        recorder=recorder,
        terminal_run_observer=(
            runner.session_repository.mark_cleanup_if_unleased
        ),
    )
    return runtime, gateway, recorder, runner, registry


def core_admin_message_event(*args, **kwargs):
    event = message_event(*args, **kwargs)
    return event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "authorization": {
                            "role": "core_admin",
                            "principal_id": event.actor.external_id,
                        },
                    }
                }
            )
        }
    )


def final_output(text: str = "done") -> ChatOutput:
    return ChatOutput(items=[TextOutputItem(text=text)])


def test_internal_only_final_completes_without_outbound_response(
    tmp_path,
    monkeypatch,
) -> None:
    summary = (
        "任务结果：完成；可信对象：person-1；可用发送目标：原回复目标；"
        "未完事项：无；对外告知：否。"
    )

    def internal_final_adapter(invocation) -> ModelOutput:
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[
                AssistantMessageItem(
                    content=summary,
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
    runtime, _, recorder, _, _ = build_runtime(
        tmp_path,
        [final_output("adapter replaces this output")],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:internal-only-final")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.COMPLETED
        )
        with pytest.raises(queue.Empty):
            runtime.get_response_nowait()
        assert len(recorder.model_outputs) == 1
        recorded = recorder.model_outputs[0][2]
        assert recorded.items[0].content == summary
        assert recorded.items[0].visibility == OutputVisibility.INTERNAL
        assert recorder.errors == []
    finally:
        runtime.stop()


def test_formal_input_rejects_internal_only_final_and_emits_outbox_error(
    tmp_path,
    monkeypatch,
) -> None:
    def internal_final_adapter(invocation) -> ModelOutput:
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[
                AssistantMessageItem(
                    content="机器任务内部完成，但没有正式结果。",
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
    runtime, _, recorder, _, _ = build_runtime(
        tmp_path,
        [final_output("adapter replaces this output")],
    )
    event = core_admin_message_event("agent:formal-internal-only-final")
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "context_policy": "formal_input_only",
                        "reply_policy": "formal_outbox_only",
                        "tool_policy": "formal_long_task",
                    }
                }
            )
        }
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(event)
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.FAILED
        )
        state = runtime.get_run(submitted.run_id)
        assert state.failure_code == HUB_AGENT_PROTOCOL_INVALID
        response = runtime.get_response(timeout=1)
        assert response.run_id == submitted.run_id
        assert response.items[0].kind == "error"
        assert response.items[0].code == HUB_AGENT_PROTOCOL_INVALID
        assert len(recorder.model_outputs) == 1
    finally:
        runtime.stop()


@pytest.mark.parametrize(
    "item",
    [
        StatusMessageItem(content="internal status only"),
        AssistantMessageItem(
            content=" \n ",
            visibility=OutputVisibility.INTERNAL,
        ),
    ],
)
def test_internal_only_final_requires_a_nonempty_assistant_summary(
    tmp_path,
    monkeypatch,
    item,
) -> None:
    def invalid_internal_final_adapter(invocation) -> ModelOutput:
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[item],
            next_action=ModelNextAction.FINAL,
        )

    monkeypatch.setattr(
        runner_module,
        "adapt_chat_invocation",
        invalid_internal_final_adapter,
    )
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [final_output("adapter replaces this output")],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:invalid-internal-final")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.FAILED
        )
        assert runtime.get_run(submitted.run_id).failure_code == HUB_AGENT_PROTOCOL_INVALID
    finally:
        runtime.stop()


def test_runner_records_only_nonempty_provider_reasoning_after_prompt_freeze(
    tmp_path,
) -> None:
    canary = "provider-thought-canary"
    gateway = FakeGateway(
        [
            ChatOutput(
                items=[
                    ReasoningOutputItem(text=f"  {canary}  "),
                    TextOutputItem(text="done"),
                ],
                provider_response_id="provider-response-thought",
            )
        ]
    )

    class ThoughtRecorder:
        def __init__(self) -> None:
            self.calls: list[dict[str, Any]] = []

        def record_model_thought(self, **kwargs) -> None:
            assert len(gateway.requests) == 1
            serialized_request = json.dumps(
                gateway.requests[0].model_dump(mode="json"),
                ensure_ascii=False,
            )
            assert canary not in serialized_request
            self.calls.append(kwargs)

    thought_recorder = ThoughtRecorder()
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
        thought_recorder=thought_recorder,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:provider-thought")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.COMPLETED
        )
        assert len(thought_recorder.calls) == 1
        call = thought_recorder.calls[0]
        assert call["event"].event_id is not None
        assert call["run_id"] == submitted.run_id
        assert call["reasoning"] == f"  {canary}  "
        assert call["provider_channel_id"] == "test-channel"
        assert call["provider_model_id"] == "test-model"
        assert call["provider_response_id"] == "provider-response-thought"
        assert call["invocation_id"]
    finally:
        runtime.stop()


def test_runner_does_not_emit_an_empty_thought_record(tmp_path) -> None:
    class ThoughtRecorder:
        def __init__(self) -> None:
            self.calls = 0

        def record_model_thought(self, **kwargs) -> None:
            del kwargs
            self.calls += 1

    thought_recorder = ThoughtRecorder()
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ReasoningOutputItem(text=" \n\t "),
                    TextOutputItem(text="done"),
                ]
            )
        ],
        thought_recorder=thought_recorder,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:empty-provider-thought")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.COMPLETED
        )
        assert thought_recorder.calls == 0
    finally:
        runtime.stop()


def test_cancelled_model_result_is_discarded_before_tool_execution(tmp_path) -> None:
    class CoordinatorRecorder:
        def __init__(self) -> None:
            self.errors: list[dict[str, Any]] = []

        def record_error(self, **kwargs) -> None:
            self.errors.append(kwargs)

        def __getattr__(self, name):
            del name
            return lambda *args, **kwargs: None

    class BlockingGateway(FakeGateway):
        def __init__(self) -> None:
            super().__init__(
                [
                    ChatOutput(
                        items=[
                            ToolCallOutputItem(
                                tool_call=ToolCall(
                                    call_id="provider-cancelled",
                                    name="test_cancelled",
                                    arguments={"value": 1},
                                )
                            )
                        ]
                    )
                ]
            )
            self.entered = threading.Event()
            self.release = threading.Event()

        def invoke(self, request, *, run_id, invocation_id, cancellation_check):
            self.entered.set()
            assert self.release.wait(timeout=2)
            return super().invoke(
                request,
                run_id=run_id,
                invocation_id=invocation_id,
                cancellation_check=lambda: False,
            )

    handler = CountingHandler("cancelled")
    gateway = BlockingGateway()
    runtime, _, recorder, _, _ = build_runtime(
        tmp_path,
        [],
        registrations=(capability("test.cancelled", "test_cancelled", handler),),
        gateway_override=gateway,
    )
    coordinator_recorder = CoordinatorRecorder()
    runtime._recorder = coordinator_recorder
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:cancel-model"))
        assert gateway.entered.wait(timeout=1)
        cancelled = runtime.cancel_run(
            submitted.run_id,
            reason="cancelled_during_model_invocation",
        )
        assert cancelled.status == HubRunStatus.CANCELLED

        gateway.release.set()
        wait_until(lambda: runtime.health().active_runs == 0)

        assert runtime.get_run(submitted.run_id).status == HubRunStatus.CANCELLED
        assert handler.calls == 0
        assert recorder.requests == []
        assert recorder.model_outputs == []
        assert not any(
            error.get("name") == "agent.runner_failed"
            or "stale" in str(error.get("payload", {})).lower()
            for error in [*recorder.errors, *coordinator_recorder.errors]
        )
    finally:
        gateway.release.set()
        runtime.stop()


def test_later_same_path_input_handoffs_before_stale_tools_or_response(tmp_path) -> None:
    class BlockingFirstGateway(FakeGateway):
        def __init__(self) -> None:
            super().__init__(
                [
                    ChatOutput(
                        items=[
                            ToolCallOutputItem(
                                tool_call=ToolCall(
                                    call_id="provider-stale-tool",
                                    name="test_echo",
                                    arguments={"value": 1},
                                )
                            )
                        ]
                    ),
                    final_output("updated answer"),
                ]
            )
            self.first_started = threading.Event()
            self.release_first = threading.Event()
            self._first = True

        def invoke(self, *args, **kwargs):
            if self._first:
                self._first = False
                self.first_started.set()
                assert self.release_first.wait(timeout=3)
            return super().invoke(*args, **kwargs)

    handler = CountingHandler("echo")
    gateway = BlockingFirstGateway()
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
        registrations=(capability("test.echo", "test_echo", handler),),
    )
    runtime.start()
    try:
        first = runtime.submit_event(
            core_admin_message_event(
                "agent:same-path:first",
                text="first question",
            )
        )
        assert gateway.first_started.wait(timeout=3)
        second = runtime.submit_event(
            core_admin_message_event(
                "agent:same-path:second",
                text="corrected question",
            )
        )
        gateway.release_first.set()

        wait_until(
            lambda: runtime.get_run(first.run_id).status == HubRunStatus.COMPLETED
        )
        assert runtime.get_run(first.run_id).completion_reason == "later_same_path_input"
        wait_until(
            lambda: runtime.get_run(second.run_id).status == HubRunStatus.COMPLETED
        )
        assert handler.calls == 0
        assert len(gateway.requests) == 2
        response = runtime.get_response(timeout=1)
        assert response.run_id == second.run_id
        assert response.items[0].text == "updated answer"

        messages = gateway.requests[1].input.messages
        assert messages is not None
        rendered = "\n".join(
            part.text or ""
            for message in messages
            for part in message.content
        )
        assert rendered.index("first question") < rendered.index(
            "corrected question"
        )
        assert "safe_boundary_checkpoint" in rendered
        assert "test_echo" in rendered
    finally:
        gateway.release_first.set()
        runtime.stop()


def test_direct_interaction_pauses_background_run_then_same_run_resumes(
    tmp_path,
) -> None:
    class BlockingBackgroundGateway(FakeGateway):
        def __init__(self) -> None:
            super().__init__(
                [
                    ChatOutput(
                        items=[
                            ToolCallOutputItem(
                                tool_call=ToolCall(
                                    call_id="uncommitted-background-tool",
                                    name="test_echo",
                                    arguments={"value": 1},
                                )
                            )
                        ]
                    ),
                    final_output("direct reply"),
                    final_output("background complete"),
                ]
            )
            self.background_started = threading.Event()
            self.release_background = threading.Event()
            self._first = True

        def invoke(self, *args, **kwargs):
            if self._first:
                self._first = False
                self.background_started.set()
                assert self.release_background.wait(timeout=3)
            return super().invoke(*args, **kwargs)

    handler = CountingHandler("echo")
    gateway = BlockingBackgroundGateway()
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
        registrations=(capability("test.echo", "test_echo", handler),),
    )
    runtime.start()
    try:
        background = runtime.submit_event(
            core_admin_message_event(
                "agent:background-organizer",
                session_id="organizer-session",
                text="continue the frozen organizer task",
            ).model_copy(update={"reply_target": None})
        )
        assert gateway.background_started.wait(timeout=3)
        direct_event = core_admin_message_event(
            "agent:direct-interaction",
            session_id="direct-session",
            text="please answer this now",
        ).model_copy(update={"direct_user_interaction": True})
        direct = runtime.submit_event(direct_event)
        gateway.release_background.set()

        wait_until(
            lambda: runtime.get_run(direct.run_id).status == HubRunStatus.COMPLETED
        )
        first_response = runtime.get_response(timeout=1)
        assert first_response.run_id == direct.run_id
        assert first_response.items[0].text == "direct reply"

        wait_until(
            lambda: runtime.get_run(background.run_id).status
            == HubRunStatus.COMPLETED
        )
        with pytest.raises(queue.Empty):
            runtime.get_response_nowait()
        assert handler.calls == 0
        assert len(gateway.requests) == 3

        resumed_messages = gateway.requests[2].input.messages
        assert resumed_messages is not None
        rendered = "\n".join(
            part.text or ""
            for message in resumed_messages
            for part in message.content
        )
        assert "后台任务曾为需要回复的直接交流暂时让位" in rendered
        assert "test_echo" in rendered
        for technical_field in (
            "source_run_id",
            "source_event_id",
            "created_at",
            "output_hash",
        ):
            assert technical_field not in rendered
    finally:
        gateway.release_background.set()
        runtime.stop()


def test_same_path_system_completion_waits_without_interrupting_final_response(
    tmp_path,
) -> None:
    from core.beichen_hub.contracts import EventType as HubEventType
    from core.beichen_hub.contracts import SystemEventPayload

    class BlockingFirstGateway(FakeGateway):
        def __init__(self) -> None:
            super().__init__([final_output("origin"), final_output("completion")])
            self.first_started = threading.Event()
            self.release_first = threading.Event()

        def invoke(self, *args, **kwargs):
            if not self.first_started.is_set():
                self.first_started.set()
                assert self.release_first.wait(timeout=3)
            return super().invoke(*args, **kwargs)

    def system_event(key):
        event = core_admin_message_event(key, text=key)
        return event.model_copy(
            update={
                "event_type": HubEventType.SYSTEM_EVENT,
                "payload": SystemEventPayload(
                    event_name=key, content=event.payload.content
                ),
            }
        )

    gateway = BlockingFirstGateway()
    runtime, _, recorder, _, _ = build_runtime(
        tmp_path, [], gateway_override=gateway
    )
    runtime.start()
    try:
        first = runtime.submit_event(system_event("repair:origin"))
        assert gateway.first_started.wait(timeout=3)
        second = runtime.submit_event(system_event("repair:completion"))
        gateway.release_first.set()

        wait_until(
            lambda: runtime.get_run(first.run_id).status == HubRunStatus.COMPLETED
            and runtime.get_run(second.run_id).status == HubRunStatus.COMPLETED
        )
        assert len(gateway.requests) == 2
        responses = [runtime.get_response(timeout=1), runtime.get_response(timeout=1)]
        assert [response.run_id for response in responses] == [first.run_id, second.run_id]
        assert [response.items[0].text for response in responses] == ["origin", "completion"]
        assert recorder.errors == []
    finally:
        gateway.release_first.set()
        runtime.stop()


def test_personality_switch_drains_old_candidate_before_new_model_resumes(
    tmp_path,
) -> None:
    class BlockingSwitchGateway(FakeGateway):
        def __init__(self) -> None:
            super().__init__([final_output("old candidate"), final_output("new answer")])
            self.first_started = threading.Event()
            self.release_first = threading.Event()
            self._first = True

        def invoke(self, *args, **kwargs):
            if self._first:
                self._first = False
                self.first_started.set()
                assert self.release_first.wait(timeout=3)
            return super().invoke(*args, **kwargs)

    gateway = BlockingSwitchGateway()
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
    )
    switch_drained = threading.Event()
    switch_error: list[BaseException] = []

    def begin_switch() -> None:
        try:
            runtime.begin_personality_model_switch()
            switch_drained.set()
        except BaseException as exc:  # pragma: no cover - asserted below
            switch_error.append(exc)
            switch_drained.set()

    runtime.start()
    switch_thread = threading.Thread(target=begin_switch, daemon=True)
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:personality-switch-drain")
        )
        assert gateway.first_started.wait(timeout=3)
        switch_thread.start()
        wait_until(
            lambda: runtime._coordinator is not None
            and runtime._coordinator._personality_switching
        )
        gateway.release_first.set()
        assert switch_drained.wait(timeout=3)
        assert switch_error == []
        assert len(gateway.requests) == 1
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.QUEUED
        with pytest.raises(queue.Empty):
            runtime.get_response(timeout=0.05)

        runtime.finish_personality_model_switch()
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.COMPLETED
        )
        assert len(gateway.requests) == 2
        response = runtime.get_response(timeout=1)
        assert response.items[0].text == "new answer"
    finally:
        gateway.release_first.set()
        runtime.finish_personality_model_switch()
        switch_thread.join(timeout=1)
        runtime.stop()


def test_tool_effect_gate_closes_later_input_race_after_model_check(tmp_path) -> None:
    class SubmitLaterGuard:
        def __init__(self) -> None:
            self.runtime = None
            self.submitted = None

        def evaluate(self, request, definition, context):
            del request, definition, context
            assert self.runtime is not None
            if self.submitted is None:
                self.submitted = self.runtime.submit_event(
                    core_admin_message_event(
                        "agent:effect-gate:later",
                        text="newer instruction",
                    )
                )
            return CapabilityPolicyDecision(
                outcome=CapabilityPolicyOutcome.ALLOW
            )

    handler = CountingHandler("effect-gate")
    guard = SubmitLaterGuard()
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-effect-gate",
                            name="test_effect_gate",
                            arguments={"value": 1},
                        )
                    )
                ]
            ),
            final_output("new instruction handled"),
        ],
        registrations=(
            capability(
                "test.effect_gate",
                "test_effect_gate",
                handler,
                guard=guard,
            ),
        ),
    )
    guard.runtime = runtime
    runtime.start()
    try:
        first = runtime.submit_event(
            core_admin_message_event(
                "agent:effect-gate:first",
                text="old instruction",
            )
        )
        wait_until(lambda: guard.submitted is not None)
        second = guard.submitted
        assert second is not None
        wait_until(
            lambda: runtime.get_run(first.run_id).status == HubRunStatus.COMPLETED
        )
        wait_until(
            lambda: runtime.get_run(second.run_id).status == HubRunStatus.COMPLETED
        )
        assert handler.calls == 0
        assert len(gateway.requests) == 2
        response = runtime.get_response(timeout=1)
        assert response.run_id == second.run_id
        assert response.items[0].text == "new instruction handled"
    finally:
        runtime.stop()


def test_invalid_model_payload_fails_only_its_run_and_releases_lane(tmp_path) -> None:
    class InvalidThenHealthyGateway(FakeGateway):
        def __init__(self) -> None:
            super().__init__([final_output("invalid-seed"), final_output("healthy")])
            self.calls = 0
            self.first_started = threading.Event()
            self.release_first = threading.Event()

        def invoke(self, request, *, run_id, invocation_id, cancellation_check):
            self.calls += 1
            if self.calls == 1:
                self.first_started.set()
                assert self.release_first.wait(timeout=3)
            if self.calls > 1:
                return super().invoke(
                    request,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    cancellation_check=cancellation_check,
                )
            result = super().invoke(
                request,
                run_id=run_id,
                invocation_id=invocation_id,
                cancellation_check=cancellation_check,
            )
            terminal = result.terminal_event.model_copy(
                update={"data": {"items": [{"type": "unknown-provider-item"}]}}
            )
            return result.model_copy(update={"terminal_event": terminal})

    gateway = InvalidThenHealthyGateway()
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
    )
    runtime.start()
    try:
        poisoned = runtime.submit_event(
            core_admin_message_event("agent:invalid-output", session_id="same")
        )
        assert gateway.first_started.wait(timeout=3)
        healthy = runtime.submit_event(
            core_admin_message_event("agent:healthy-after-invalid", session_id="same")
        )
        gateway.release_first.set()

        wait_until(
            lambda: runtime.get_run(healthy.run_id).status == HubRunStatus.COMPLETED
        )

        poison_state = runtime.get_run(poisoned.run_id)
        assert poison_state.status == HubRunStatus.FAILED
        assert poison_state.failure_code == "HUB-LLM-OUTPUT-INVALID"
        assert runtime.get_run(healthy.run_id).status == HubRunStatus.COMPLETED
    finally:
        gateway.release_first.set()
        runtime.stop()


def test_frozen_combined_history_inside_input_slack_is_not_compacted(tmp_path) -> None:
    fixed = [ChatMessage(role="system", content=[ContentPart(type="text", text="fixed")])]
    continuation = [
        ChatMessage(role="user", content=[ContentPart(type="text", text="c" * 512_000)])
    ]
    # Pick a real JSON byte boundary where separately rounded lists cost one more token.
    for padding in range(3):
        prior = [
            ChatMessage(role="user", content=[ContentPart(type="text", text="p" * (251_000 + padding))]),
            ChatMessage(role="assistant", content=[ContentPart(type="text", text="recent prior")]),
        ]
        combined = [*prior, *continuation]
        if estimate_messages_tokens(prior) + estimate_messages_tokens(continuation) > estimate_messages_tokens(combined):
            break
    assert estimate_messages_tokens(prior) + estimate_messages_tokens(continuation) == estimate_messages_tokens(combined) + 1
    assert 254_000 < estimate_request_tokens([*fixed, *combined], ()) <= 256_000
    config = AgentConfig(max_transcript_bytes=transcript_size_bytes(combined))
    budget = budget_request_context(
        fixed_messages=fixed,
        transcript=combined,
        tools=(),
        max_context_tokens=config.max_context_tokens,
        reserved_output_tokens=config.reserved_output_tokens,
        max_transcript_bytes=config.max_transcript_bytes,
        target_ratio=config.compaction_target_ratio,
    )
    assert budget.fits
    _, _, recorder, runner, _ = build_runtime(tmp_path, [], agent_config=config)
    event = core_admin_message_event("agent:combined-history-rounding")
    lease = runner.session_repository.acquire(
        run_id=new_run_id(), root_event_id=event.event_id, generation=1
    )
    try:
        session = runner._save(  # noqa: SLF001
            lease, lease.session.model_copy(update={"prior_history": prior, "transcript": continuation})
        )
        retained = runner._apply_frozen_history_compaction(  # noqa: SLF001
            lease, session, context_token_budget=budget.transcript_budget_tokens
        )
        assert retained.prior_history == prior
        assert retained.transcript == continuation
        assert retained.estimated_transcript_tokens == estimate_messages_tokens(combined)
        assert retained.compaction_count == 0
        assert not recorder.process_events
    finally:
        runner.session_repository.release(lease)


@pytest.mark.parametrize("case", ["owner-default", "a04-output", "a04-active"])
def test_ordinary_first_model_respects_the_owner_policy(tmp_path, case) -> None:
    d = BudgetDimension
    stock = case == "owner-default"
    limits = {} if stock else {d.MODEL_OUTPUT_TOKENS: 16_384, d.ACTIVE_MILLISECONDS: 180_000}
    output_estimate = 2_048 if case == "a04-active" else 250_000
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")),
        responsibility_config=ResponsibilityConfig(
            initial_model_output_tokens=output_estimate,
            renewal_model_output_tokens=output_estimate,
            default_hard_limits=limits,
        ),
    )
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [final_output("OK")],
        agent_config=AgentConfig() if stock else AgentConfig(max_active_seconds=180),
        budget_controller=RunBudgetController(state.responsibilities),
        run_repository=state.run_repository,
    )
    state.start()
    runtime.start()
    try:
        run = runtime.submit_event(core_admin_message_event(f"agent:ordinary:{case}"))
        expected = HubRunStatus.COMPLETED if stock else HubRunStatus.TIMED_OUT
        wait_until(lambda: runtime.get_run(run.run_id).status == expected)
        response = runtime.get_response(timeout=1)
        account = state.responsibilities.get_standalone_run_budget(run.run_id)
        assert account is not None and account.hard_limits == limits
        reservations, _ = state.responsibilities.list_budget_reservations(account.account_id)
        if stock:
            assert len(gateway.requests) == 1 and response.items[0].text == "OK"
            assert len(reservations) == 1 and account.consumed[d.MODEL_INVOCATIONS] == 1
            return
        assert response.items[0].code == "HUB-AGENT-MODEL-BUDGET-EXCEEDED"
        assert not gateway.requests and not reservations and not account.consumed
        renewals, _ = state.responsibilities.list_budget_renewals(account.account_id)
        assert len(renewals) == 1
        proposed = renewals[0].request.requested
        assert proposed[d.MODEL_OUTPUT_TOKENS] == output_estimate
        assert proposed[d.ACTIVE_MILLISECONDS] == 305_000
    finally:
        runtime.stop()
        state.stop()


@pytest.mark.parametrize("partial", [False, True], ids=["full-renewal", "a04-partial"])
def test_runner_settles_actual_output_and_renews_before_the_next_model_turn(tmp_path, partial) -> None:
    d = BudgetDimension
    outputs = [475, 2_619, 2_048, 100] if partial else [4_000, 4_000, 5_000, 100]

    class RecordingController(RunBudgetController):
        def __init__(self, service):
            super().__init__(service)
            self.model_reserves = []
            self.model_settlements = []

        def reserve_model_invocation(self, *args, **kwargs):
            result = super().reserve_model_invocation(*args, **kwargs)
            self.model_reserves.append(result)
            return result

        def settle(self, reservation, *, actual):
            result = super().settle(reservation, actual=actual)
            if BudgetDimension.MODEL_INVOCATIONS in reservation.requested:
                self.model_settlements.append(result.account)
            return result

    class MeteredGateway(FakeGateway):
        def invoke(self, request, **kwargs):
            result = super().invoke(request, **kwargs)
            terminal = result.terminal_event.model_copy(update={
                "usage": UsageInfo(output_tokens=outputs[len(self.requests) - 1])
            })
            return result.model_copy(update={"terminal_event": terminal})

    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")),
        responsibility_config=ResponsibilityConfig(
            initial_model_output_tokens=2_048 if partial else 3_000,
            renewal_model_output_tokens=2_048 if partial else 5_000,
            default_hard_limits={
                d.MODEL_INVOCATIONS: 8, d.MODEL_INPUT_TOKENS: 400_000, d.MODEL_OUTPUT_TOKENS: 16_384,
                d.ACTIVE_MILLISECONDS: 485_000, d.TOOL_CALLS: 16,
            } if partial else {},
        ),
    )
    controller = RecordingController(state.responsibilities)
    handler = CountingHandler("continue")
    gateway = MeteredGateway([
        *[
            ChatOutput(items=[ToolCallOutputItem(
                tool_call=ToolCall(
                    call_id=f"output-budget-call-{index}", name="test_counter", arguments={"value": index}
                )
            )])
            for index in range(3)
        ],
        final_output("complete"),
    ])
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        registrations=(capability("test.counter", "test_counter", handler),),
        gateway_override=gateway,
        budget_controller=controller,
        run_repository=state.run_repository,
    )
    state.start()
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:output-renewal"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status in {
            HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT
        })
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        assert handler.calls == 3
        assert len(gateway.requests) == 4
        assert all(request.parameters.max_tokens == 32_000 for request in gateway.requests)
        assert all(outcome.reserved for outcome in controller.model_reserves)
        assert [
            outcome.segment.account.granted[d.MODEL_OUTPUT_TOKENS]
            for outcome in controller.model_reserves
        ] == ([2_048, 4_096, 6_144, 8_192] if partial else [8_000, 13_000, 13_000, 18_000])
        assert [
            account.consumed[d.MODEL_OUTPUT_TOKENS] for account in controller.model_settlements
        ] == [sum(outputs[:index]) for index in range(1, 5)]
        assert all(not account.overrun for account in controller.model_settlements)
        assert [
            item.renewal_decision.outcome if item.renewal_decision is not None else None
            for item in controller.model_reserves
        ] == ([None] + [BudgetRenewalOutcome.PARTIALLY_APPROVED] * 3 if partial else [
            BudgetRenewalOutcome.APPROVED, BudgetRenewalOutcome.APPROVED, None, BudgetRenewalOutcome.APPROVED,
        ])
        if partial:
            second = controller.model_reserves[1].reservation
            assert second is not None
            ledger, _ = state.responsibilities.list_budget_ledger(second.account_id, limit=100)
            assert any(row.reservation_id == second.reservation_id and row.entry_kind == "overrun"
                       and row.dimension == d.MODEL_OUTPUT_TOKENS and row.amount == 571 for row in ledger)
    finally:
        runtime.stop()
        state.stop()


@pytest.mark.parametrize(("input_slack", "cap"), [(2_000, 32_000), (4_000, 16_000)])
def test_input_slack_does_not_limit_model_output(tmp_path, input_slack, cap) -> None:
    text = "complete response " * 800
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [final_output(text)],
        agent_config=AgentConfig(reserved_output_tokens=input_slack, max_model_output_tokens=cap),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:uncapped-output"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED)
        assert gateway.requests[0].parameters.max_tokens == cap
        response = runtime.get_response(timeout=1)
        assert response.items[0].text == text
    finally:
        runtime.stop()


@pytest.mark.parametrize(("variant", "wire_field", "model_limit", "expected"), [
    ("responses", "max_output_tokens", 4_000, 4_000),
    ("openai_chat_completions", "max_completion_tokens", 20_000, 16_000),
])
def test_admitted_output_limit_reaches_the_native_provider_payload(
    tmp_path, variant, wire_field, model_limit, expected,
) -> None:
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path, [final_output()], agent_config=AgentConfig(max_model_output_tokens=16_000),
    )
    model = ModelSpec(
        model_id="test_model", provider_model="fixture-model", operations={Operation.CHAT},
        default_parameters={wire_field: model_limit},
    )
    channel = ChannelConfig(
        channel_id="test_channel", provider_id="openai", adapter="openai",
        base_url="https://fixture.invalid/v1", auth_kind="bearer",
        models=[model], options={"api_variant": variant},
    )
    admitted = RunModelSnapshot(
        {"channel_id": channel.channel_id, "model_id": model.model_id}, None, None,
        chat_output_limit=agent_route_output_limit(channel, model),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:admitted-output-limit"), _admitted_model_snapshot=admitted,
        )
        wait_until(lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED)
        request = gateway.requests[0]
        core_config = RuntimeConfig()
        adapter = OpenAIAdapter(channel, core_config, ArtifactManager(core_config.media, base_dir=tmp_path))
        try:
            payload = (adapter._responses_payload(request) if variant == "responses"
                       else adapter._chat_completions_payload(request, stream=False))
            assert payload[wire_field] == expected
            assert "max_tokens" not in payload
        finally:
            adapter.close()
    finally:
        runtime.stop()


def test_truncated_model_output_is_never_recorded_or_published(tmp_path) -> None:
    runtime, gateway, recorder, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[TextOutputItem(text="partial response")],
                finish_reason="length",
            )
        ],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:truncated-output")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.FAILED
        )

        state = runtime.get_run(submitted.run_id)
        assert state.failure_code == HUB_AGENT_PROTOCOL_INVALID
        assert gateway.requests[0].parameters.max_tokens == 32_000
        assert recorder.model_outputs == []
        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        assert all(
            getattr(item, "text", None) != "partial response"
            for response in responses
            for item in response.items
        )
    finally:
        runtime.stop()


def test_agent_runner_never_switches_personality_model_after_primary_failure(
    tmp_path,
) -> None:
    class FailFirstGateway(FakeGateway):
        def invoke(self, request, *, run_id, invocation_id, cancellation_check):
            if not self.requests:
                self.requests.append(request)
                now = datetime.now(timezone.utc)
                event = LLMEvent(
                    event_type=EventType.TASK_FAILED,
                    task_id="task-primary-failed",
                    request_id=request.request_id,
                    trace_id=run_id,
                    route=request.route,
                    operation=Operation.CHAT,
                    sequence=1,
                    attempt=1,
                    error=ErrorInfo(
                        code="REMOTE-FAILED",
                        module="REMOTE",
                        message="primary failed",
                    ),
                    timing=TimingInfo(
                        submitted_at=now,
                        started_at=now,
                        completed_at=now,
                    ),
                )
                return LLMInvocationResult(
                    run_id=run_id,
                    invocation_id=invocation_id,
                    llm_task_id=event.task_id,
                    request_id=event.request_id,
                    outcome=LLMInvocationOutcome.FAILED,
                    terminal_event=event,
                    events=[event],
                )
            return super().invoke(
                request,
                run_id=run_id,
                invocation_id=invocation_id,
                cancellation_check=cancellation_check,
            )

    gateway = FailFirstGateway([final_output("must not be used")])
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
        fallback_route_provider=lambda: {
            "enabled": True,
            "channel_id": "remote_fallback",
            "model_id": "fallback_model",
        },
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:fallback"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.FAILED)
        response = runtime.get_response(timeout=1)
        assert response.items[0].code == HUB_AGENT_MODEL_FAILED
        assert [request.route.channel_id for request in gateway.requests] == [
            "test-channel"
        ]
    finally:
        runtime.stop()


def test_agent_runner_uses_internal_primary_route_not_inbound_route(tmp_path) -> None:
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [final_output("internal route")],
        primary_route_provider=lambda: {
            "enabled": True,
            "channel_id": "beichen-primary",
            "model_id": "beichen-model",
        },
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:internal-primary-route")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        assert [request.route.channel_id for request in gateway.requests] == [
            "beichen-primary"
        ]
        assert [request.route.model_id for request in gateway.requests] == [
            "beichen-model"
        ]
    finally:
        runtime.stop()


def test_agent_runner_does_not_start_fallback_after_primary_budget_timeout(
    tmp_path,
) -> None:
    class TimedOutGateway(FakeGateway):
        def invoke(self, request, *, run_id, invocation_id, cancellation_check):
            del run_id, invocation_id
            assert not cancellation_check()
            self.requests.append(request)
            raise HubRuntimeError(
                HUB_LLM_INVOCATION_TIMEOUT,
                "primary invocation exhausted its budget",
                retryable=True,
            )

    gateway = TimedOutGateway([])
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
        fallback_route_provider=lambda: {
            "enabled": True,
            "channel_id": "remote_fallback",
            "model_id": "fallback_model",
        },
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:timeout"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.TIMED_OUT
        )
        wait_until(
            lambda: runtime.health().active_runs == 0
            and runtime.health().queued_runs == 0
        )

        assert [request.route.channel_id for request in gateway.requests] == [
            "test-channel"
        ]
        response = runtime.get_response(timeout=1)
        assert response.items[0].code == HUB_LLM_INVOCATION_TIMEOUT
        assert "已经保存这次运行的断点" in response.items[0].message
    finally:
        runtime.stop()


def test_agent_runner_projects_terminal_artifacts_to_final_response(tmp_path) -> None:
    artifact_path = tmp_path / "answer.txt"
    artifact_path.write_text("generated", encoding="utf-8")
    artifact = MediaAsset(
        asset_id="artifact-answer",
        media_type="file",
        filename="answer.txt",
        sources=[
            MediaSource(
                kind=MediaSourceType.LOCAL_PATH,
                value=str(artifact_path),
                mime_type="text/plain",
                temporary=True,
            )
        ],
    )
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [final_output("ready")],
        artifact_batches=[[artifact]],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:artifact"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        response = runtime.get_response(timeout=1)
        assert [item.kind for item in response.items] == ["text", "attachment"]
        assert response.items[1].attachment.filename == "answer.txt"
        assert response.items[1].attachment.locators[0].value == str(artifact_path)
        assert runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
    finally:
        runtime.stop()


def test_agent_runner_delivers_tool_generated_attachment_to_requesting_channel(
    tmp_path,
) -> None:
    artifact_path = tmp_path / "tool-generated.png"
    artifact_path.write_bytes(b"png")
    handler = AttachmentHandler(artifact_path)
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-image",
                            name="test_image",
                            arguments={"value": 1},
                        )
                    )
                ]
            ),
            final_output("image ready"),
        ],
        registrations=(capability("test.image", "test_image", handler),),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:tool-artifact")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )

        attachment_response = runtime.get_response(timeout=1)
        final_response = runtime.get_response(timeout=1)
        assert [item.kind for item in attachment_response.items] == ["attachment"]
        assert attachment_response.items[0].attachment.filename == artifact_path.name
        assert [item.kind for item in final_response.items] == ["text"]
        assert final_response.items[0].text == "image ready"
        tool_message = gateway.requests[1].input.messages[-1]
        assert tool_message.role == "tool"
        assert str(artifact_path) not in tool_message.content[0].text
        assert json.loads(tool_message.content[0].text)["attachments"][0][
            "available_to_requesting_channel"
        ] is True
    finally:
        runtime.stop()


def test_agent_runner_promotes_page_capture_pixels_once_into_next_model_input(
    tmp_path,
) -> None:
    artifact_path = tmp_path / "current-page.png"
    artifact_path.write_bytes(b"\x89PNG\r\n\x1a\nreal-current-page-pixels")
    digest = hashlib.sha256(artifact_path.read_bytes()).hexdigest()
    now_unix_ms = 1_000_000
    for marker, capability_id, expected_subject in (
        (
            "yichen_page_capture",
            "yichen.agent_control.page_capture",
            "current-page",
        ),
        (
            "yichen_vision_capture",
            "yichen.vision_control.capture",
            None,
        ),
    ):
        attachment = AttachmentReference(
            attachment_id=f"att_{digest[:32]}",
            media_type=AttachmentMediaType.IMAGE,
            filename="current-page.png",
            mime_type="image/png",
            size_bytes=artifact_path.stat().st_size,
            locators=[
                AttachmentLocator(
                    kind=AttachmentLocatorKind.LOCAL_PATH,
                    value=str(artifact_path),
                    temporary=True,
                )
            ],
            metadata={
                marker: True,
                "artifact_ref": f"page-capture-{digest[:16]}-{'a' * 32}",
                "captured_view_id": (
                    "main-test" if marker == "yichen_page_capture" else "vision-test"
                ),
                "owner_person_id": "owner-1",
                "workspace_id": "workspace-1",
                "captured_at_unix_ms": now_unix_ms - 1,
                "expires_at_unix_ms": now_unix_ms + 1,
                "content_digest": digest,
                "generation": 7,
            },
        )
        result = SimpleNamespace(
            status=SimpleNamespace(value="succeeded"),
            capability_id="beichen.yichen.invoke_tool",
            capture_tool_id=capability_id,
            output={
                "tool_id": capability_id,
                "status": "succeeded",
                "output": {
                    "artifact": {
                        key: value
                        for key, value in attachment.metadata.items()
                        if key not in {marker, "owner_person_id", "workspace_id"}
                    }
                    | {"mime_type": "image/png", "size_bytes": attachment.size_bytes},
                },
            },
            response_attachments=[attachment],
        )
        messages = page_capture_model_messages(
            [result],
            expected_owner_id="owner-1",
            expected_workspace_id="workspace-1",
            expected_generation=7,
            now_unix_ms=now_unix_ms,
        )
        if expected_subject is None:
            assert not messages
            continue
        assert len(messages) == 1
        capture_message = messages[0]
        assert capture_message.role == "user"
        assert expected_subject in capture_message.content[0].text
        assert [part.type for part in capture_message.content] == ["text", "image"]
        image = capture_message.content[1].media
        assert image is not None
        assert image.sources[0].kind == MediaSourceType.LOCAL_PATH
        assert image.sources[0].value == str(artifact_path)
        assert image.sources[0].temporary is True
        assert image.metadata == {"beichen_one_time_page_capture": True}
        assert consume_page_capture_model_messages(messages) == []
        result.capability_id = "test.unrelated_capture_like_tool"
        assert page_capture_model_messages(
            [result],
            expected_owner_id="owner-1",
            expected_workspace_id="workspace-1",
            expected_generation=7,
            now_unix_ms=now_unix_ms,
        ) == []


def test_capture_scope_uses_trusted_desktop_worker_generation() -> None:
    assert runner_module._trusted_desktop_capture_scope(
        {
            "owner_id": "owner-1",
            "principal_id": "owner-1",
            "workspace_id": "workspace-1",
            "desktop_session_id": "session-1",
            "desktop_worker_generation": 41,
        }
    ) == ("owner-1", "workspace-1", 41)
    assert runner_module._trusted_desktop_capture_scope(
        {
            "owner_id": "owner-1",
            "principal_id": "owner-1",
            "workspace_id": "workspace-1",
            "desktop_session_id": "session-1",
            "generation": 41,
        }
    ) is None


@pytest.mark.parametrize(
    ("metadata_update", "expected_owner_id", "expected_generation"),
    [
        ({"expires_at_unix_ms": 999}, "owner-1", 7),
        ({"content_digest": "0" * 64}, "owner-1", 7),
        ({"owner_person_id": "owner-2"}, "owner-1", 7),
        ({"workspace_id": "workspace-2"}, "owner-1", 7),
        ({"generation": 8}, "owner-1", 7),
    ],
)
def test_page_capture_model_materialization_rejects_invalid_proof(
    tmp_path,
    metadata_update,
    expected_owner_id,
    expected_generation,
) -> None:
    artifact_path = tmp_path / "current-page.png"
    artifact_path.write_bytes(b"\x89PNG\r\n\x1a\ncurrent-page")
    digest = hashlib.sha256(artifact_path.read_bytes()).hexdigest()
    metadata = {
        "yichen_page_capture": True,
        "artifact_ref": f"page-capture-{digest[:16]}-{'a' * 32}",
        "captured_view_id": "main-test",
        "owner_person_id": "owner-1",
        "workspace_id": "workspace-1",
        "captured_at_unix_ms": 999,
        "expires_at_unix_ms": 1_001,
        "content_digest": digest,
        "generation": 7,
    }
    metadata.update(metadata_update)
    attachment = AttachmentReference(
        attachment_id=f"att_{digest[:32]}",
        media_type=AttachmentMediaType.IMAGE,
        filename="current-page.png",
        mime_type="image/png",
        size_bytes=artifact_path.stat().st_size,
        locators=[
            AttachmentLocator(
                kind=AttachmentLocatorKind.LOCAL_PATH,
                value=str(artifact_path),
                temporary=True,
            )
        ],
        metadata=metadata,
    )
    result = SimpleNamespace(
        status=SimpleNamespace(value="succeeded"),
        capability_id="beichen.yichen.invoke_tool",
        capture_tool_id="yichen.agent_control.page_capture",
        output={
            "tool_id": "yichen.agent_control.page_capture",
            "status": "succeeded",
            "output": {
                "artifact": {
                    key: value
                    for key, value in metadata.items()
                    if key not in {"yichen_page_capture", "owner_person_id", "workspace_id"}
                }
                | {"mime_type": "image/png", "size_bytes": attachment.size_bytes},
            },
        },
        response_attachments=[attachment],
    )
    assert page_capture_model_messages(
        [result],
        expected_owner_id=expected_owner_id,
        expected_workspace_id="workspace-1",
        expected_generation=expected_generation,
        now_unix_ms=1_000,
    ) == []


def test_agent_runner_delivers_artifacts_before_model_interaction(
    tmp_path,
    monkeypatch,
) -> None:
    artifact_path = tmp_path / "interaction.txt"
    artifact_path.write_text("generated before input", encoding="utf-8")
    artifact = MediaAsset(
        asset_id="artifact-interaction",
        media_type="file",
        filename="interaction.txt",
        sources=[
            MediaSource(
                kind=MediaSourceType.LOCAL_PATH,
                value=str(artifact_path),
                mime_type="text/plain",
                temporary=True,
            )
        ],
    )

    def wait_adapter(invocation) -> ModelOutput:
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[InputRequestItem(prompt="Review the generated file")],
            next_action=ModelNextAction.WAIT_FOR_INPUT,
        )

    monkeypatch.setattr(runner_module, "adapt_chat_invocation", wait_adapter)
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [final_output("reserved")],
        artifact_batches=[[artifact]],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:interaction-artifact")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.WAITING_FOR_INPUT
        )
        artifact_response = runtime.get_response(timeout=1)
        interaction_response = runtime.get_response(timeout=1)
        assert [item.kind for item in artifact_response.items] == ["attachment"]
        assert artifact_response.items[0].attachment.filename == "interaction.txt"
        assert [item.kind for item in interaction_response.items] == ["input_request"]
        assert interaction_response.items[0].expires_at is not None
        assert (
            runtime.get_run(submitted.run_id).pending_interaction.expires_at
            == interaction_response.items[0].expires_at
        )
    finally:
        runtime.stop()


def test_model_wait_fails_closed_without_typed_response_producer(
    tmp_path,
    monkeypatch,
) -> None:
    def wait_adapter(invocation) -> ModelOutput:
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[InputRequestItem(prompt="Review the generated file")],
            next_action=ModelNextAction.WAIT_FOR_INPUT,
        )

    monkeypatch.setattr(runner_module, "adapt_chat_invocation", wait_adapter)
    runtime, gateway, _, runner, _ = build_runtime(
        tmp_path,
        [final_output("unused")],
        interaction_response_supported=None,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:unsupported-model-wait")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.FAILED
        )
        state = runtime.get_run(submitted.run_id)
        assert state.failure_code == HUB_AGENT_PROTOCOL_INVALID
        with pytest.raises(HubRuntimeError):
            runner.session_repository.get(submitted.run_id)
        assert sum(
            request.trace_id == submitted.run_id for request in gateway.requests
        ) == 1
        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        assert all(
            item.kind not in {"input_request", "confirmation_request"}
            for response in responses
            for item in response.items
        )
    finally:
        runtime.stop()


def test_agent_runner_closes_tool_loop_with_provider_tool_message(
    tmp_path,
) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, recorder, runner, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-echo",
                            name="test_echo",
                            arguments={"value": 7},
                        )
                    )
                ]
            ),
            final_output("finished"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:loop"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        response = runtime.get_response(timeout=1)
        assert response.items[0].kind == "text"
        assert response.items[0].text == "finished"
        assert echo.calls == 1

        messages = gateway.requests[1].input.messages
        assert messages is not None
        assert [message.role for message in messages] == [
            "system",
            "user",
            "assistant",
            "tool",
        ]
        assert messages[-1].tool_call_id == "provider-echo"
        tool_payload = json.loads(messages[-1].content[0].text)
        assert tool_payload == {
            "output": {"label": "echo", "value": 7},
            "status": "succeeded",
        }
        rendered_tool_result = messages[-1].content[0].text
        for technical_field in (
            "execution_id",
            "source_run_id",
            "source_invocation_id",
            "provider_call_id",
            "tool_call_id",
            "sha256",
            "reference",
        ):
            assert technical_field not in rendered_tool_result
        execution_result = recorder.results[0][0]
        projection = runner._capability_executor.project_execution_evidence(
            execution_result.execution_id,
            ToolEvidenceTier.T1,
        )
        assert projection.tier == ToolEvidenceTier.T1
        snapshot = gateway.requests[1].metadata["beichen_catalog_hash"]
        assert snapshot
    finally:
        runtime.stop()


def test_multiple_tool_only_rounds_do_not_synthesize_intermediate_replies(tmp_path) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(
                call_id=f"optional-progress-{index}",
                name="test_echo",
                arguments={"value": index},
            ))])
            for index in range(3)
        ] + [final_output("finished")],
        registrations=(capability("test.echo", "test_echo", echo),),
        agent_config=AgentConfig(max_active_seconds=30, tool_progress_notice_threshold=1),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:optional-progress"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED)
        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        public_text = [item.text for response in responses for item in response.items
                       if item.kind == "text"]
        assert public_text == ["finished"]
        assert echo.calls == 3
        assert len(gateway.requests) == 4
    finally:
        runtime.stop()


def test_runner_binds_current_invocation_grant_and_admission(tmp_path) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, recorder, runner, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-d3-echo",
                            name="test_echo",
                            arguments={"value": 9},
                        )
                    )
                ]
            ),
            final_output("finished"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
    )

    class OnDemandDisclosureRepository:
        def __init__(self) -> None:
            self.lookups: list[tuple[str, str]] = []
            self.revoked: list[str] = []

        def lookup_invocation_grant(self, *, invocation_id, llm_name):
            self.lookups.append((invocation_id, llm_name))
            snapshot = runner._prompt_manager.snapshot_repository.get_for_invocation(
                invocation_id
            )
            assert snapshot is not None
            definition = next(
                item
                for item in snapshot.capability_catalog.capabilities
                if item.llm_name == llm_name
            )
            assert snapshot.model_binding is not None
            thread = snapshot.logical_work_thread
            return CapabilityInvocationGrant(
                grant_id=f"capd3_{invocation_id.removeprefix('inv_')}",
                definition_receipt_id=(
                    f"capd2_{invocation_id.removeprefix('inv_')}"
                ),
                capability_id=definition.capability_id,
                llm_name=llm_name,
                definition_hash=definition.definition_hash,
                catalog_generation=snapshot.capability_catalog.generation,
                catalog_hash=snapshot.capability_catalog.catalog_hash,
                work_mode_id=snapshot.work_mode_id,
                control_mode=snapshot.control_mode,
                run_id=snapshot.run_id,
                invocation_id=invocation_id,
                logical_work_thread_id=(
                    thread.thread_id if thread is not None else None
                ),
                logical_work_thread_generation=(
                    thread.generation if thread is not None else None
                ),
                provider_id=snapshot.model_binding.channel_id,
                model_id=snapshot.model_binding.model_id,
                model_generation=1,
                configuration_revision=(
                    snapshot.model_binding.configuration_revision or 0
                ),
                issued_at=snapshot.frozen_at,
                expires_at=snapshot.frozen_at + timedelta(hours=1),
            )

        def revoke_invocation(self, invocation_id: str) -> int:
            self.revoked.append(invocation_id)
            return 0

    disclosures = OnDemandDisclosureRepository()
    runner._disclosure_repository = disclosures
    runner._allow_legacy_model_without_invocation_grant = False
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:d3-runner-binding")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.COMPLETED
        )
        assert echo.calls == 1
        assert len(disclosures.lookups) == 1
        source = recorder.results[0][0]
        projection = runner._capability_executor.project_execution_evidence(
            source.execution_id,
            ToolEvidenceTier.T0,
        )
        assert projection.content["invocation_grant"]["invocation_id"] == (
            disclosures.lookups[0][0]
        )
        assert disclosures.lookups[0][0] in disclosures.revoked
    finally:
        runtime.stop()


def test_provider_delivery_receipt_failure_fails_closed(
    tmp_path,
    monkeypatch,
) -> None:
    runtime, _, _, runner, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-navigation",
                            name="beichen_list_capabilities",
                            arguments={},
                        )
                    )
                ]
            ),
            final_output("must not publish"),
        ],
    )

    def fail_delivery(_receipt) -> None:
        raise OSError("delivery store unavailable")

    monkeypatch.setattr(
        runner._capability_executor,
        "mark_provider_delivery",
        fail_delivery,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:delivery-fail-closed")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            in {HubRunStatus.COMPLETED, HubRunStatus.FAILED}
        )
        state = runtime.get_run(submitted.run_id)
        assert state.status == HubRunStatus.FAILED
        assert state.failure_code == HUB_AGENT_PROTOCOL_INVALID
    finally:
        runtime.stop()


def test_successful_async_dispatch_completes_without_a_second_model_call(
    tmp_path,
) -> None:
    dispatch = TerminalResponseHandler("dispatch")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-dispatch",
                            name="test_dispatch",
                            arguments={"value": 7},
                        )
                    )
                ]
            )
        ],
        registrations=(capability("test.dispatch", "test_dispatch", dispatch),),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:dispatch"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            in {
                HubRunStatus.COMPLETED,
                HubRunStatus.FAILED,
                HubRunStatus.CANCELLED,
                HubRunStatus.TIMED_OUT,
            }
        )
        state = runtime.get_run(submitted.run_id)
        assert state.status == HubRunStatus.COMPLETED, state

        response = runtime.get_response(timeout=1)
        assert response.items[0].kind == "text"
        assert response.items[0].text == "accepted"
        assert dispatch.calls == 1
        assert len(gateway.requests) == 1
    finally:
        runtime.stop()


def test_async_dispatch_ack_does_not_hide_a_failed_sibling_tool(
    tmp_path,
) -> None:
    dispatch = TerminalResponseHandler("dispatch")
    sibling = CountingHandler("sibling")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-dispatch-mixed",
                            name="test_dispatch",
                            arguments={"value": 7},
                        )
                    ),
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-sibling-invalid",
                            name="test_sibling",
                            arguments={"value": "not-an-integer"},
                        )
                    ),
                ]
            ),
            final_output("checked sibling failure"),
        ],
        registrations=(
            capability("test.dispatch", "test_dispatch", dispatch),
            capability("test.sibling", "test_sibling", sibling),
        ),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:dispatch-mixed")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        response = runtime.get_response(timeout=1)
        assert response.items[0].text == "checked sibling failure"
        assert dispatch.calls == 1
        assert sibling.calls == 0
        assert len(gateway.requests) == 2
    finally:
        runtime.stop()


def test_failed_tool_result_prompts_beichen_to_check_and_continue(
    tmp_path,
) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-invalid-echo",
                            name="test_echo",
                            arguments={"value": "not-an-integer"},
                        )
                    )
                ]
            ),
            final_output("checked and continued"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:self-correct"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        assert runtime.get_response(timeout=1).items[0].text == (
            "checked and continued"
        )
        assert echo.calls == 0

        messages = gateway.requests[1].input.messages
        assert messages is not None
        assert [message.role for message in messages] == [
            "system",
            "user",
            "assistant",
            "tool",
            "user",
        ]
        tool_text = messages[-2].content[0].text or ""
        correction_text = messages[-1].content[0].text or ""
        assert json.loads(tool_text)["status"] == "failed"
        assert json.loads(tool_text)["error"] == "Capability arguments were invalid at value."
        assert correction_text == (
            "刚才发生了错误，注意检查后继续。"
            "如果反复出现错误，注意更换方式纠错或汇报问题。"
        )
    finally:
        runtime.stop()


@pytest.mark.parametrize("corrected", [True, False], ids=["corrected", "rejected-again"])
def test_stop_schema_rejection_allows_correction_within_failure_limit(
    tmp_path, corrected,
) -> None:
    target = CountingHandler("target")
    sibling = CountingHandler("sibling")

    def call(call_id, name, value):
        return ToolCallOutputItem(
            tool_call=ToolCall(call_id=call_id, name=name, arguments={"value": value})
        )

    outputs = [
        ChatOutput(items=[
            call("invalid", "test_target", "not-an-integer"),
            call("skipped", "test_sibling", 3),
        ]),
        ChatOutput(items=[
            call("correction", "test_target", 7 if corrected else "still-invalid"),
        ]),
    ]
    if corrected:
        outputs.append(final_output("corrected"))
    runtime, gateway, recorder, _, _ = build_runtime(
        tmp_path,
        outputs,
        registrations=(
            capability(
                "test.target", "test_target", target,
                failure_policy=CapabilityFailurePolicy.STOP,
            ),
            capability("test.sibling", "test_sibling", sibling),
        ),
        agent_config=AgentConfig(max_consecutive_failed_tool_batches=2),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:stop-schema-rejection"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            in {HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT}
        )
        state = runtime.get_run(submitted.run_id)
        assert len(gateway.requests) == (3 if corrected else 2)
        assert target.calls == (1 if corrected else 0)
        assert sibling.calls == 0
        invalid, skipped, correction = [result for result, _ in recorder.results]
        assert invalid.error_code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert skipped.status == ToolExecutionStatus.SKIPPED
        assert correction.invocation_id != invalid.invocation_id
        assert not any(replayed for _, replayed in recorder.requests)

        messages = gateway.requests[1].input.messages
        assert messages is not None
        failed_payload, skipped_payload = [
            (message.tool_call_id, json.loads(message.content[0].text))
            for message in messages if message.role == "tool"
        ]
        assert failed_payload == ("invalid", {
            "status": "failed",
            "error": "Capability arguments were invalid at value.",
            "output": {"failure": {
                "stage": "arguments",
                "reason": "invalid_arguments",
                "recovery_hint": "Correct the arguments using the actual supplied schema before a new call.",
            }},
        })
        assert skipped_payload[0] == "skipped"
        assert skipped_payload[1]["status"] == "skipped"
        if corrected:
            assert state.status == HubRunStatus.COMPLETED
            assert correction.status == ToolExecutionStatus.SUCCEEDED
            assert runtime.get_response(timeout=1).items[0].text == "corrected"
        else:
            assert state.status == HubRunStatus.TIMED_OUT
            assert runtime.get_response(timeout=1).items[0].code == HUB_AGENT_TOOL_FAILURE_LIMIT
            assert correction.error_code == HUB_CAPABILITY_ARGUMENTS_INVALID
    finally:
        runtime.stop()


def test_review_required_discovers_records_and_retries_through_the_real_runner(tmp_path):
    target = CountingHandler("target")
    reviews = ToolApprovalReviews()
    observed = {}
    def tool_output(call_id, name, arguments):
        return ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(call_id=call_id, name=name, arguments=arguments))])
    class ReviewGateway(FakeGateway):
        def invoke(self, request, **kwargs):
            if len(self.requests) == 2:
                payloads = [json.loads(part.text) for message in request.input.messages if message.role == "tool"
                    for part in message.content if part.text]
                failed = next(payload for payload in payloads if isinstance(payload.get("output"), dict)
                    and payload["output"].get("review_reference"))
                assert failed["status"] == "failed" and failed["output"]["effect_started"] is False
                assert payloads[-1]["status"] == "succeeded" and "review_tool_approval" in json.dumps(payloads[-1])
                assert target.calls == 0
                reference = failed["output"]["review_reference"]
                observed["reference"] = reference
                self.outputs.appendleft(tool_output("provider-register-review", "review_tool_approval", {
                    "review_reference":reference, "necessity":"The exact target is required by the fixture.",
                    "planned_operations":"Execute only the frozen target after approval.",
                    "risks_and_boundaries":"No alternate target, authority claim or reused provider call.",
                    "self_review":"Checked the original target, unchanged arguments and approval boundary."}))
            if len(self.requests) == 3:
                assert target.calls == 0
            return super().invoke(request, **kwargs)
    gateway = ReviewGateway([
        tool_output("provider-needs-review", "test_target", {"value":7}),
        tool_output("provider-discover-review", "beichen_describe_capability", {"name":"review_tool_approval", "target_kind":"tool"}),
        tool_output("provider-retry-reviewed-target", "test_target", {"value":7}),
        final_output("reviewed and completed"),
    ])
    runtime, _, recorder, _, _ = build_runtime(tmp_path, [], gateway_override=gateway,
        registrations=(capability("test.target", "test_target", target, guard=ConfirmGuard()),
            *ToolApprovalReviewProvider(reviews).load()), approval_reviews=reviews,
        automatic_tool_approval=lambda _:True)
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:review-continue"))
        wait_until(lambda:runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED)
        assert runtime.get_response(timeout=1).items[0].text == "reviewed and completed"
        assert target.calls == 1 and len(gateway.requests) == 5
        assert recorder.results[0][0].error_code == REVIEW_REQUIRED
        approvals = [event for event in recorder.process_events if isinstance(event, dict)
            and event.get("event") == "tool.approval.decided"]
        assert len(approvals) == 1 and approvals[0]["review_reference"] == observed["reference"]
        assert approvals[0]["approval_mode"] == "automatic"
        prompt = " ".join(part.text or "" for message in gateway.requests[0].input.messages
            if message.role == "system" for part in message.content)
        assert "收到 review_required 表示原操作尚未执行" in prompt
        assert "自审不是批准；记录成功后才用原参数发起新的原工具调用" in prompt
        assert "不复用上次调用 ID。自动审批也不能跳过自审或绕过拒绝" in prompt
        assert "本地文件先用北辰工程工具" not in prompt  # No filesystem capability in this catalog.
    finally:
        runtime.stop()


def test_request_input_resumes_with_tool_message_then_user_message(
    tmp_path,
) -> None:
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-input",
                            name="beichen_request_input",
                            arguments={"prompt": "Which file?", "options": ["First report", "Second report"]},
                        )
                    )
                ]
            ),
            final_output("received"),
        ],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:input"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.WAITING_FOR_INPUT
        )
        interaction = runtime.get_response(timeout=1).items[0]
        assert interaction.options == ["First report", "Second report"]
        assert runtime.get_run(submitted.run_id).pending_interaction.options == interaction.options
        incorrect_actor = interaction_event(
            "agent:input:incorrect-actor", run_id=submitted.run_id,
            interaction_id=interaction.interaction_id, interaction_kind=InteractionKind.INPUT,
        )
        incorrect_actor = incorrect_actor.model_copy(update={"actor": incorrect_actor.actor.model_copy(
            update={"external_id": "someone-else"})})
        with pytest.raises(HubRuntimeError) as wrong_actor:
            runtime.submit_event(incorrect_actor)
        assert wrong_actor.value.code == "HUB-INTERACTION-MISMATCH"
        runtime.submit_event(
            interaction_event(
                "agent:input:reply",
                run_id=submitted.run_id,
                interaction_id=interaction.interaction_id,
                interaction_kind=InteractionKind.INPUT,
            )
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        runtime.get_response(timeout=1)

        assert len(gateway.requests) == 2
        assert all(
            request.trace_id == submitted.run_id for request in gateway.requests
        )
        messages = gateway.requests[1].input.messages
        assert messages is not None
        assert [message.role for message in messages] == [
            "system",
            "user",
            "assistant",
            "tool",
            "user",
        ]
        tool_text = messages[-2].content[0].text or ""
        user_text = " ".join(part.text or "" for part in messages[-1].content)
        assert messages[-2].tool_call_id == "provider-input"
        assert "additional input" not in tool_text
        assert "additional input" in user_text
    finally:
        runtime.stop()


def test_request_input_preserves_projected_root_across_continuation(tmp_path) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")),
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")),
    )
    information = InformationControlService(state.information_control, journal)
    ask = ToolCall(
        call_id="projected-input",
        name="beichen_request_input",
        arguments={"prompt": "What season?", "options": ["Spring", "Autumn"]},
    )
    navigate = ToolCall(call_id="projected-navigation", name="beichen_list_capabilities", arguments={})
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(items=[ToolCallOutputItem(tool_call=ask)]),
            ChatOutput(items=[ToolCallOutputItem(tool_call=navigate)]),
            final_output("received"),
        ],
        run_repository=state.run_repository,
        session_repository=state.agent_sessions,
        information_control=information,
        runtime_components=(state, journal, information),
    )
    root_text = "校验词云杉67、仅一个标题"
    answer_text = "冬季，副题是初雪"
    root = message_event("agent:projected-input", text=root_text)

    runtime.start()
    try:
        submitted = runtime.submit_event(root)
        wait_until(lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.WAITING_FOR_INPUT)
        interaction = runtime.get_response(timeout=1).items[0]
        assert interaction.options == ask.arguments["options"]
        assert len(gateway.requests) == 1
        reply = interaction_event(
            "agent:projected-input:reply",
            run_id=submitted.run_id,
            interaction_id=interaction.interaction_id,
            interaction_kind=InteractionKind.INPUT,
        )
        reply = reply.model_copy(update={
            "payload": reply.payload.model_copy(update={"content": [TextContentPart(text=answer_text)]}),
        })
        assert runtime.submit_event(reply).run_id == submitted.run_id
        wait_until(lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED)
        assert runtime.get_response(timeout=1).items[0].text == "received"

        assert len(gateway.requests) == 3
        assert all(request.trace_id == submitted.run_id for request in gateway.requests)
        for index, request in enumerate(gateway.requests):
            assert request.input.messages is not None
            messages = [message for message in request.input.messages if message.role != "system"]
            expected_user_text = [root_text, answer_text] if index else [root_text]
            assert [
                " ".join(part.text or "" for part in message.content)
                for message in messages if message.role == "user"
            ] == expected_user_text
            assert messages[0].context_source_information_id == root.event_id
            if index:
                assert [message.role for message in messages[:4]] == ["user", "assistant", "tool", "user"]
                assert messages[1].tool_calls == [ask]
                assert messages[2].tool_call_id == ask.call_id
                assert answer_text not in (messages[2].content[0].text or "")
                assert messages[3].context_source_information_id == reply.event_id
            if index == 2:
                assert [message.role for message in messages[4:]] == ["assistant", "tool"]
                assert messages[4].tool_calls == [navigate]
                assert messages[5].tool_call_id == navigate.call_id
                assert json.loads(messages[5].content[0].text)["status"] == ToolExecutionStatus.SUCCEEDED.value
            else:
                assert len(messages) == (4 if index else 1)
    finally:
        runtime.stop()


def test_request_input_survives_same_runtime_stop_start(tmp_path) -> None:
    runtime, gateway, _, runner, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-restart-input",
                            name="beichen_request_input",
                            arguments={"prompt": "Continue after restart?"},
                        )
                    )
                ]
            ),
            final_output("resumed"),
        ],
    )
    runtime.start()
    submitted = runtime.submit_event(core_admin_message_event("agent:restart-input"))
    wait_until(
        lambda: runtime.get_run(submitted.run_id).status
        == HubRunStatus.WAITING_FOR_INPUT
    )
    interaction = runtime.get_response(timeout=1).items[0]

    runtime.stop()
    assert runner.session_repository.get(submitted.run_id).pending is not None

    runtime.start()
    try:
        runtime.submit_event(
            interaction_event(
                "agent:restart-input:reply",
                run_id=submitted.run_id,
                interaction_id=interaction.interaction_id,
                interaction_kind=InteractionKind.INPUT,
            )
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        response = runtime.get_response(timeout=1)
        assert response.items[0].text == "resumed"
        assert len(gateway.requests) == 2
    finally:
        runtime.stop()


def test_request_input_tool_fails_closed_without_typed_response_producer(
    tmp_path,
) -> None:
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-unsupported-input",
                            name="beichen_request_input",
                            arguments={"prompt": "Which file?"},
                        )
                    )
                ]
            )
        ],
        interaction_response_supported=False,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:unsupported-input")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.FAILED
        )
        assert runtime.get_run(submitted.run_id).failure_code == (
            HUB_AGENT_PROTOCOL_INVALID
        )
        assert sum(
            request.trace_id == submitted.run_id for request in gateway.requests
        ) == 1
        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        assert all(
            item.kind != "input_request"
            for response in responses
            for item in response.items
        )
    finally:
        runtime.stop()


def test_cancelling_wait_cleans_session_and_late_response_cannot_resume(
    tmp_path,
) -> None:
    runtime, gateway, _, runner, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-cancelled-input",
                            name="beichen_request_input",
                            arguments={"prompt": "Which file?"},
                        )
                    )
                ]
            )
        ],
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:cancelled-input")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.WAITING_FOR_INPUT
        )
        interaction = runtime.get_response(timeout=1).items[0]

        cancelled = runtime.cancel_run(submitted.run_id, reason="user cancelled")

        assert cancelled.status == HubRunStatus.CANCELLED
        with pytest.raises(HubRuntimeError):
            runner.session_repository.get(submitted.run_id)
        with pytest.raises(HubRuntimeError) as late:
            runtime.submit_event(
                interaction_event(
                    "agent:cancelled-input:late",
                    run_id=submitted.run_id,
                    interaction_id=interaction.interaction_id,
                    interaction_kind=InteractionKind.INPUT,
                )
            )
        assert late.value.code == "HUB-INTERACTION-MISMATCH"
        assert sum(
            request.trace_id == submitted.run_id for request in gateway.requests
        ) == 1
    finally:
        runtime.stop()


def test_confirmation_reuses_success_and_executes_confirmed_tail_once(
    tmp_path,
) -> None:
    first = CountingHandler("first")
    target = CountingHandler("target")
    tail = CountingHandler("tail")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-first",
                            name="test_first",
                            arguments={"value": 1},
                        )
                    ),
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-target",
                            name="test_target",
                            arguments={"value": 2},
                        )
                    ),
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-tail",
                            name="test_tail",
                            arguments={"value": 3},
                        )
                    ),
                ]
            ),
            final_output("confirmed"),
        ],
        registrations=(
            capability("test.first", "test_first", first),
            capability(
                "test.target",
                "test_target",
                target,
                guard=ConfirmGuard(),
            ),
            capability("test.tail", "test_tail", tail),
        ),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:confirm"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.WAITING_FOR_CONFIRMATION
        )
        assert (first.calls, target.calls, tail.calls) == (1, 0, 0)
        interaction = runtime.get_response(timeout=1).items[0]
        runtime.submit_event(
            interaction_event(
                "agent:confirm:accepted",
                run_id=submitted.run_id,
                interaction_id=interaction.interaction_id,
                interaction_kind=InteractionKind.CONFIRMATION,
            )
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        runtime.get_response(timeout=1)
        assert (first.calls, target.calls, tail.calls) == (1, 1, 1)

        messages = gateway.requests[1].input.messages
        assert messages is not None
        assert [message.role for message in messages[-3:]] == [
            "tool",
            "tool",
            "tool",
        ]
        assert [message.tool_call_id for message in messages[-3:]] == [
            "provider-first",
            "provider-target",
            "provider-tail",
        ]
    finally:
        runtime.stop()


def test_confirmation_restores_same_provider_invocation_grant(
    tmp_path,
) -> None:
    target = CountingHandler("target")
    evaluated_invocations: list[str] = []

    class InvocationBoundConfirmGuard:
        def evaluate(self, request, definition, context):
            del definition
            grant = (context.invocation_grants or {}).get(request.llm_name)
            if (
                grant is None
                or grant.invocation_id != request.invocation_id
                or grant.invocation_projection != {"target_value": 7}
                or request.arguments != {"value": 7}
            ):
                raise HubRuntimeError(
                    "beichen.capability_disclosure_stale",
                    "The invocation target is not bound to this provider invocation.",
                )
            evaluated_invocations.append(request.invocation_id)
            return CapabilityPolicyDecision(
                outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
                code="TEST-CONFIRM",
                message="Confirm target.",
                confirmation_subject="target change",
            )

    class HistoricalGrantRepository:
        def __init__(self) -> None:
            self.lookups: list[tuple[str, str]] = []
            self.revoked: list[str] = []

        def lookup_invocation_grant(self, *, invocation_id, llm_name):
            self.lookups.append((invocation_id, llm_name))
            return SimpleNamespace(
                invocation_id=invocation_id,
                invocation_projection={"target_value": 7},
            )

        def revoke_invocation(self, invocation_id: str) -> int:
            self.revoked.append(invocation_id)
            return 1

    runtime, _, _, runner, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-invocation-bound-confirmation",
                            name="test_target",
                            arguments={"value": 7},
                        )
                    )
                ]
            ),
            final_output("confirmed"),
        ],
        registrations=(
            capability(
                "test.target",
                "test_target",
                target,
                guard=InvocationBoundConfirmGuard(),
            ),
        ),
        approval_reviews=PreReviewedApprovals(),
    )
    disclosures = HistoricalGrantRepository()
    runner._disclosure_repository = disclosures
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:invocation-bound-confirmation")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.WAITING_FOR_CONFIRMATION
        )
        interaction = runtime.get_response(timeout=1).items[0]
        runtime.submit_event(
            interaction_event(
                "agent:invocation-bound-confirmation:accepted",
                run_id=submitted.run_id,
                interaction_id=interaction.interaction_id,
                interaction_kind=InteractionKind.CONFIRMATION,
            )
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.COMPLETED
        )
        runtime.get_response(timeout=1)

        assert target.calls == 1
        assert len(evaluated_invocations) == 2
        assert evaluated_invocations[0] == evaluated_invocations[1]
        assert disclosures.lookups == [
            (evaluated_invocations[0], "test_target"),
            (evaluated_invocations[0], "test_target"),
        ]
        assert evaluated_invocations[0] in disclosures.revoked
    finally:
        runtime.stop()


def test_confirmation_fails_closed_and_is_denied_without_typed_producer(
    tmp_path,
) -> None:
    target = CountingHandler("target")
    runtime, gateway, recorder, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-unsupported-confirmation",
                            name="test_target",
                            arguments={"value": 2},
                        )
                    )
                ]
            )
        ],
        registrations=(
            capability(
                "test.target",
                "test_target",
                target,
                guard=ConfirmGuard(),
            ),
        ),
        interaction_response_supported=False,
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(
            core_admin_message_event("agent:unsupported-confirmation")
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.FAILED
        )
        assert runtime.get_run(submitted.run_id).failure_code == (
            HUB_AGENT_PROTOCOL_INVALID
        )
        assert target.calls == 0
        assert sum(
            request.trace_id == submitted.run_id for request in gateway.requests
        ) == 1
        assert any(
            result.status == ToolExecutionStatus.DENIED
            and result.error_code == HUB_AGENT_PROTOCOL_INVALID
            for result, _internal_error in recorder.results
        )
        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        assert all(
            item.kind != "confirmation_request"
            for response in responses
            for item in response.items
        )
    finally:
        runtime.stop()


def test_public_progress_is_preserved_as_text_and_source_link(tmp_path) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    TextOutputItem(text="working"),
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-hidden",
                            name="test_echo",
                            arguments={"value": 1},
                        )
                    ),
                ]
            ),
            final_output("visible"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:progress"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        assert [item.items[0].text for item in responses] == [
            "working",
            "visible",
        ]
        assert responses[0].items[0].kind == "text"
        assistant = next(
            message for message in gateway.requests[1].input.messages
            if message.role == "assistant" and message.tool_calls
        )
        assert assistant.context_source_information_id == responses[0].response_id
    finally:
        runtime.stop()


def test_public_progress_is_not_hidden_by_internal_candidate_config(tmp_path) -> None:
    echo = CountingHandler("echo")
    runtime, _, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    TextOutputItem(text="working"),
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-hidden",
                            name="test_echo",
                            arguments={"value": 1},
                        )
                    ),
                ]
            ),
            final_output("visible"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
        agent_config=AgentConfig(
            max_active_seconds=30,
            publish_progress_candidates=False,
        ),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:hidden"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        assert [response.items[0].text for response in responses] == ["working", "visible"]
    finally:
        runtime.stop()


@pytest.mark.parametrize("reason", [None, "Use the read-only audit instead."])
def test_rejected_confirmation_returns_structured_tool_results_to_model(
    tmp_path,
    reason,
) -> None:
    target = CountingHandler("target")
    tail = CountingHandler("tail")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-rejected",
                            name="test_target",
                            arguments={"value": 2},
                        )
                    ),
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-rejected-tail",
                            name="test_tail",
                            arguments={"value": 3},
                        )
                    ),
                ]
            ),
            final_output("used another approach"),
        ],
        registrations=(
            capability(
                "test.target",
                "test_target",
                target,
                guard=ConfirmGuard(),
            ),
            capability("test.tail", "test_tail", tail),
        ),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:reject"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.WAITING_FOR_CONFIRMATION
        )
        interaction = runtime.get_response(timeout=1).items[0]
        response_event = interaction_event(
            "agent:reject:reply",
            run_id=submitted.run_id,
            interaction_id=interaction.interaction_id,
            interaction_kind=InteractionKind.CONFIRMATION,
        )
        response_event = response_event.model_copy(
            update={
                "payload": InteractionResponsePayload(
                    run_id=submitted.run_id,
                    interaction_id=interaction.interaction_id,
                    interaction_kind=InteractionKind.CONFIRMATION,
                    decision=InteractionDecision.REJECTED,
                    decision_feedback=reason,
                )
            }
        )
        runtime.submit_event(response_event)
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        runtime.get_response(timeout=1)
        assert (target.calls, tail.calls) == (0, 0)
        messages = gateway.requests[1].input.messages
        assert messages is not None
        if reason:
            assert messages[-1].role == "user"
            decision_text = " ".join(part.text or "" for part in messages[-1].content)
            assert reason in decision_text and "rejected" in decision_text
            messages = messages[:-1]
        assert messages[-3].tool_call_id == "provider-rejected"
        assert json.loads(messages[-3].content[0].text) == {
            "status": "denied",
            "error": "The user rejected or cancelled the requested action.",
            "output": {"failure": {
                "stage": "confirmation",
                "reason": "confirmation_rejected",
                "recovery_hint": "The original confirmation was rejected or cancelled. Do not resubmit or work around that decision.",
            }},
        }
        assert messages[-2].tool_call_id == "provider-rejected-tail"
        assert messages[-1].content[0].text == (
            "刚才发生了错误，注意检查后继续。"
            "如果反复出现错误，注意更换方式纠错或汇报问题。"
        )
    finally:
        runtime.stop()


def test_annotated_approval_adjusts_one_real_note_preference_without_reapproval(tmp_path) -> None:
    from dataclasses import replace

    from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
    from core.beichen_hub.capabilities.engineering.directory_access import EngineeringDirectoryAccess
    from core.beichen_hub.capabilities.engineering.scope import EngineeringScopeResolver
    from core.beichen_hub.capabilities.notes import NoteCapabilityProvider
    from core.beichen_hub.connectors.native import NativeInteractionConnector

    owner, workspace = "PID_NOTE_FIXTURE", "fixture-workspace"
    access = EngineeringDirectoryAccess(lambda _: {"schema_version": 1, "actor_person_id": owner,
        "governance_revision": 1, "read_allowed": True, "write_allowed": True, "local_core_approver": True})
    resolver = EngineeringScopeResolver(EngineeringConfig(), project_root=tmp_path, workspace_root=tmp_path,
                                        directory_access=access)
    provider = NoteCapabilityProvider(resolver, SimpleNamespace(require_write=lambda *_: None))
    setter = next(item for item in provider.load() if item.definition.capability_id == "beichen.notes.set_default")
    # Expose the real validated handler directly to the scripted fixture model.
    setter = replace(setter, definition=setter.definition.model_copy(update={"package_id": None}))

    def set_format(key, fmt, revision):
        return ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(call_id=key, name="notes_set_default",
            arguments={"format": fmt, "expected_revision": revision}))])

    class FeedbackGateway(FakeGateway):
        def invoke(self, request, **kwargs):
            if len(self.requests) == 1:
                assert provider.preferences.get((owner, workspace)).revision == 0
                assert any("prefer ycnote" in (part.text or "") for message in request.input.messages
                           for part in message.content if message.role == "user")
            elif len(self.requests) == 2:
                assert provider.preferences.get((owner, workspace)).format == "ycnote"
                assert runner.session_repository.get(submitted["run_id"]).approved_tool_followup is None
            return super().invoke(request, **kwargs)

    gateway = FeedbackGateway([set_format("proposal", "docx", 0), set_format("amendment", "ycnote", 0),
                               set_format("another_revision", "docx", 1)])
    runtime, _, recorder, runner, _ = build_runtime(tmp_path, [], registrations=(setter,),
        gateway_override=gateway, approval_reviews=PreReviewedApprovals(), primary_route_provider=lambda: {
            "enabled": True, "channel_id": "test", "model_id": "test",
        })
    connector = NativeInteractionConnector()
    scope = {"owner_id": owner, "principal_id": owner, "workspace_id": workspace,
             "desktop_session_id": "note-session", "desktop_worker_generation": 1}
    ingress = {"channel_id": "test", "model_id": "test", "session_id": "note-session", "workspace_id": workspace,
               "actor_id": owner, "trusted_host_scope": scope, "event_submitter": runtime.submit_event}
    runtime.start()
    try:
        submitted = connector.submit_text(None, text="Set the default note format", **ingress)
        run_id = submitted["run_id"]
        wait_until(lambda: runtime.get_run(run_id).status in {
            HubRunStatus.WAITING_FOR_CONFIRMATION, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT, HubRunStatus.COMPLETED,
        })
        assert runtime.get_run(run_id).status == HubRunStatus.WAITING_FOR_CONFIRMATION, [
            item["payload"].get("exception_message") for item in recorder.errors
        ]
        first = runtime.get_response(timeout=1).items[0]
        accepted = connector.submit_interaction(None, text="", run_id=run_id, interaction_id=first.interaction_id,
            interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.ACCEPTED,
            decision_feedback="prefer ycnote", **ingress)
        assert accepted["resumed"]
        final = runtime.get_response(timeout=2).items[0]
        assert final.kind == "confirmation_request" and final.interaction_id != first.interaction_id
        assert "docx" in final.subject
        assert provider.preferences.get((owner, workspace)).revision == 1
        assert len([result for result, *_ in recorder.results
                    if result.capability_id == "beichen.notes.set_default"
                    and result.status == ToolExecutionStatus.SUCCEEDED]) == 1
    finally:
        runtime.stop()


def test_catalog_reload_expires_confirmation_without_execution(
    tmp_path,
) -> None:
    target = CountingHandler("target")
    runtime, gateway, recorder, _, registry = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-expired",
                            name="test_target",
                            arguments={"value": 2},
                        )
                    )
                ]
            ),
            final_output("replanned"),
        ],
        registrations=(
            capability(
                "test.target",
                "test_target",
                target,
                guard=ConfirmGuard(),
            ),
        ),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:expired"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status
            == HubRunStatus.WAITING_FOR_CONFIRMATION
        )
        interaction = runtime.get_response(timeout=1).items[0]
        registry.reload()
        runtime.submit_event(
            interaction_event(
                "agent:expired:accepted",
                run_id=submitted.run_id,
                interaction_id=interaction.interaction_id,
                interaction_kind=InteractionKind.CONFIRMATION,
            )
        )
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        runtime.get_response(timeout=1)
        assert target.calls == 0
        assert any(
            result.status == ToolExecutionStatus.DENIED
            and result.error_code == HUB_AGENT_CONFIRMATION_EXPIRED
            for result, _internal_error in recorder.results
        )
        messages = gateway.requests[1].input.messages
        assert messages is not None
        assert messages[-2].tool_call_id == "provider-expired"
        assert json.loads(messages[-2].content[0].text or "null") == {
            "error": (
                "The capability catalog or execution mode changed before "
                "confirmation was applied."
            ),
            "output": {"failure": {
                "stage": "confirmation",
                "reason": "confirmation_expired",
                "recovery_hint": "The original confirmation can no longer be applied. Do not reuse it or repeat the request automatically.",
            }},
            "status": "denied",
        }
        assert messages[-1].content[0].text == (
            "刚才发生了错误，注意检查后继续。"
            "如果反复出现错误，注意更换方式纠错或汇报问题。"
        )
    finally:
        runtime.stop()


def test_mixed_request_input_is_protocol_failure_without_handlers(
    tmp_path,
) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, recorder, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-input-mixed",
                            name="beichen_request_input",
                            arguments={"prompt": "Need input"},
                        )
                    ),
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-echo-mixed",
                            name="test_echo",
                            arguments={"value": 1},
                        )
                    ),
                ]
            ),
            final_output("diagnostic complete"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:mixed-input"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.FAILED
        )
        response = runtime.get_response(timeout=1)
        assert response.items[0].code == "HUB-AGENT-PROTOCOL-INVALID"
        assert echo.calls == 0
        assert len(gateway.requests) == 1
        wait_until(
            lambda: any(
                error.get("name") == "run.diagnostic_required"
                for error in recorder.errors
            )
        )
        statuses = [item[0].status.value for item in recorder.results]
        assert statuses == ["failed", "failed"]
    finally:
        runtime.stop()


def test_model_budget_exhaustion_maps_to_timed_out(tmp_path) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, recorder, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-budget",
                            name="test_echo",
                            arguments={"value": 1},
                        )
                    )
                ]
            ),
            final_output("must not run"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
        agent_config=AgentConfig(
            max_model_invocations=1,
            max_active_seconds=30,
        ),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:budget"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.TIMED_OUT
        )
        response = runtime.get_response(timeout=1)
        assert response.items[0].code == "HUB-AGENT-MODEL-BUDGET-EXCEEDED"
        assert len(gateway.requests) == 1
        wait_until(
            lambda: any(
                error.get("name") == "run.diagnostic_required"
                for error in recorder.errors
            )
        )
    finally:
        runtime.stop()


def test_unlimited_model_budget_allows_followup_after_tool_batch(
    tmp_path,
) -> None:
    echo = CountingHandler("echo")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="provider-unlimited",
                            name="test_echo",
                            arguments={"value": 1},
                        )
                    )
                ]
            ),
            final_output("completed"),
        ],
        registrations=(capability("test.echo", "test_echo", echo),),
        agent_config=AgentConfig(
            max_model_invocations=-1,
            max_active_seconds=30,
        ),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(core_admin_message_event("agent:unlimited"))
        wait_until(
            lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED
        )
        assert echo.calls == 1
        assert len(gateway.requests) == 2
        assert runtime.get_response(timeout=1).items[0].text == "completed"
    finally:
        runtime.stop()


def build_persisted_pending_runtime(
    tmp_path,
    *,
    reserve: bool,
    model_invocation_unknown: bool = False,
    terminal_response_text: str | None = None,
    terminal_response_items: list[Any] | None = None,
    terminal_response_metadata: dict[str, Any] | None = None,
    d3_bound: bool = False,
):
    state_path = tmp_path / "runtime"
    persona_path = tmp_path / "persona.json"
    event = core_admin_message_event(f"agent:persistent:{reserve}")
    first = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(state_path))
    )
    first.start()
    created = first.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    first_persona = JsonPersonaStateStore(persona_path)
    first_handler = CountingHandler("persisted")
    first_registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(first_persona),
            StaticCapabilityProvider(
                "test",
                (
                    capability(
                        "test.persisted",
                        "test_persisted",
                        first_handler,
                    ),
                ),
            ),
        ),
        persona_store=first_persona,
        config=CapabilitiesConfig(),
    )
    first_registry.start()
    mode = first_persona.resolve_work_mode(work_mode_scope_key(event))
    assert event.execution is not None
    catalog = first_registry.snapshot(
        mode,
        event.execution.control_mode,
    )
    invocation_id = new_invocation_id()
    call = ToolCallItem(
        provider_call_id="provider-persisted",
        tool_name="test_persisted",
        arguments={"value": 9},
    )
    provider_admitted_at = None
    model_binding = None
    provider_model_generation = None
    if d3_bound:
        definition = next(
            item
            for item in catalog.capabilities
            if item.capability_id == "test.persisted"
        )
        receipt = first.capability_disclosures.issue_definition_receipt(
            definition=definition,
            catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash,
            work_mode=mode,
            control_mode=catalog.control_mode,
            run_id=created.run_id,
            invocation_id=new_invocation_id(),
            logical_work_thread=None,
        )
        provider_model_generation = 77
        model_binding = ModelInvocationBinding(
            channel_id="test-channel",
            model_id="test-model",
        )
        first.capability_disclosures.issue_invocation_grant(
            receipt_id=receipt.receipt_id,
            invocation_id=invocation_id,
            provider_id=model_binding.channel_id,
            model_id=model_binding.model_id,
            model_generation=provider_model_generation,
            configuration_revision=0,
        )
        provider_admitted_at = datetime.now(timezone.utc)
    lease = first.agent_sessions.acquire(
        run_id=created.run_id,
        root_event_id=event.event_id,
        generation=1,
    )
    first.agent_sessions.save(
        lease,
        lease.session.model_copy(
            update={
                "transcript": (
                    []
                    if model_invocation_unknown
                    else [
                        ChatMessage(
                            role="assistant",
                            tool_calls=[
                                ToolCall(
                                    call_id="provider-persisted",
                                    name="test_persisted",
                                    arguments={"value": 9},
                                )
                            ],
                        )
                    ]
                ),
                "model_invocation_count": 1 if model_invocation_unknown else 0,
                "tool_call_count": 0 if model_invocation_unknown else 1,
                "pending": (
                    AgentPendingModelInvocation(
                        invocation_id=invocation_id,
                        request_hash="1" * 64,
                        channel_id="test-channel",
                        model_id="test-model",
                    )
                    if model_invocation_unknown
                    else AgentPendingTerminalResponse(
                        invocation_id=invocation_id,
                        text=terminal_response_text,
                        items=terminal_response_items or [],
                        metadata=terminal_response_metadata or {},
                        emission_key=(
                            "test:persisted-terminal"
                            if terminal_response_items is not None
                            else None
                        ),
                    )
                    if (
                        terminal_response_text is not None
                        or terminal_response_items is not None
                    )
                    else AgentPendingToolBatch(
                        invocation_id=invocation_id,
                        calls=[call],
                        catalog=catalog,
                        work_mode=mode,
                        provider_invocation_admitted_at=provider_admitted_at,
                        model_binding=model_binding,
                        provider_model_generation=provider_model_generation,
                    )
                ),
            }
        ),
    )
    first.agent_sessions.release(lease)
    if (
        reserve
        and not model_invocation_unknown
        and terminal_response_text is None
        and terminal_response_items is None
    ):
        first.tool_executions.reserve(
            ToolExecutionRequest(
                run_id=created.run_id,
                invocation_id=invocation_id,
                tool_call_id=call.tool_call_id,
                provider_call_id=call.provider_call_id,
                item_index=0,
                capability_id="test.persisted",
                llm_name="test_persisted",
                arguments=call.arguments,
                arguments_hash=canonical_json_hash(call.arguments),
                catalog_generation=catalog.generation,
                catalog_hash=catalog.catalog_hash,
                runtime_generation=1,
            )
        )
    first_registry.stop()
    first.stop()

    second = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(state_path))
    )
    second_persona = JsonPersonaStateStore(persona_path)
    handler = CountingHandler("persisted")
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(second_persona),
            StaticCapabilityProvider(
                "test",
                (
                    capability(
                        "test.persisted",
                        "test_persisted",
                        handler,
                    ),
                ),
            ),
        ),
        persona_store=second_persona,
        config=CapabilitiesConfig(),
    )
    recorder = RecordingRecorder()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=recorder,
        repository=second.tool_executions,
    )
    gateway = FakeGateway([final_output("recovered")])
    runner = AgentRunner(
        prompt_manager=PromptManager(
            persona_store=second_persona,
            tool_navigation_provider=registry,
        ),
        gateway=gateway,  # type: ignore[arg-type]
        capability_executor=executor,
        recorder=recorder,
        config=AgentConfig(max_active_seconds=30),
        session_repository=second.agent_sessions,
        disclosure_repository=(
            second.capability_disclosures if d3_bound else None
        ),
        allow_legacy_model_without_invocation_grant=not d3_bound,
        allow_legacy_unprojected_input=True,
        allow_legacy_event_model_route=True,
    )
    runtime = BeichenHubRuntime(
        processor=runner,
        config=HubRuntimeConfig(
            worker_threads=1,
            coordinator_interval_seconds=0.005,
        ),
        repository=second.run_repository,
        components=(second, registry, executor),
        terminal_run_observer=(
            runner.session_repository.mark_cleanup_if_unleased
        ),
    )
    return runtime, created.run_id, gateway, handler


def test_pending_tool_batch_executes_after_process_restart(tmp_path) -> None:
    runtime, run_id, gateway, handler = build_persisted_pending_runtime(
        tmp_path,
        reserve=False,
    )
    runtime.start()
    try:
        wait_until(lambda: runtime.get_run(run_id).status == HubRunStatus.COMPLETED)
        assert handler.calls == 1
        assert len(gateway.requests) == 1
        messages = gateway.requests[0].input.messages
        assert messages is not None
        assert messages[-1].role == "tool"
        assert messages[-1].tool_call_id == "provider-persisted"
    finally:
        runtime.stop()


def test_d3_pending_tool_batch_keeps_provider_generation_after_restart(
    tmp_path,
) -> None:
    runtime, run_id, gateway, handler = build_persisted_pending_runtime(
        tmp_path,
        reserve=False,
        d3_bound=True,
    )
    runtime.start()
    try:
        wait_until(lambda: runtime.get_run(run_id).status == HubRunStatus.COMPLETED)
        assert handler.calls == 1
        assert len(gateway.requests) == 1
    finally:
        runtime.stop()


def test_uncertain_model_invocation_is_not_replayed_after_process_restart(
    tmp_path,
) -> None:
    runtime, run_id, gateway, handler = build_persisted_pending_runtime(
        tmp_path,
        reserve=False,
        model_invocation_unknown=True,
    )
    runtime.start()
    try:
        wait_until(lambda: runtime.get_run(run_id).status == HubRunStatus.FAILED)
        record = runtime.get_run(run_id)
        assert record.failure_code == HUB_AGENT_MODEL_INVOCATION_UNCERTAIN
        assert gateway.requests == []
        assert handler.calls == 0
    finally:
        runtime.stop()


def test_pending_terminal_response_replays_without_another_model_call(
    tmp_path,
) -> None:
    runtime, run_id, gateway, handler = build_persisted_pending_runtime(
        tmp_path,
        reserve=False,
        terminal_response_text="accepted after restart",
    )
    runtime.start()
    try:
        wait_until(lambda: runtime.get_run(run_id).status == HubRunStatus.COMPLETED)
        response = runtime.get_response(timeout=1)
        assert response.items[0].text == "accepted after restart"
        assert handler.calls == 0
        assert gateway.requests == []
    finally:
        runtime.stop()


def test_legacy_pending_terminal_payload_remains_readable_and_stable() -> None:
    invocation_id = new_invocation_id()
    legacy_payload = {
        "schema_version": "1.0",
        "kind": "terminal_response",
        "invocation_id": invocation_id,
        "text": "legacy terminal text",
    }
    pending = AgentPendingTerminalResponse.model_validate(legacy_payload)
    session = AgentSession(
        run_id=new_run_id(),
        root_event_id=message_event("agent:legacy-terminal").event_id,
        pending=pending,
    )

    assert pending.items == []
    assert pending.metadata == {}
    assert pending.emission_key is None
    assert session.model_dump(mode="json")["pending"] == legacy_payload


def test_pending_terminal_response_replays_full_items_and_metadata(
    tmp_path,
) -> None:
    runtime, run_id, gateway, handler = build_persisted_pending_runtime(
        tmp_path,
        reserve=False,
        terminal_response_items=[
            ResponseTextItem(text="first recovered item"),
            ResponseTextItem(text="second recovered item"),
        ],
        terminal_response_metadata={"recovery": "full-intent"},
    )
    runtime.start()
    try:
        wait_until(lambda: runtime.get_run(run_id).status == HubRunStatus.COMPLETED)
        response = runtime.get_response(timeout=1)
        assert [item.text for item in response.items] == [
            "first recovered item",
            "second recovered item",
        ]
        assert response.metadata == {"recovery": "full-intent"}
        assert handler.calls == 0
        assert gateway.requests == []
    finally:
        runtime.stop()


def test_prepared_input_wait_is_reissued_after_process_restart(tmp_path) -> None:
    state_path = tmp_path / "prepared-wait-runtime"
    persona_path = tmp_path / "prepared-wait-persona.json"
    event = core_admin_message_event("agent:prepared-wait")
    first = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(state_path))
    )
    first.start()
    created = first.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    first.run_repository.claim_for_execution(
        created.run_id,
        generation=1,
        lease_id="prepared-wait-lease",
    )
    pending = PendingInteraction(
        kind=InteractionKind.INPUT,
        requested_by_invocation_id=new_invocation_id(),
        prompt="Continue after recovery?",
    )
    lease = first.agent_sessions.acquire(
        run_id=created.run_id,
        root_event_id=event.event_id,
        generation=1,
    )
    first.agent_sessions.save(
        lease,
        lease.session.model_copy(
            update={
                "pending": AgentPendingInput(
                    interaction=pending,
                    invocation_id=pending.requested_by_invocation_id,
                )
            }
        ),
    )
    first.agent_sessions.release(lease)
    first.stop()

    second = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(state_path))
    )
    persona = JsonPersonaStateStore(persona_path)
    registry = CapabilityRegistry(
        providers=(FoundationCapabilityProvider(persona),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    recorder = RecordingRecorder()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=recorder,
        repository=second.tool_executions,
    )
    gateway = FakeGateway([])
    runner = AgentRunner(
        prompt_manager=PromptManager(
            persona_store=persona,
            tool_navigation_provider=registry,
        ),
        gateway=gateway,  # type: ignore[arg-type]
        capability_executor=executor,
        recorder=recorder,
        config=AgentConfig(max_active_seconds=30),
        session_repository=second.agent_sessions,
        interaction_response_supported=lambda _event: True,
        allow_legacy_unprojected_input=True,
        allow_legacy_event_model_route=True,
    )
    runtime = BeichenHubRuntime(
        processor=runner,
        config=HubRuntimeConfig(
            worker_threads=1,
            coordinator_interval_seconds=0.005,
        ),
        repository=second.run_repository,
        components=(second, registry, executor),
    )
    runtime.start()
    try:
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.WAITING_FOR_INPUT
        )
        response = runtime.get_response(timeout=1)
        assert response.items[0].interaction_id == pending.interaction_id
        assert gateway.requests == []
    finally:
        runtime.stop()


def test_uncertain_tool_reservation_is_not_replayed_after_restart(
    tmp_path,
) -> None:
    runtime, run_id, gateway, handler = build_persisted_pending_runtime(
        tmp_path,
        reserve=True,
    )
    runtime.start()
    try:
        wait_until(lambda: runtime.get_run(run_id).status == HubRunStatus.FAILED)
        assert runtime.get_run(run_id).failure_code == (
            "HUB-CAPABILITY-IDEMPOTENCY-CONFLICT"
        )
        assert handler.calls == 0
        assert gateway.requests == []
    finally:
        runtime.stop()
