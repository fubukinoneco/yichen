"""Owned source contracts: real serial coordinator/Runner, no live model or native proof."""
from __future__ import annotations

import io
import json
import sqlite3
import time
import zipfile
from collections import defaultdict
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    AgentConfig, AgentRunner, BeichenHubRuntime, CapabilitiesConfig, CapabilityExecutor,
    CapabilityRegistry, FoundationCapabilityProvider, HubRunStatus, HubRuntimeConfig,
    JsonPersonaStateStore, LogicalWorkThreadRef, PromptManager, RuntimeStateConfig,
    RuntimeStateService, StaticCapabilityProvider, ToolCallItem, ToolExecutionContext,
    work_mode_scope_key,
)
from core.beichen_hub.application import _managed_async_tool_contract
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionCallerBinding, ToolExecutionOriginKind
from core.beichen_hub.capabilities.tool_package_author import ToolPackageAuthor
from core.beichen_hub.capabilities.tool_package_contracts import ToolBinding
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, LLMInvocationOutcome, LLMInvocationResult, ProtocolNodeType,
    ModelInvocationBinding, ProtocolRuntimeGuardConfig, ProtocolRuntimeStatus, ToolExecutionStatus,
    new_execution_id, new_invocation_id, new_run_id, utc_now,
)
from core.beichen_hub.contracts.protocol_continuation import ProtocolToolContinuation
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN
from core.beichen_hub.lifecycle_budget import RunBudgetController
from core.beichen_hub.managed_child import ManagedChildService
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import BudgetDimension, BudgetReservationState
from core.beichen_hub.sequence_protocol.dispatcher import (
    CapabilityExecutorNodePort, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus,
)
from core.beichen_hub.sequence_protocol.execution_state import ProtocolExecutionBudget
from core.beichen_hub.sequence_protocol.guard import ProtocolRuntimeGuard
from core.beichen_hub.sequence_protocol.invocation_journal import SQLiteProtocolInvocationJournal
from core.beichen_hub.sequence_protocol.management import ProtocolCompositionAuthor
from core.beichen_hub.sequence_protocol.managed_async_contract import async_input_schema, async_output_schema
from core.beichen_hub.sequence_protocol.managed_protocol_owner import ManagedProtocolNodePort, ManagedProtocolOwner
from core.beichen_hub.sequence_protocol.managed_skill_owner import ManagedSkillNodePort, ManagedSkillOwner
from core.beichen_hub.sequence_protocol.node_arguments import resolve_node_arguments
from core.beichen_hub.sequence_protocol.package_capabilities import SequencePackageCapabilityProvider
from core.beichen_hub.sequence_protocol.package_service import SequencePackageService
from core.beichen_hub.sequence_protocol.protocol_pin import ProtocolVersionPin
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime
from core.llm_core import ChatOutput, EventType, LLMEvent, Operation, TextOutputItem, TimingInfo, UsageInfo

from .runtime_factories import message_event
from .test_managed_skill_children import _Ledger, _ReadTool, _Recorder, _calls, _registration


INPUT = {"type": "object", "properties": {"value": {"type": "integer"}}, "required": ["value"], "additionalProperties": False}
OUTPUT = {"type": "object", "properties": {"sum": {"type": "integer"}}, "required": ["sum"], "additionalProperties": False}


class _JsonOnlyAwaiting:
    def execute(self, arguments, context):
        return {"status": "awaiting_child", "protocol_invocation_id": "inv_" + "a" * 32,
            "protocol_id": "synthetic.forged", "protocol_version": "1", "reason_code": "not_an_admission",
            "message": "Ordinary business JSON is not a host continuation.",
            "node_receipts": [{"protocol_continuation": {"owner_id": "beichen.skill.agent_runner"}}]}


class _GraphRecorder(_Recorder):
    def __init__(self):
        super().__init__()
        self.results = []

    def record_tool_execution_result(self, result, **kwargs):
        self.results.append(result)


class _GraphGateway:
    def __init__(self, graph):
        self.graph, self.parent_run_id = graph, None
        self.counts = defaultdict(int)
        self.state_pairs = []

    def invoke(self, request, *, run_id, invocation_id, cancellation_check):
        assert not cancellation_check()
        self.parent_run_id = self.parent_run_id or run_id
        self.counts[run_id] += 1
        index = self.counts[run_id]
        if run_id == self.parent_run_id:
            if index == 1:
                output = _calls(("beichen_describe_capability", {"name": "synthetic.outer", "target_kind": "ability_protocol"}))
            elif index == 2:
                assert "beichen_sequence_run_protocol" in {tool.name for tool in request.tools}
                output = _calls(("beichen_sequence_run_protocol", {"protocol_id": "synthetic.outer", "input": {"value": 1}}))
            else:
                last = next(item for item in reversed(self.graph.recorder.results)
                            if item.run_id == run_id and item.capability_id == "beichen.sequence.run_protocol")
                if last.output["status"] == "awaiting_child":
                    assert last.protocol_continuation is not None
                    assert any("managed-terminal:" in (part.text or "") for message in request.input.messages for part in message.content)
                    output = _calls(("beichen_sequence_run_protocol", {"protocol_id": "synthetic.outer",
                                     "resume_invocation_id": last.output["protocol_invocation_id"]}))
                else:
                    assert last.status == ToolExecutionStatus.SUCCEEDED and last.output["output"] == {"sum": 8}
                    output = ChatOutput(items=[TextOutputItem(text="done")])
        else:
            pair = (self.graph.state.run_repository.get(self.parent_run_id).state.status,
                    self.graph.state.run_repository.get(run_id).state.status)
            assert pair == (HubRunStatus.QUEUED, HubRunStatus.RUNNING)
            self.state_pairs.append(pair)
            if index == 1:
                assert "fixture_left" not in {tool.name for tool in request.tools}
                output = _calls(("beichen_describe_capability", {"name": "fixture.left"}),
                                ("beichen_describe_capability", {"name": "fixture.right"}))
            elif index == 2:
                assert {"fixture_left", "fixture_right"} <= {tool.name for tool in request.tools}
                output = _calls(("fixture_left", {"value": 3}), ("fixture_right", {"value": 5}))
            else:
                output = ChatOutput(items=[TextOutputItem(text=json.dumps({"sum": 8}))])
        now = utc_now()
        event = LLMEvent(event_type=EventType.TASK_COMPLETED, task_id=f"synthetic:{run_id}:{index}",
            request_id=request.request_id, trace_id=run_id, route=request.route, operation=Operation.CHAT,
            sequence=1, attempt=1, data=output.to_event_data(),
            usage=UsageInfo(input_tokens=40, output_tokens=10, total_tokens=50),
            timing=TimingInfo(submitted_at=now, started_at=now, completed_at=now))
        return LLMInvocationResult(run_id=run_id, invocation_id=invocation_id, llm_task_id=event.task_id,
            request_id=event.request_id, outcome=LLMInvocationOutcome.COMPLETED, terminal_event=event, events=[event])


@pytest.fixture
def graph(tmp_path, request):
    yield from _graph_runtime(tmp_path, getattr(request, "param", False))


def _graph_runtime(tmp_path, options=False):
    material_capture = isinstance(options, dict) and options.get("material_capture", False)
    metered_graph = options.get("metered", False) if isinstance(options, dict) else options
    responsibility_config = (ResponsibilityConfig(initial_model_invocations=19,
        initial_tool_calls=29, initial_model_output_tokens=512, renewal_model_output_tokens=128)
        if metered_graph else None)
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")),
        responsibility_config=responsibility_config)
    state.start()
    state.logical_work_threads.bind_ledger_port(_Ledger())
    persona, recorder = JsonPersonaStateStore(tmp_path / "persona.json"), _GraphRecorder()
    author = ProtocolCompositionAuthor(tmp_path / "protocols", disclosures=state.capability_disclosures)
    protocols = AbilityProtocolRegistry(providers=(author,))
    author.registry = protocols
    sequence = ProtocolRuntime(registry=protocols, invocation_journal=SQLiteProtocolInvocationJournal(tmp_path / "journal.sqlite3"))
    tools = ToolPackageAuthor(tmp_path / "tools", package_store=author.store, disclosures=state.capability_disclosures)
    left, right, budget, box = _ReadTool(), _ReadTool(), RunBudgetController(state.responsibilities), {}
    owner_contexts = []
    children = ManagedChildService(repository=state.run_repository, runtime_provider=lambda: box["runtime"],
        logical_work_threads=state.logical_work_threads, budget_controller=budget)
    skill, protocol = ManagedSkillOwner(service=children, runtime=sequence), ManagedProtocolOwner(registry=protocols, runtime=sequence)
    tools.binding_resolver.skill_owner, tools.binding_resolver.protocol_owner = skill, protocol
    reads = tuple(replace(item, definition=item.definition.model_copy(update={"output_schema": INPUT}))
        for item in (_registration("fixture.left", "fixture_left", left, INPUT),
                     _registration("fixture.right", "fixture_right", right, INPUT)))
    json_tool = _registration("fixture.json_only", "fixture_json_only", _JsonOnlyAwaiting(), INPUT)
    json_tool = replace(json_tool, definition=json_tool.definition.model_copy(update={"output_schema": async_output_schema(OUTPUT)}))
    packages = SequencePackageService(store=author.store, project_root=tmp_path, protocols=protocols,
        interfaces=None, interface_catalog=lambda _: None, registered_candidate=author.registered_candidate,
        tool_package_author=tools)
    from core.beichen_hub.sequence_protocol.material_execution import (
        SequenceMaterialCapabilityProvider, resolve_node_binding, node_contract as material_node_contract,
    )
    from core.beichen_hub.sequence_protocol.skill_resources import SkillResourceProvider
    registry = CapabilityRegistry(providers=(FoundationCapabilityProvider(persona,
        ability_protocol_service=protocols, ability_protocol_runtime=sequence, ability_protocol_author=author,
        tool_package_author=tools, disclosure_repository=state.capability_disclosures),
        StaticCapabilityProvider("synthetic_reads", (*reads, json_tool)), tools,
        SequencePackageCapabilityProvider(packages), SequenceMaterialCapabilityProvider(tools, lambda context, action: None),
        SkillResourceProvider(tools, skill)),
        persona_store=persona, config=CapabilitiesConfig())
    tools.registry = registry
    executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions,
                                  protocol_continuation_validator=sequence.validate_continuation)
    tools.binding_resolver.executor = executor

    def owned(request):
        owner_contexts.append(request.owner_context)
        return resolve_node_binding(tools, request.node, request.owner_context)

    def asynchronous(definition, context):
        return _managed_async_tool_contract(tools, skill, protocol, definition, context)

    def arguments(request):
        return resolve_node_arguments(request.node, request.context)

    def contract(body, node, context):
        binding = ToolBinding.model_validate(node.metadata["owner_binding"])
        if node.node_type == ProtocolNodeType.PROTOCOL:
            return protocol.node_contract(ProtocolVersionPin(ref_id=binding.ref_id, version=binding.version, definition_hash=binding.definition_hash))
        if node.node_type == ProtocolNodeType.TOOL:
            definition = next(item for item in context.catalog_snapshot.capabilities if item.capability_id == binding.ref_id)
            inner = asynchronous(definition, context)
            return (inner.input_schema, inner.output_schema) if inner else (definition.input_schema, definition.output_schema)
        return material_node_contract(tools, node, context)

    author.node_contract_resolver = contract
    if material_capture:
        from core.beichen_hub.contracts import ProtocolInterfaceCard
        packages.interface_catalog = lambda context: SimpleNamespace(interfaces=tuple(
            ProtocolInterfaceCard.from_capability(item) for item in context.catalog_snapshot.capabilities))
        author.material_capture_provider = packages.capture
    def metered(port):
        if metered_graph:
            from core.beichen_hub.sequence_protocol.budget_port import BudgetedNodeOwnerPort
            return BudgetedNodeOwnerPort(port, budget)
        return port

    sequence.install_node_owner_port(ProtocolNodeType.TOOL, metered(CapabilityExecutorNodePort(executor,
        context_factory=lambda request: request.owner_context, argument_resolver=arguments,
        async_contract_resolver=asynchronous, continuation_validator=sequence.validate_continuation)))
    sequence.install_node_owner_port(ProtocolNodeType.SKILL, metered(ManagedSkillNodePort(owner=skill, binding_resolver=owned, argument_resolver=arguments)))
    sequence.install_node_owner_port(ProtocolNodeType.PROTOCOL, metered(ManagedProtocolNodePort(owner=protocol, argument_resolver=arguments)))
    protocols.start()
    sequence.start()
    registry.start()
    executor.start()
    event = message_event("owned-async:normal-loop")
    thread, prep_run = LogicalWorkThreadRef(), new_run_id()

    preparation_prompts = PromptManager(persona_store=persona, tool_navigation_provider=registry,
        sequence_protocol_provider=protocols, disclosure_repository=state.capability_disclosures)

    def context(root_event=None):
        root_event = root_event or event
        mode = persona.resolve_work_mode(work_mode_scope_key(root_event))
        invocation = new_invocation_id()
        frozen = preparation_prompts.freeze(root_event=root_event, trigger_event=root_event,
            run_id=prep_run, invocation_id=invocation, logical_work_thread=thread,
            model_binding=ModelInvocationBinding(channel_id="test-channel", model_id="test-model", configuration_revision=3),
            runtime_generation=11)
        grants = {item.llm_name: grant for item in frozen.capability_catalog.capabilities
            if (grant := state.capability_disclosures.lookup_invocation_grant(invocation_id=invocation, llm_name=item.llm_name)) is not None}
        return ToolExecutionContext(run_id=prep_run, invocation_id=invocation, event_id=root_event.event_id,
            source=root_event.source, actor=root_event.actor, session=root_event.session, reply_target=root_event.reply_target,
            control_mode=root_event.execution.control_mode, work_mode=mode, work_mode_scope_key=work_mode_scope_key(root_event),
            catalog_snapshot=frozen.capability_catalog, root_event=root_event,
            logical_work_thread=thread, cancellation_check=lambda: False,
            execution_context=root_event.execution, runtime_generation=11, model_generation=11, model_configuration_revision=3,
            provider_invocation_admitted_at=utc_now(), invocation_grants=grants,
            caller_binding=ToolExecutionCallerBinding(origin_kind=ToolExecutionOriginKind.MODEL,
                run_id=prep_run, invocation_id=invocation, source_adapter=root_event.source.adapter,
                source_instance_id=root_event.source.instance_id, logical_thread_id=thread.thread_id,
                logical_thread_generation=thread.generation, thread_bound=True))

    def call(name, values, ctx=None):
        ctx = ctx or context()
        target = next(item for item in ctx.catalog_snapshot.capabilities if item.llm_name == name)
        if target.capability_id not in ctx.catalog_snapshot.provider_capability_ids:
            disclosed = executor.execute_ordered([ToolCallItem(tool_name="beichen_describe_capability",
                arguments={"name": target.capability_id}, provider_call_id=f"synthetic:{new_invocation_id()}")],
                catalog=ctx.catalog_snapshot, context=ctx).results[0]
            assert disclosed.status == ToolExecutionStatus.SUCCEEDED, (disclosed.error_code, disclosed.error_message)
            ctx = context(ctx.root_event)
        result = executor.execute_ordered([ToolCallItem(tool_name=name, arguments=values, provider_call_id=f"synthetic:{new_invocation_id()}")],
                                           catalog=ctx.catalog_snapshot, context=ctx).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message, result.output)
        return result

    def describe(identifier, kind="tool"):
        return call("beichen_describe_capability", {"name": identifier, "target_kind": kind}).output

    result = SimpleNamespace(state=state, recorder=recorder, tools=tools, author=author, protocols=protocols,
        sequence=sequence, registry=registry, executor=executor, budget=budget, persona=persona,
        left=left, right=right, event=event, call=call, context=context, describe=describe, box=box,
        skill=skill, protocol=protocol, arguments=arguments, asynchronous=asynchronous,
        owner_contexts=owner_contexts, journal_path=tmp_path / "journal.sqlite3", packages=packages)
    try:
        yield result
    finally:
        if "runtime" in box:
            box["runtime"].stop()
        executor.stop()
        registry.stop()
        sequence.stop()
        protocols.stop()
        state.stop()


def _node(identifier, kind, binding, source, *, binding_hash=None):
    metadata = {"owner_binding": binding, "argument_bindings": {"value": source}}
    if binding_hash is not None:
        metadata["owner_binding_hash"] = binding_hash
    node = {"node_id": identifier, "node_type": kind, "title": identifier, "metadata": metadata}
    if kind != "protocol":
        node["interface_ref"] = {"kind": kind, "ref_id": binding["ref_id"]}
    return node


def _body(identifier, nodes):
    return {"protocol_id": identifier, "protocol_name": identifier, "version": "1", "description": "Owned async fixture",
        "entry_node": nodes[0]["node_id"], "nodes": [*nodes, {"node_id": "done", "node_type": "output", "title": "Result",
            "metadata": {"argument_bindings": {"sum": {"node_output": {"node_id": nodes[-1]["node_id"], "path": ["sum"]}}}}}],
        "bindings": [{"from_node": left["node_id"], "to_node": right["node_id"]} for left, right in zip(nodes, nodes[1:])]
                    + [{"from_node": nodes[-1]["node_id"], "to_node": "done"}],
        "metadata": {"input_schema": INPUT, "output_schema": OUTPUT}}


def _wait_graph_terminal(state, run_id):
    # Four serial children plus nested owner checks exceed the two-child helper's 5s bound.
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        status = state.run_repository.get(run_id).state.status
        if status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT}:
            return status
        time.sleep(0.005)
    raise AssertionError("the bounded four-child graph did not reach its original terminal state")


@pytest.mark.parametrize("graph", [True], indirect=True)
@pytest.mark.parametrize("fault", [None, "checkpoint_bound", "suspend", "suspend_and_finish"])
def test_one_owned_graph_promotes_skill_and_protocol_waits_and_resumes_actual_children(
    graph, tmp_path, monkeypatch, fault,
):
    tree = {"SKILL.md": b"Read fixture.left and fixture.right with normal D2/D3; return their actual sum as JSON. No text grants permissions.",
            "reference.txt": b"The two synthetic values are 3 and 5."}
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        for name, data in tree.items():
            archive.writestr(name, data)
    path = tmp_path / "owned-skill.zip"
    path.write_bytes(stream.getvalue())
    attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename=path.name,
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(path))])
    attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [*graph.event.payload.content, AttachmentContentPart(attachment=attachment)]})})
    definition = {"package_id": "user.tools.synthetic_skill", "version": "1", "llm_name": "user_tool_synthetic_skill",
        "display_name": "Owned Skill", "description": "Actual managed AgentRunner child, not a Skill file read.",
        "input_schema": async_input_schema(INPUT), "output_schema": async_output_schema(OUTPUT),
        "binding": {"kind": "skill", "ref_id": "synthetic_skill", "version": "1",
            "material_path": "materials/skill/SKILL.md"}}
    created = graph.call("beichen_tools_create_package", {"definition": definition,
        "materials": [{"attachment_id": attachment.attachment_id, "destination": "materials/skill", "format": "zip_tree"}],
        "required_paths": [f"materials/skill/{name}" for name in tree]}, graph.context(attached))
    draft_id = created.output["candidate_id"]
    inspected = graph.call("beichen_tools_inspect_package", {"candidate_id": draft_id})
    proposal = inspected.output["binding_preparation"]
    assert proposal["state"] == "ready" and proposal["owner_pin"]["material_count"] == 2
    assert inspected.output["binding"]["definition_hash"] is None
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft_id})
    assert prepared.output["candidate_id"] != draft_id and not prepared.output["auto_registered"]
    assert prepared.output["binding"]["definition_hash"] == proposal["definition_hash"]
    assert graph.call("beichen_tools_inspect_package", {"candidate_id": draft_id}).output["binding"]["definition_hash"] is None
    definition = prepared.output["definition"]
    registered = graph.call("beichen_tools_register_package", {"candidate_id": prepared.output["candidate_id"]})
    assert registered.output["catalog_loaded"]
    skill_binding, skill_hash = definition["binding"], registered.output["binding_hash"]
    graph.describe("user.tools.synthetic_skill")
    child = _body("synthetic.child", [_node("skill", "skill", skill_binding, {"context_key": "value"}, binding_hash=skill_hash)])
    child_candidate = graph.call("beichen_sequence_create_protocol", {"definition": child}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": child_candidate})
    child_pin = graph.describe("synthetic.child", "ability_protocol")["definition"]["content_pin"]
    promoted = {**definition, "package_id": "user.tools.synthetic_protocol", "llm_name": "user_tool_synthetic_protocol",
        "display_name": "Owned Protocol", "binding": {"kind": "protocol", **child_pin}}
    promoted_candidate = graph.call("beichen_tools_create_package", {"definition": promoted}).output["candidate_id"]
    graph.call("beichen_tools_register_package", {"candidate_id": promoted_candidate})
    graph.describe("user.tools.synthetic_skill")
    graph.describe("user.tools.synthetic_protocol")
    graph.describe("synthetic.child", "ability_protocol")
    catalog = graph.context().catalog_snapshot
    public_pins = {item.capability_id: item.definition_hash for item in catalog.capabilities}
    reference = lambda identifier: {"kind": "tool", "ref_id": identifier, "definition_hash": public_pins[identifier]}
    output = lambda identifier: {"node_output": {"node_id": identifier, "path": ["sum"]}}
    outer = _body("synthetic.outer", [
        _node("direct_skill", "skill", skill_binding, {"context_key": "value"}, binding_hash=skill_hash),
        _node("promoted_skill", "tool", reference("user.tools.synthetic_skill"), output("direct_skill")),
        _node("direct_protocol", "protocol", promoted["binding"], output("promoted_skill")),
        _node("promoted_protocol", "tool", reference("user.tools.synthetic_protocol"), output("direct_protocol")),
    ])
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": outer}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    gateway = _GraphGateway(graph)
    runner = AgentRunner(prompt_manager=PromptManager(persona_store=graph.persona, tool_navigation_provider=graph.registry,
        sequence_protocol_provider=graph.protocols, disclosure_repository=graph.state.capability_disclosures),
        gateway=gateway, capability_executor=graph.executor, recorder=graph.recorder,
        session_repository=graph.state.agent_sessions, budget_controller=graph.budget,
        config=AgentConfig(max_model_invocations=40, max_active_seconds=30),
        model_invocation_timeout_seconds=2, default_tool_timeout_seconds=5,
        allow_legacy_unprojected_input=True, allow_legacy_event_model_route=True)
    runtime = BeichenHubRuntime(processor=runner, repository=graph.state.run_repository,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005), recorder=graph.recorder,
        logical_work_threads=graph.state.logical_work_threads,
        terminal_run_observer=graph.state.logical_work_threads.settle_managed_child_run_if_terminal)
    graph.box["runtime"] = runtime
    failed_suspensions = []
    if fault is not None:
        journal = graph.sequence.invocation_journal
        original_suspend = journal.suspend
        original_finish = journal.finish

        def suspend(invocation_id, checkpoint):
            if checkpoint["protocol_pin"]["ref_id"] != "synthetic.outer":
                return original_suspend(invocation_id, checkpoint)
            failed_suspensions.append(invocation_id)
            if fault == "checkpoint_bound":
                return original_suspend(invocation_id, {
                    **checkpoint, "context": {**checkpoint["context"], "padding": "x" * 1_048_576},
                })
            raise OSError("injected checkpoint write failure")

        def finish(invocation_id, *, status, output_hash=None):
            if fault == "suspend_and_finish" and invocation_id in failed_suspensions:
                assert status == "recovery_blocked"
                raise OSError("injected secondary journal failure")
            return original_finish(invocation_id, status=status, output_hash=output_hash)

        monkeypatch.setattr(journal, "suspend", suspend)
        monkeypatch.setattr(journal, "finish", finish)
    runtime.start()
    submitted = runtime.submit_event(graph.event)
    terminal_status = _wait_graph_terminal(graph.state, submitted.run_id)
    record = graph.state.run_repository.get(submitted.run_id)
    if fault is not None:
        assert terminal_status == HubRunStatus.FAILED, graph.recorder.errors
        assert len(failed_suspensions) == 1
        assert len(record.managed_child_run_ids) == 1
        child_id = record.managed_child_run_ids[0]
        child = graph.state.run_repository.get(child_id)
        assert child.managed_child_binding.request.parent_protocol_invocation_id == failed_suspensions[0]
        public_results = [item for item in graph.recorder.results if item.run_id == submitted.run_id
                          and item.capability_id == "beichen.sequence.run_protocol"]
        assert len(public_results) == 1
        public = public_results[0]
        assert public.status == ToolExecutionStatus.UNCERTAIN
        assert public.error_code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
        assert public.protocol_continuation is None
        assert public.output["protocol_invocation_id"] == failed_suspensions[0]
        assert public.output["reason_code"] == "protocol_child_checkpoint_unavailable"
        assert public.output["node_id"] == "direct_skill"
        assert "child_receipt" not in public.output
        persisted = graph.state.tool_executions.lookup_by_identity(public.run_id, public.tool_call_id)
        assert persisted == public
        reopened = SQLiteProtocolInvocationJournal(graph.journal_path)
        invocation = reopened.read(failed_suspensions[0])
        assert invocation["status"] == ("running" if fault == "suspend_and_finish" else "recovery_blocked")
        admissions = [item["receipt"]["admission"] for item in json.loads(invocation["node_receipts_json"])
                      if item["status"] == "awaiting_child"]
        assert [item["child_run_id"] for item in admissions] == [child_id]
        assert admissions[0]["parent_execution_id"] == public.execution_id
        with pytest.raises(ValueError, match="no resumable child checkpoint"):
            reopened.checkpoint(failed_suspensions[0])
        account_id = graph.state._database.read_one("SELECT account_id FROM responsibility_budget_accounts")["account_id"]
        reservations, _ = graph.state.responsibilities.list_budget_reservations(account_id)
        assert any(reservation.run_id == submitted.run_id
                   and reservation.status == BudgetReservationState.UNCERTAIN
                   and reservation.requested[BudgetDimension.TOOL_CALLS] == 1
                   for reservation in reservations if BudgetDimension.TOOL_CALLS in reservation.requested)
        return
    assert terminal_status == HubRunStatus.COMPLETED, graph.recorder.errors
    assert len(record.managed_child_run_ids) == 4
    assert graph.left.values == [3] * 4 and graph.right.values == [5] * 4
    assert all(context.budget_owner_run_id == submitted.run_id for context in (*graph.left.contexts, *graph.right.contexts))
    public_results = [item for item in graph.recorder.results if item.run_id == submitted.run_id
                      and item.capability_id == "beichen.sequence.run_protocol"]
    assert len(public_results) == 5 and len({item.execution_id for item in public_results}) == 5
    assert all(item.output["status"] == "awaiting_child" and item.protocol_continuation is not None for item in public_results[:-1])
    assert public_results[-1].protocol_continuation is None and public_results[-1].output["output"] == {"sum": 8}
    assert len({item.output["protocol_invocation_id"] for item in public_results}) == 1
    assert gateway.counts[submitted.run_id] == 7 and all(count == 3 for run_id, count in gateway.counts.items() if run_id != submitted.run_id)
    assert graph.state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_accounts")["n"] == 1
    assert graph.state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_grants")["n"] == 1
    assert graph.state._database.read_one("SELECT COUNT(*) AS n FROM responsibility_budget_renewals")["n"] == 0
    account_id = graph.state._database.read_one("SELECT account_id FROM responsibility_budget_accounts")["account_id"]
    consumed = graph.state.responsibilities.get_budget_account(account_id).consumed
    assert consumed[BudgetDimension.MODEL_INVOCATIONS] == 19
    assert consumed[BudgetDimension.TOOL_CALLS] == 29
    sealed = public_results[0].protocol_continuation
    restored = ProtocolToolContinuation.model_validate(sealed.model_dump(mode="json"))
    assert not restored.host_issued
    assert graph.sequence.validate_continuation(restored, graph.owner_contexts[0]).host_issued
    for changes in ({"run_id": new_run_id()}, {"logical_work_thread": LogicalWorkThreadRef()},
                    {"definition_hash": "0" * 64}, {"original_execution_id": new_execution_id()}):
        with pytest.raises(ValueError, match="original owner, caller, pin or child"):
            graph.sequence.validate_continuation(restored.model_copy(update=changes), graph.owner_contexts[0])


def _registered_child(graph):
    graph.describe("fixture.left")
    definition = next(item for item in graph.context().catalog_snapshot.capabilities if item.capability_id == "fixture.left")
    child = _body("synthetic.guard_child", [_node("read", "tool",
        {"kind": "tool", "ref_id": definition.capability_id, "definition_hash": definition.definition_hash},
        {"context_key": "value"})])
    child["nodes"][-1]["metadata"]["argument_bindings"]["sum"]["node_output"]["path"] = ["value"]
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": child}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    pin = graph.protocols.pin(graph.protocols.get(child["protocol_id"]))
    graph.describe(pin.ref_id, "ability_protocol")
    return {"kind": "protocol", "ref_id": pin.ref_id, "version": pin.version, "definition_hash": pin.definition_hash}


def _registered_parent(graph, mode, *, twice=False):
    binding = _registered_child(graph)
    kind = "protocol"
    if mode == "promoted":
        definition = {"package_id": "user.tools.guard_child", "version": "1", "llm_name": "user_tool_guard_child",
            "display_name": "Guard child", "description": "Exact original protocol owner.",
            "input_schema": async_input_schema(INPUT), "output_schema": async_output_schema(OUTPUT), "binding": binding}
        candidate = graph.call("beichen_tools_create_package", {"definition": definition}).output["candidate_id"]
        graph.call("beichen_tools_register_package", {"candidate_id": candidate})
        graph.describe(definition["package_id"])
        actual = next(item for item in graph.context().catalog_snapshot.capabilities if item.capability_id == definition["package_id"])
        binding, kind = {"kind": "tool", "ref_id": actual.capability_id, "definition_hash": actual.definition_hash}, "tool"
    nodes = [_node("first", kind, binding, {"context_key": "value"})]
    if twice:
        nodes.append(_node("second", kind, binding, {"node_output": {"node_id": "first", "path": ["sum"]}}))
    body = _body("synthetic.guard_parent", nodes)
    body["nodes"][-1]["node_id"] = "parent_done"
    body["bindings"][-1]["to_node"] = "parent_done"
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    return body["protocol_id"]


@pytest.mark.parametrize("mode", ["direct", "promoted"])
@pytest.mark.parametrize("limit", ["steps", "visits"])
def test_direct_and_promoted_protocol_keep_same_original_guard_limit(graph, mode, limit):
    protocol_id = _registered_parent(graph, mode, twice=limit == "visits")
    graph.sequence.guard = ProtocolRuntimeGuard(config=ProtocolRuntimeGuardConfig(
        max_steps=3 if limit == "steps" else 64, max_node_visits=1 if limit == "visits" else 8))
    shared = ProtocolExecutionBudget(state=graph.sequence.guard.initial_state())
    result = graph.sequence.run(protocol_id, {"value": 1},
        owner_context=replace(graph.context(), current_execution_id=new_execution_id()), execution_budget=shared)
    assert result.status == ProtocolRuntimeStatus.FAILED
    assert result.reason_code == ("step_limit" if limit == "steps" else "node_loop")
    assert result.guard_state.step_count == (3 if limit == "steps" else 5)
    assert graph.left.values == [1]
    assert graph.left.contexts[0].protocol_execution_budget is shared


class _HoldLeaf:
    """Test-only admission boundary; the production leaf executes only on resume."""
    def __init__(self, delegate):
        self.delegate, self.admissions, self.budgets = delegate, 0, []

    def dispatch(self, request):
        if request.node.interface_ref.ref_id != "fixture.left":
            return self.delegate.dispatch(request)
        self.budgets.append(request.execution_budget)
        if request.pending_child_receipt is None:
            self.admissions += 1
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.AWAITING_CHILD,
                "fixture_hold", "A synthetic guard-test leaf is suspended before business execution.",
                child_receipt={"receipt_type": "synthetic_guard_hold", "attempt": request.node_attempt})
        assert request.pending_child_receipt == {"receipt_type": "synthetic_guard_hold", "attempt": request.node_attempt}
        return self.delegate.dispatch(replace(request, pending_child_receipt=None))


@pytest.mark.parametrize("mode", ["direct", "promoted"])
def test_durable_resume_rebuilds_consumed_guard_instead_of_fresh_allowance(graph, mode):
    protocol_id = _registered_parent(graph, mode)
    graph.sequence.guard = ProtocolRuntimeGuard(config=ProtocolRuntimeGuardConfig(max_steps=3, max_node_visits=8))
    graph.sequence.stop()
    old_tool = graph.sequence.node_dispatcher._owner_ports[ProtocolNodeType.TOOL]
    held = _HoldLeaf(old_tool)
    graph.sequence.install_node_owner_port(ProtocolNodeType.TOOL, held)
    graph.sequence.start()
    context = replace(graph.context(), current_execution_id=new_execution_id())
    first = graph.sequence.run(protocol_id, {"value": 1}, owner_context=context)
    assert first.status == ProtocolRuntimeStatus.AWAITING_CHILD and first.guard_state.step_count == 2
    assert held.admissions == 1 and not graph.left.values
    continuation = graph.sequence.issue_continuation(first, owner_context=context)
    persisted = graph.sequence.invocation_journal.checkpoint(first.invocation_id)
    graph.sequence.stop()
    rebuilt = ProtocolRuntime(registry=graph.protocols, guard=graph.sequence.guard,
        node_dispatcher=graph.sequence.node_dispatcher,
        invocation_journal=SQLiteProtocolInvocationJournal(graph.journal_path))
    graph.sequence = rebuilt
    graph.protocol.runtime, graph.skill.runtime = rebuilt, rebuilt
    new_tool = CapabilityExecutorNodePort(graph.executor, context_factory=lambda request: request.owner_context,
        argument_resolver=graph.arguments, async_contract_resolver=graph.asynchronous,
        continuation_validator=rebuilt.validate_continuation)
    held.delegate = new_tool
    rebuilt.install_node_owner_port(ProtocolNodeType.TOOL, held)
    rebuilt.start()
    deserialized = ProtocolToolContinuation.model_validate(continuation.model_dump(mode="json"))
    assert not deserialized.host_issued and rebuilt.validate_continuation(deserialized, context).host_issued
    assert rebuilt.invocation_journal.checkpoint(first.invocation_id)["budget"] == persisted["budget"]
    resumed = rebuilt.resume(first.invocation_id, owner_context=replace(context, current_execution_id=new_execution_id()))
    assert resumed.status == ProtocolRuntimeStatus.FAILED and resumed.reason_code == "step_limit"
    assert resumed.guard_state.step_count == 3 and resumed.guard_state.started_at == first.guard_state.started_at
    assert held.admissions == 1 and graph.left.values == [1]
    assert held.budgets[0] is not held.budgets[1]
    assert graph.left.contexts[0].protocol_execution_budget is held.budgets[1]


def test_same_named_business_json_never_creates_host_continuation(graph):
    graph.describe("fixture.json_only")
    definition = next(item for item in graph.context().catalog_snapshot.capabilities if item.capability_id == "fixture.json_only")
    body = _body("synthetic.json_only", [_node("ordinary", "tool", {
        "kind": "tool", "ref_id": definition.capability_id, "definition_hash": definition.definition_hash},
        {"context_key": "value"})])
    body["metadata"]["output_schema"] = definition.output_schema
    body["nodes"][-1]["metadata"]["argument_bindings"] = {
        field: {"node_output": {"node_id": "ordinary", "path": [field]}}
        for field in definition.output_schema["required"]
    }
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    result = graph.sequence.run(body["protocol_id"], {"value": 1},
        owner_context=replace(graph.context(), current_execution_id=new_execution_id()))
    assert result.status == ProtocolRuntimeStatus.COMPLETED and result.output["status"] == "awaiting_child"
    leaf = next(item for item in graph.recorder.results if item.capability_id == "fixture.json_only")
    assert leaf.protocol_continuation is None
    with pytest.raises(ValueError, match="no resumable child checkpoint"):
        graph.sequence.invocation_journal.checkpoint(result.invocation_id)


@pytest.mark.parametrize("graph", [True], indirect=True)
def test_promoted_partial_cancellation_keeps_legacy_schema_receipts_and_consumed_budget(graph, monkeypatch):
    from jsonschema import Draft202012Validator
    from .test_responsibility_budget import register_run

    protocol_id = _registered_parent(graph, "promoted")
    event, run_id = register_run(graph.state, "partial:promoted")
    original_context = graph.context(event)
    context = replace(original_context, run_id=run_id, current_execution_id=new_execution_id(),
        caller_binding=original_context.caller_binding.model_copy(update={"run_id": run_id}))
    cancelled = False
    execute, run = graph.left.execute, graph.sequence.run

    def finish_then_cancel(arguments, owner_context):
        nonlocal cancelled
        result = execute(arguments, owner_context)
        cancelled = True
        return result

    def child_cancellation(identifier, *args, **kwargs):
        if identifier == "synthetic.guard_child":
            kwargs["cancellation_check"] = lambda: cancelled
        return run(identifier, *args, **kwargs)

    monkeypatch.setattr(graph.left, "execute", finish_then_cancel)
    monkeypatch.setattr(graph.sequence, "run", child_cancellation)
    result = graph.sequence.run(protocol_id, {"value": 1}, owner_context=context)
    assert result.status == ProtocolRuntimeStatus.CANCELLED_PARTIAL
    assert result.reason_code == "protocol_cancelled_partial"
    wrapper = next(item for item in graph.recorder.results if item.capability_id == "user.tools.guard_child")
    assert wrapper.status == ToolExecutionStatus.SUCCEEDED
    definition = next(item for item in context.catalog_snapshot.capabilities if item.capability_id == wrapper.capability_id)
    assert definition.output_schema == async_output_schema(OUTPUT)
    assert "cancelled_partial" not in definition.output_schema["properties"]["status"]["enum"]
    Draft202012Validator(definition.output_schema).validate(wrapper.output)
    assert wrapper.output["status"] == "uncertain"
    assert wrapper.output["reason_code"] == "protocol_cancelled_partial"
    assert wrapper.protocol_continuation is None
    assert result.node_receipts[0]["owner_node_receipts"] == wrapper.output["node_receipts"]
    assert graph.left.values == [1]
    account = graph.budget.ensure_segment(run_id).account
    reservations, _ = graph.state.responsibilities.list_budget_reservations(account.account_id)
    assert len(reservations) == 2
    assert all(item.status == BudgetReservationState.SETTLED
               and item.actual[BudgetDimension.TOOL_CALLS] == 1 for item in reservations)
    assert account.consumed[BudgetDimension.TOOL_CALLS] == 2
    with pytest.raises(ValueError, match="no resumable child checkpoint"):
        graph.sequence.resume(result.invocation_id, owner_context=context)
    with pytest.raises(sqlite3.IntegrityError, match="UNIQUE constraint"):
        graph.sequence.run(protocol_id, {"value": 1}, owner_context=context,
                           protocol_invocation_id=result.invocation_id)
    assert graph.left.values == [1]


def test_different_pins_hit_implementation_depth_before_python_recursion(graph):
    from core.beichen_hub.sequence_protocol.runtime import MAX_ACTIVE_PROTOCOL_DEPTH

    binding = _registered_child(graph)
    allowed_id = None
    for depth in range(2, MAX_ACTIVE_PROTOCOL_DEPTH + 2):
        body = _body(f"synthetic.depth_{depth}", [_node("child", "protocol", binding, {"context_key": "value"})])
        candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
        graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
        pin = graph.protocols.pin(graph.protocols.get(body["protocol_id"]))
        graph.describe(pin.ref_id, "ability_protocol")
        binding = {"kind": "protocol", "ref_id": pin.ref_id, "version": pin.version, "definition_hash": pin.definition_hash}
        if depth == MAX_ACTIVE_PROTOCOL_DEPTH:
            allowed_id = body["protocol_id"]
    context = replace(graph.context(), current_execution_id=new_execution_id())
    allowed = graph.sequence.run(allowed_id, {"value": 1}, owner_context=context)
    assert allowed.status == ProtocolRuntimeStatus.COMPLETED and allowed.output == {"sum": 1}
    assert allowed.guard_state.step_count == MAX_ACTIVE_PROTOCOL_DEPTH * 2
    budget = ProtocolExecutionBudget(state=graph.sequence.guard.initial_state())
    rejected = graph.sequence.run(binding["ref_id"], {"value": 2},
        owner_context=replace(context, current_execution_id=new_execution_id()), execution_budget=budget)
    assert rejected.status == ProtocolRuntimeStatus.FAILED and rejected.reason_code == "protocol_depth_limit"
    assert rejected.guard_state.step_count == MAX_ACTIVE_PROTOCOL_DEPTH
    assert graph.left.values == [1] and not budget.active_pins and not budget.step_limits
