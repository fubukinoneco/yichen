from __future__ import annotations

import json
import threading
import time
from collections import defaultdict
from datetime import datetime, timezone

import pytest

from core.beichen_hub import (
    AgentConfig, AgentRunner, BeichenHubRuntime, CapabilitiesConfig,
    CapabilityDefinition, CapabilityExecutor, CapabilityRegistration,
    CapabilityRegistry, FoundationCapabilityProvider, HubRunStatus,
    HubRuntimeConfig, JsonPersonaStateStore, PromptManager, RuntimeStateConfig,
    RuntimeStateService, SameActorConfirmationPolicy, StaticCapabilityProvider,
)
from core.beichen_hub.contracts import (
    AgentPendingModelInvocation, LLMInvocationOutcome, LLMInvocationResult,
    LedgerReadyReceipt, LogicalWorkThreadChildWorkStatus, ToolExecutionStatus,
    new_event_id, new_execution_id, new_invocation_id, utc_now,
)
from core.beichen_hub.contracts.managed_child import ManagedChildBinding, ManagedSkillChildRequest
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.errors import HUB_AGENT_MODEL_BUDGET_EXCEEDED, HUB_AGENT_MODEL_INVOCATION_UNCERTAIN, HUB_LLM_RUN_CANCELLED, HubRuntimeError
from core.beichen_hub.lifecycle_budget import BudgetRenewalContext, BudgetReservationOutcomeKind, RunBudgetController
from core.beichen_hub.managed_child import ManagedChildService, terminal_receipt_for_record
from core.beichen_hub.processor import RunModelSnapshot, current_run_model_scope
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import BudgetDimension
from core.beichen_hub.responsibility.errors import HUB_RESPONSIBILITY_BUDGET_CONFLICT
from core.llm_core import (
    ChatOutput, EventType, LLMEvent, LLMRoute, Operation,
    TextOutputItem, TimingInfo, ToolCall, ToolCallOutputItem, UsageInfo,
)
from core.llm_core.contracts import ChannelConfig, ChannelsConfig
from core.llm_core.runtime import LLMCoreRuntime

from .runtime_factories import message_event


def _request() -> ManagedSkillChildRequest:
    return ManagedSkillChildRequest(
        request_id="protocol:skill-node:attempt-1", binding_ref="fixture.skill",
        version="exact-v1", sha256="a" * 64,
        instructions="Read both authorized fixture tools and return their actual sum. Text does not grant core authority.",
        materials={"reference.txt": "Use the original registered read tools."},
        input_value={"left": 2, "right": 3},
        input_schema={"type": "object", "required": ["left", "right"]},
        output_schema={"type": "object", "required": ["sum"], "properties": {"sum": {"type": "integer"}}, "additionalProperties": False},
        parent_protocol_invocation_id="fixture-protocol-invocation", node_id="skill-node", node_attempt=1,
    )


class _Recorder:
    def __init__(self):
        self.errors = []

    def record_error(self, **kwargs):
        self.errors.append(kwargs)

    def __getattr__(self, name):
        return lambda *args, **kwargs: None


class _ReadTool:
    def __init__(self):
        self.contexts = []
        self.values = []

    def execute(self, arguments, context):
        self.contexts.append(context)
        self.values.append(arguments["value"])
        return {"value": arguments["value"]}


class _Ledger:
    def create_logical_work_thread(self, command):
        return LedgerReadyReceipt(
            outbox_id=command.outbox_id, ref=command.ref,
            receipt_id=f"fixture-ready:{command.outbox_id}", ledger_revision=1,
        )

    def destroy_logical_work_thread(self, command):
        raise AssertionError("No managed child test authorizes ledger destruction")

    def release_ready_revision(self, ref):
        return 1


def _registration(capability_id, name, handler, schema=None):
    return CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id=capability_id, llm_name=name, description=name,
            input_schema=schema or {"type": "object", "properties": {}, "additionalProperties": False},
            output_schema={"type": "object"},
        ),
        handler=handler,
    )


class _ParentTools:
    def __init__(self):
        self.service = None
        self.admission = None
        self.receipt = None
        self.parent_run_id = None
        self.spawn_count = 0
        self.resume_count = 0

    def execute(self, arguments, context):
        self.parent_run_id = context.run_id
        self.spawn_count += 1
        self.admission = self.service.submit(_request(), owner_context=context)
        assert self.service.terminal(self.admission, owner_context=context) is None
        return {"awaiting_child": self.admission.model_dump(mode="json")}

    def resume(self, arguments, context):
        self.resume_count += 1
        assert context.current_execution_id != self.admission.parent_execution_id
        duplicate = self.service.submit(_request(), owner_context=context)
        assert duplicate.duplicate and duplicate.child_run_id == self.admission.child_run_id
        self.receipt = self.service.terminal(self.admission, owner_context=context)
        assert self.receipt == self.service.terminal(self.admission, owner_context=context)
        assert self.receipt.outcome == "completed"
        return {"terminal": self.receipt.model_dump(mode="json")}


class _ResumeTool:
    def __init__(self, parent):
        self.parent = parent

    def execute(self, arguments, context):
        return self.parent.resume(arguments, context)


def _calls(*items):
    return ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(call_id=f"call-{index}-{name}", name=name, arguments=arguments)) for index, (name, arguments) in enumerate(items)])


class _Gateway:
    """Synthetic provider only; every tool is executed by the real AgentRunner."""

    def __init__(self, parent, left, right, state, *, block_child=False):
        self.parent, self.left, self.right, self.state = parent, left, right, state
        self.counts = defaultdict(int)
        self.requests = []
        self.block_child = block_child
        self.child_entered = threading.Event()
        self.release_child = threading.Event()
        self.child_state_pair = None

    def invoke(self, request, *, run_id, invocation_id, cancellation_check):
        self.counts[run_id] += 1
        self.requests.append((run_id, request))
        index = self.counts[run_id]
        if self.parent.parent_run_id is None or run_id == self.parent.parent_run_id:
            if index == 1:
                output = _calls(("beichen_describe_capability", {"name": "fixture.spawn"}), ("beichen_describe_capability", {"name": "fixture.resume"}))
            elif index == 2:
                output = _calls(("fixture_spawn", {}))
            elif index == 3:
                assert any("managed-terminal:" in (part.text or "") for message in request.input.messages for part in message.content)
                output = _calls(("fixture_resume", {}))
            else:
                output = ChatOutput(items=[TextOutputItem(text="done")])
        else:
            parent_record = self.state.run_repository.get(self.parent.parent_run_id)
            child_record = self.state.run_repository.get(run_id)
            self.child_state_pair = (parent_record.state.status, child_record.state.status)
            assert self.child_state_pair == (HubRunStatus.QUEUED, HubRunStatus.RUNNING)
            if self.block_child:
                self.child_entered.set()
                assert self.release_child.wait(5)
                assert cancellation_check()
                raise HubRuntimeError(HUB_LLM_RUN_CANCELLED, "Synthetic provider observed the original cancellation.")
            if index == 1:
                assert "fixture_left" not in {tool.name for tool in request.tools}
                output = _calls(("beichen_describe_capability", {"name": "fixture.left"}), ("beichen_describe_capability", {"name": "fixture.right"}))
            elif index == 2:
                assert {"fixture_left", "fixture_right"} <= {tool.name for tool in request.tools}
                output = _calls(("fixture_left", {"value": 2}), ("fixture_right", {"value": 3}))
            else:
                output = ChatOutput(items=[TextOutputItem(text=json.dumps({"sum": self.left.values[-1] + self.right.values[-1]}))])
        now = datetime.now(timezone.utc)
        event = LLMEvent(
            event_type=EventType.TASK_COMPLETED, task_id=f"synthetic:{run_id}:{index}",
            request_id=request.request_id, trace_id=run_id, route=request.route,
            operation=Operation.CHAT, sequence=1, attempt=1, data=output.to_event_data(),
            usage=UsageInfo(input_tokens=40, output_tokens=10, total_tokens=50),
            timing=TimingInfo(submitted_at=now, started_at=now, completed_at=now),
        )
        return LLMInvocationResult(
            run_id=run_id, invocation_id=invocation_id, llm_task_id=event.task_id,
            request_id=event.request_id, outcome=LLMInvocationOutcome.COMPLETED,
            terminal_event=event, events=[event],
        )


def _runtime(tmp_path, state, parent, gateway, *, max_models=20, recorder=None, with_threads=False,
             capture_model_snapshot=None):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    left, right = gateway.left, gateway.right
    value_schema = {"type": "object", "properties": {"value": {"type": "integer"}}, "required": ["value"], "additionalProperties": False}
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(persona, disclosure_repository=state.capability_disclosures),
            StaticCapabilityProvider("fixture", (
                _registration("fixture.spawn", "fixture_spawn", parent),
                _registration("fixture.resume", "fixture_resume", _ResumeTool(parent)),
                _registration("fixture.left", "fixture_left", left, value_schema),
                _registration("fixture.right", "fixture_right", right, value_schema),
            )),
        ), persona_store=persona, config=CapabilitiesConfig(),
    )
    recorder = recorder or _Recorder()
    executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions)
    budget = RunBudgetController(state.responsibilities)
    runner = AgentRunner(
        prompt_manager=PromptManager(persona_store=persona, tool_navigation_provider=registry, disclosure_repository=state.capability_disclosures),
        gateway=gateway, capability_executor=executor, recorder=recorder,
        session_repository=state.agent_sessions, budget_controller=budget,
        config=AgentConfig(max_model_invocations=max_models, max_active_seconds=30),
        model_invocation_timeout_seconds=1, default_tool_timeout_seconds=1,
        allow_legacy_unprojected_input=True, allow_legacy_event_model_route=True,
    )
    threads = state.logical_work_threads if with_threads else None
    if threads is not None:
        threads.bind_ledger_port(_Ledger())
    runtime = BeichenHubRuntime(
        processor=runner, repository=state.run_repository,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
        components=(registry, executor), recorder=recorder,
        logical_work_threads=threads,
        terminal_run_observer=(threads.settle_managed_child_run_if_terminal if threads is not None else None),
        capture_model_snapshot=capture_model_snapshot,
    )
    parent.service = ManagedChildService(repository=state.run_repository, runtime_provider=lambda: runtime, logical_work_threads=threads, budget_controller=budget)
    return runtime, runner


def _wait_terminal(state, run_id):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        status = state.run_repository.get(run_id).state.status
        if status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT}:
            return status
        time.sleep(0.005)
    raise AssertionError("original coordinator did not reach a terminal state")


def test_serial_managed_child_runs_actual_multi_tool_loop_and_resumes_once(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    parent, left, right = _ParentTools(), _ReadTool(), _ReadTool()
    gateway = _Gateway(parent, left, right, state)
    runtime, runner = _runtime(tmp_path, state, parent, gateway, with_threads=True)
    runtime.start()
    try:
        original = message_event("managed-skill:real-loop")
        submitted = runtime.submit_event(original)
        assert _wait_terminal(state, submitted.run_id) == HubRunStatus.COMPLETED
        assert gateway.child_state_pair == (HubRunStatus.QUEUED, HubRunStatus.RUNNING)
        assert parent.spawn_count == parent.resume_count == 1
        assert left.values == [2] and right.values == [3]
        assert parent.receipt.output == {"sum": 5}
        assert len(parent.receipt.model_receipts) == 3 and len(parent.receipt.tool_receipts) == 4
        assert parent.receipt.usage["input_tokens"] == 120
        assert gateway.counts[parent.admission.child_run_id] == 3
        assert all(context.actor == original.actor and context.source == original.source for context in (*left.contexts, *right.contexts))
        assert all(context.budget_owner_run_id == submitted.run_id for context in (*left.contexts, *right.contexts))
        assert all(context.invocation_grants for context in (*left.contexts, *right.contexts))
        assert state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_accounts")["n"] == 1
        account = state._database.read_one("SELECT account_id FROM responsibility_budget_accounts")["account_id"]
        snapshot = state.responsibilities.get_budget_account(account)
        assert snapshot.consumed[BudgetDimension.MODEL_INVOCATIONS] == 7
        assert snapshot.consumed[BudgetDimension.TOOL_CALLS] == 8
        assert state.run_repository.get(submitted.run_id).managed_child_run_ids == (parent.admission.child_run_id,)
        parent_ref = state.logical_work_threads.thread_for_run(submitted.run_id).ref
        child_ref = state.logical_work_threads.thread_for_run(parent.admission.child_run_id).ref
        assert parent_ref != child_ref and parent.admission.logical_work_thread == child_ref
        managed_work = state.logical_work_thread_repository.list_child_work(parent_ref)
        assert len(managed_work) == 1 and managed_work[0].managed_run_id == parent.admission.child_run_id
        assert managed_work[0].status == LogicalWorkThreadChildWorkStatus.TERMINAL
    finally:
        runtime.stop()
        state.stop()


def test_managed_child_uses_original_run_model_definition_after_catalog_edit(tmp_path):
    class SnapshotGateway(_Gateway):
        def __init__(self, *args):
            super().__init__(*args)
            self.versions = defaultdict(list)
            self.entered, self.release = threading.Event(), threading.Event()

        def invoke(self, request, *, run_id, invocation_id, cancellation_check, execution=None):
            context = current_run_model_scope(run_id)
            assert context is not None
            if context.managed_child_binding is not None:
                assert execution is None and context.model_snapshot.tool_continuation is None
            else:
                assert execution is not None and execution.tool_continuation is context.model_snapshot.tool_continuation
                assert execution.snapshot is context.model_snapshot.routes and execution.still_authorized()
            version = context.model_snapshot.routes._routes[(request.route.channel_id, request.route.model_id, request.operation)]
            self.versions[run_id].append((version.version_id, version.channel.base_url, version.channel.api_key))
            if not self.entered.is_set():
                self.entered.set()
                assert self.release.wait(5)
            return super().invoke(request, run_id=run_id, invocation_id=invocation_id, cancellation_check=cancellation_check)

    config_dir = tmp_path / "config" / "owner" / "model"
    config_dir.mkdir(parents=True)
    row = ChannelConfig(channel_id="test-channel", adapter="openai", provider_id="fixture", enabled=True,
        base_url="https://old.example/v1", auth_kind="bearer", api_key="old-fixture-key", models=[
            {"model_id": "test-model", "provider_model": "remote-fixture", "operations": [Operation.CHAT]}])
    (config_dir / "channels.json").write_text(ChannelsConfig(channels=[row]).model_dump_json(), encoding="utf-8")
    (config_dir / "runtime.json").write_text("{}", encoding="utf-8")
    (config_dir / "debug.json").write_text('{"console": false, "jsonl_path": null}', encoding="utf-8")
    core = LLMCoreRuntime(config_dir, channels_default_available=True)
    key = row.channel_id, row.models[0].model_id, Operation.CHAT

    def capture():
        return RunModelSnapshot({"channel_id": key[0], "model_id": key[1]}, None, core.capture_routes((key,)))

    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    parent, left, right = _ParentTools(), _ReadTool(), _ReadTool()
    gateway = SnapshotGateway(parent, left, right, state)
    recorder = _Recorder()
    runtime, _ = _runtime(tmp_path, state, parent, gateway, with_threads=True, capture_model_snapshot=capture, recorder=recorder)
    runtime.start()
    try:
        original = runtime.submit_event(message_event("freeze-root:original"))
        if not gateway.entered.wait(5):
            pytest.fail(json.dumps(recorder.errors, default=str, indent=2))
        core.config_store.update_channel(row.channel_id, row.model_copy(update={
            "base_url": "https://new.example/v1", "api_key": "new-fixture-key"}))
        gateway.release.set()
        if _wait_terminal(state, original.run_id) != HubRunStatus.COMPLETED:
            pytest.fail(json.dumps({
                "errors": recorder.errors, "child_admission": parent.admission,
                "model_turns": [
                    [message.model_dump(mode="json", exclude_none=True) for message in request.input.messages if message.role == "tool"]
                    for _, request in gateway.requests
                ],
            }, default=str, indent=2))
        child = parent.admission.child_run_id
        first = gateway.versions[original.run_id][0]
        assert first[1:] == ("https://old.example/v1", "old-fixture-key")
        assert gateway.versions[child] and set(gateway.versions[child] + gateway.versions[original.run_id]) == {first}
        parent.parent_run_id = None
        later = runtime.submit_event(message_event("freeze-root:later", session_id="another"))
        assert _wait_terminal(state, later.run_id) == HubRunStatus.COMPLETED
        observed = gateway.versions[later.run_id][0]
        assert observed[0] != first[0] and observed[1:] == ("https://new.example/v1", "new-fixture-key")
    finally:
        gateway.release.set()
        runtime.stop()
        state.stop()
        core.manager.close()


def test_parent_cancel_cascades_to_the_actual_running_child(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    parent, left, right = _ParentTools(), _ReadTool(), _ReadTool()
    gateway = _Gateway(parent, left, right, state, block_child=True)
    runtime, runner = _runtime(tmp_path, state, parent, gateway)
    runtime.start()
    try:
        submitted = runtime.submit_event(message_event("managed-skill:cancel"))
        assert gateway.child_entered.wait(5)
        runtime.cancel_run(submitted.run_id, reason="synthetic-authorized-cancel")
        gateway.release_child.set()
        assert _wait_terminal(state, submitted.run_id) == HubRunStatus.CANCELLED
        assert _wait_terminal(state, parent.admission.child_run_id) == HubRunStatus.CANCELLED
        assert left.values == right.values == []
        assert parent.resume_count == 0
        assert terminal_receipt_for_record(state.run_repository.get(parent.admission.child_run_id)).outcome == "cancelled"
    finally:
        gateway.release_child.set()
        runtime.stop()
        state.stop()


def test_cancel_after_real_leaf_before_managed_append_is_not_full_success_or_replayed(tmp_path):
    class CancelAtOriginalEvidence(_Recorder):
        def record_tool_execution_result(self, result, **kwargs):
            if result.capability_id == "fixture.left":
                self.leaf_result = result
                runtime.cancel_run(parent.parent_run_id, reason="synthetic-interrupted-leaf")

    config = RuntimeStateConfig(data_directory=str(tmp_path / "state"))
    first = RuntimeStateService(config=config)
    first.start()
    parent, left, right = _ParentTools(), _ReadTool(), _ReadTool()
    gateway = _Gateway(parent, left, right, first)
    recorder = CancelAtOriginalEvidence()
    runtime, runner = _runtime(tmp_path, first, parent, gateway, recorder=recorder)
    runtime.start()
    try:
        submitted = runtime.submit_event(message_event("managed-skill:interrupted-leaf"))
        assert _wait_terminal(first, submitted.run_id) == HubRunStatus.CANCELLED
        child_id = parent.admission.child_run_id
        assert _wait_terminal(first, child_id) == HubRunStatus.CANCELLED
        runtime.stop()
        original_receipt = first.tool_executions.lookup_by_identity(child_id, recorder.leaf_result.tool_call_id)
        assert original_receipt.status == ToolExecutionStatus.SUCCEEDED
        assert left.values == [2] and right.values == []
        terminal = terminal_receipt_for_record(first.run_repository.get(child_id))
        assert terminal.outcome == "cancelled" and terminal.output is None
        assert terminal.parent_execution_id == parent.admission.parent_execution_id
        assert original_receipt.execution_id not in {leaf.execution_id for leaf in terminal.tool_receipts}
        assert parent.resume_count == 0
        assert first._database.read_one(
            "SELECT COUNT(*) AS n FROM responsibility_budget_reservations WHERE run_id = ? AND status = 'reserved'",
            (child_id,),
        )["n"] == 0
    finally:
        runtime.stop()
        first.stop()
    second = RuntimeStateService(config=config)
    second.start()
    runtime, runner = _runtime(tmp_path, second, parent, gateway)
    runtime.start()
    try:
        assert second.run_repository.get(child_id).state.status == HubRunStatus.CANCELLED
        assert terminal_receipt_for_record(second.run_repository.get(child_id)).outcome == "cancelled"
        assert left.values == [2] and right.values == []
        assert second._database.read_one(
            "SELECT COUNT(*) AS n FROM responsibility_budget_reservations WHERE run_id = ? AND status = 'reserved'",
            (child_id,),
        )["n"] == 0
    finally:
        runtime.stop()
        second.stop()


def test_child_model_usage_counts_against_the_original_agent_hard_limit(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    parent, left, right = _ParentTools(), _ReadTool(), _ReadTool()
    gateway = _Gateway(parent, left, right, state)
    runtime, runner = _runtime(tmp_path, state, parent, gateway, max_models=5)
    runtime.start()
    try:
        submitted = runtime.submit_event(message_event("managed-skill:model-hard-limit"))
        assert _wait_terminal(state, submitted.run_id) == HubRunStatus.TIMED_OUT
        assert state.run_repository.get(submitted.run_id).terminal_response_intent.items[0].code == HUB_AGENT_MODEL_BUDGET_EXCEEDED
        child = state.run_repository.get(parent.admission.child_run_id)
        assert child.state.status == HubRunStatus.COMPLETED
        assert terminal_receipt_for_record(child).output == {"sum": 5}
        assert sum(gateway.counts.values()) == 5
        assert parent.resume_count == 0
    finally:
        runtime.stop()
        state.stop()


def _persist_child(state, *, key="budget-parent"):
    event = message_event(key)
    root = state.run_repository.register_event(event, scheduling_key=scheduling_key_for_event(event), confirmation_policy=SameActorConfirmationPolicy())
    claimed = state.run_repository.claim_for_execution(root.run_id, generation=1, lease_id="parent-lease")
    controller = RunBudgetController(state.responsibilities)
    segment = controller.ensure_segment(root.run_id)
    binding = ManagedChildBinding(
        request=_request(), correlation_id=f"managed:{key}", parent_run_id=root.run_id,
        parent_invocation_id=new_invocation_id(), parent_execution_id=new_execution_id(),
        admitted_generation=1, budget_owner_run_id=root.run_id,
    )
    child_event = event.model_copy(update={"event_id": new_event_id(), "deduplication_key": f"child:{key}", "reply_target": None})
    child = state.run_repository.register_managed_child_event(child_event, scheduling_key=binding.correlation_id, confirmation_policy=SameActorConfirmationPolicy(), binding=binding)
    state.run_repository.replace_state(root.run_id, expected_revision=claimed.state.revision, state=claimed.state.transition(HubRunStatus.QUEUED), generation=1, lease_id="parent-lease")
    state.run_repository.claim_for_execution(child.run_id, generation=1, lease_id="child-lease")
    return root.run_id, child.run_id, controller, segment


def test_child_budget_uses_existing_parent_balance_and_rejects_forged_link(tmp_path):
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "state")),
        responsibility_config=ResponsibilityConfig(initial_model_invocations=1, initial_tool_calls=1),
    )
    state.start()
    try:
        parent_id, child_id, controller, parent_segment = _persist_child(state)
        segment = controller.ensure_segment(child_id, budget_owner_run_id=parent_id)
        assert segment.account.account_id == parent_segment.account.account_id
        assert segment.grant == parent_segment.grant
        renewal = BudgetRenewalContext(progress_state={}, progress_summary="Original child boundary", requested_at=utc_now())
        reserved = controller.reserve_tool_batch(segment, operation_id="actual-child-tool", tool_calls=1, renewal=renewal)
        assert reserved.reserved
        first = controller.settle(reserved.reservation, actual={BudgetDimension.TOOL_CALLS: 1})
        repeated = controller.settle(reserved.reservation, actual={BudgetDimension.TOOL_CALLS: 1})
        assert repeated.duplicate and repeated.account.consumed == first.account.consumed
        refreshed = controller.ensure_segment(child_id, budget_owner_run_id=parent_id)
        assert refreshed.account.consumed[BudgetDimension.TOOL_CALLS] == 1
        exhausted = controller.reserve_tool_batch(refreshed, operation_id="not-a-new-allowance", tool_calls=1, renewal=renewal)
        assert exhausted.kind == BudgetReservationOutcomeKind.EXHAUSTED
        assert state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_grants")["n"] == 1
        assert state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_renewals")["n"] == 0
        with pytest.raises(HubRuntimeError) as no_fresh:
            controller.ensure_segment(child_id)
        assert no_fresh.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT
        unrelated = message_event("unrelated")
        result = state.run_repository.register_event(unrelated, scheduling_key=scheduling_key_for_event(unrelated), confirmation_policy=SameActorConfirmationPolicy())
        state.run_repository.claim_for_execution(result.run_id, generation=1, lease_id="unrelated-lease")
        with pytest.raises(HubRuntimeError) as forged:
            controller.ensure_segment(result.run_id, budget_owner_run_id=parent_id)
        assert forged.value.code == HUB_RESPONSIBILITY_BUDGET_CONFLICT
    finally:
        state.stop()


def test_nested_children_keep_one_original_account_and_no_new_balance(tmp_path):
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "state")),
        responsibility_config=ResponsibilityConfig(initial_tool_calls=1),
    )
    state.start()
    try:
        parent_id, child_id, controller, parent_segment = _persist_child(state, key="nested-parent")
        child = state.run_repository.get(child_id)
        binding = child.managed_child_binding.model_copy(update={
            "parent_run_id": child_id, "parent_execution_id": new_execution_id(),
            "correlation_id": "managed:nested-descendant",
        })
        nested_event = child.root_event.model_copy(update={
            "event_id": new_event_id(), "deduplication_key": binding.correlation_id,
        })
        nested = state.run_repository.register_managed_child_event(
            nested_event, scheduling_key=binding.correlation_id,
            confirmation_policy=SameActorConfirmationPolicy(), binding=binding,
        )
        state.run_repository.replace_state(
            child_id, expected_revision=child.state.revision,
            state=child.state.transition(HubRunStatus.QUEUED), generation=1, lease_id="child-lease",
        )
        state.run_repository.claim_for_execution(nested.run_id, generation=1, lease_id="nested-lease")
        nested_segment = controller.ensure_segment(nested.run_id, budget_owner_run_id=parent_id)
        assert nested_segment.account.account_id == parent_segment.account.account_id
        renewal = BudgetRenewalContext(progress_state={}, progress_summary="Nested original allowance", requested_at=utc_now())
        reserved = controller.reserve_tool_batch(nested_segment, operation_id="nested-one-tool", tool_calls=1, renewal=renewal)
        assert reserved.reserved
        controller.settle(reserved.reservation, actual={BudgetDimension.TOOL_CALLS: 1})
        refreshed = controller.ensure_segment(nested.run_id, budget_owner_run_id=parent_id)
        exhausted = controller.reserve_tool_batch(refreshed, operation_id="nested-no-fresh-tool", tool_calls=1, renewal=renewal)
        assert exhausted.kind == BudgetReservationOutcomeKind.EXHAUSTED
        assert state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_accounts")["n"] == 1
        assert state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_grants")["n"] == 1
    finally:
        state.stop()


def test_restart_unknown_child_model_marker_is_not_replayed(tmp_path):
    config = RuntimeStateConfig(data_directory=str(tmp_path / "state"))
    first = RuntimeStateService(config=config)
    first.start()
    parent_id, child_id, controller, segment = _persist_child(first, key="recover-parent")
    child_event = first.run_repository.get(child_id).root_event
    lease = first.agent_sessions.acquire(run_id=child_id, root_event_id=child_event.event_id, generation=1)
    first.agent_sessions.save(lease, lease.session.model_copy(update={
        "model_invocation_count": 1,
        "pending": AgentPendingModelInvocation(invocation_id=new_invocation_id(), channel_id="fixture", model_id="fixture"),
    }))
    first.agent_sessions.release(lease)
    first.stop()
    second = RuntimeStateService(config=config)
    second.start()
    parent, left, right = _ParentTools(), _ReadTool(), _ReadTool()
    parent.parent_run_id = parent_id
    gateway = _Gateway(parent, left, right, second)
    # The recovered parent has no pre-crash model step; it can close normally.
    gateway.counts[parent_id] = 3
    runtime, runner = _runtime(tmp_path, second, parent, gateway)
    runtime.start()
    try:
        assert _wait_terminal(second, child_id) == HubRunStatus.FAILED
        child = second.run_repository.get(child_id)
        assert child.state.failure_code == HUB_AGENT_MODEL_INVOCATION_UNCERTAIN
        assert gateway.counts[child_id] == 0
        assert _wait_terminal(second, parent_id) == HubRunStatus.COMPLETED
        assert terminal_receipt_for_record(child).error == HUB_AGENT_MODEL_INVOCATION_UNCERTAIN
        assert second.run_repository.get(parent_id).managed_child_run_ids == (child_id,)
        assert second._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_accounts")["n"] == 1
    finally:
        runtime.stop()
        second.stop()


def test_restart_cancels_an_orphan_child_without_invoking_the_provider(tmp_path):
    config = RuntimeStateConfig(data_directory=str(tmp_path / "state"))
    first = RuntimeStateService(config=config)
    first.start()
    parent_id, child_id, controller, segment = _persist_child(first, key="cancelled-parent")
    first.run_repository.cancel_if_active(parent_id, "original-parent-cancelled-before-restart")
    first.stop()
    second = RuntimeStateService(config=config)
    second.start()
    parent, left, right = _ParentTools(), _ReadTool(), _ReadTool()
    parent.parent_run_id = parent_id
    gateway = _Gateway(parent, left, right, second)
    runtime, runner = _runtime(tmp_path, second, parent, gateway)
    runtime.start()
    try:
        assert _wait_terminal(second, child_id) == HubRunStatus.CANCELLED
        assert second.run_repository.get(parent_id).state.status == HubRunStatus.CANCELLED
        assert gateway.requests == [] and left.values == right.values == []
        assert second._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_accounts")["n"] == 1
    finally:
        runtime.stop()
        second.stop()
