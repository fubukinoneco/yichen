"""Complete D2 delivery and lossless raw results under bounded model projection."""
from __future__ import annotations

from copy import deepcopy
from types import SimpleNamespace
import json

import pytest

from core.beichen_hub import (
    AbilityProtocol, CapabilityCatalogSnapshot, CapabilityDefinition, CompositeContextProvider,
    JsonPersonaStateStore, LogicalWorkThreadRef, PromptManager, ProtocolBinding, ProtocolNode,
    ProtocolNodeType, RuntimeStateConfig, RuntimeStateService, ToolCallItem,
    ToolExecutionResult, ToolExecutionStatus, work_mode_scope_key,
)
from core.beichen_hub.agent.messages import (
    TOOL_RESULT_INLINE_MAX_BYTES, _bounded_tool_output, tool_results_to_messages,
)
from core.beichen_hub.capabilities.builtins import (
    _DescribeAbilityProtocolHandler, _DescribeCapabilityHandler, _RunAbilityProtocolHandler,
    _require_complete_definition_budget,
)
from core.beichen_hub.capabilities.config import CapabilitiesConfig
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionOriginKind
from core.beichen_hub.capabilities.registry import CapabilityRegistry
from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider
from core.beichen_hub.contracts import (
    ControlMode, ModelInvocationBinding, new_execution_id, new_invocation_id, new_run_id, utc_now,
)
from core.beichen_hub.contracts.capability import COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES
from core.beichen_hub.errors import HUB_CAPABILITY_RESULT_TOO_LARGE, HubRuntimeError
from core.beichen_hub.sequence_protocol import guidance_reader
from core.beichen_hub.sequence_protocol.dispatcher import (
    ProtocolNodeDispatcher, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus,
)
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry, StaticAbilityProtocolProvider
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime

from .runtime_factories import message_event


def _size(value):
    return guidance_reader.guidance_output_size_bytes(value)


def _protocol(instruction="", *, node_count=1):
    return AbilityProtocol(protocol_id="fixture.budget", protocol_name="Budget fixture", version="1",
        description="Complete definition budget fixture.",
        entry_node="node_0", nodes=[ProtocolNode(node_id=f"node_{index}", node_type=ProtocolNodeType.OUTPUT,
            title="Done", instruction=instruction[index * 8192:(index + 1) * 8192])
            for index in range(node_count)])


@pytest.fixture
def disclosure(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    mode = persona.resolve_work_mode(work_mode_scope_key(message_event("sequence:output-budget")))
    adapter = CapabilityDefinition(capability_id="beichen.sequence.run_protocol",
        llm_name="beichen_sequence_run_protocol", description="Run an exactly disclosed protocol.",
        input_schema={"type": "object", "properties": {"protocol_id": {"type": "string"}},
            "required": ["protocol_id"], "additionalProperties": False})

    def context(leaf=None):
        catalog = CapabilityCatalogSnapshot.create(generation=1, work_mode_id=mode.definition.mode_id,
            control_mode=ControlMode.PROJECT, capabilities=[adapter, *([leaf] if leaf else [])],
            provider_capability_ids=[])
        return SimpleNamespace(catalog_snapshot=catalog, work_mode=mode, control_mode=ControlMode.PROJECT,
            run_id=new_run_id(), invocation_id=new_invocation_id(), logical_work_thread=LogicalWorkThreadRef(),
            root_event=None)

    try:
        yield SimpleNamespace(state=state, persona=persona, context=context)
    finally:
        state.stop()


def _eligible(disclosure, context, **overrides):
    args = dict(run_id=context.run_id, logical_work_thread=context.logical_work_thread,
        work_mode_id=context.work_mode.definition.mode_id, control_mode=context.control_mode,
        catalog_generation=context.catalog_snapshot.generation, catalog_hash=context.catalog_snapshot.catalog_hash)
    return disclosure.state.capability_disclosures.list_eligible_definition_receipts(**(args | overrides))


def _promote(disclosure, context):
    invocation = new_invocation_id()
    manager = PromptManager(persona_store=disclosure.persona, context_retriever=CompositeContextProvider(),
        disclosure_repository=disclosure.state.capability_disclosures)
    catalog = manager._bind_d3_provider_tools(catalog=context.catalog_snapshot, run_id=context.run_id,
        invocation_id=invocation, logical_work_thread=context.logical_work_thread, work_mode=context.work_mode,
        control_mode=context.control_mode, model_binding=ModelInvocationBinding(channel_id="fixture",
            model_id="inert", configuration_revision=1), enabled=True, runtime_generation=1)
    return catalog, invocation


def test_oversized_tool_and_protocol_do_not_issue_d2_or_promote_d3(disclosure):
    leaf = CapabilityDefinition(capability_id="fixture.large_tool", llm_name="fixture_large_tool",
        description="Large schema", input_schema={"type": "object", "properties": {
            "text": {"type": "string", "description": "A" * COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES}}})
    context = disclosure.context(leaf)
    protocol = _protocol("\u4e2d" * (COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES // 3), node_count=6)
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("fixture", (protocol,)),))
    registry.start()
    try:
        handler = _DescribeCapabilityHandler(registry, disclosure.state.capability_disclosures)
        for arguments in ({"name": leaf.capability_id},
            {"name": "fixture.budget", "target_kind": "ability_protocol"}):
            with pytest.raises(HubRuntimeError) as denied:
                handler.execute(arguments, context)
            assert denied.value.code == HUB_CAPABILITY_RESULT_TOO_LARGE
            assert denied.value.details["output_bytes"] > COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES
            assert denied.value.details["limit_bytes"] == COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES
        with pytest.raises(HubRuntimeError) as denied:
            _DescribeAbilityProtocolHandler(registry).execute({"protocol_id": "fixture.budget"}, context)
        assert denied.value.code == HUB_CAPABILITY_RESULT_TOO_LARGE
        assert not _eligible(disclosure, context)
        promoted, invocation = _promote(disclosure, context)
        assert not promoted.provider_capability_ids
        for name in (leaf.llm_name, "beichen_sequence_run_protocol"):
            assert disclosure.state.capability_disclosures.lookup_invocation_grant(
                invocation_id=invocation, llm_name=name) is None
    finally:
        registry.stop()


def test_ordinary_protocol_final_wrapper_is_checked_before_d2(disclosure):
    empty = _protocol(node_count=6)
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("empty", (empty,)),))
    registry.start()
    try:
        base = _DescribeAbilityProtocolHandler(registry).execute({"protocol_id": empty.protocol_id}, None)
    finally:
        registry.stop()
    protocol = _protocol("\u4e2d" * ((COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES - _size(base) - 100) // 3),
        node_count=6)
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("padded", (protocol,)),))
    registry.start()
    try:
        direct = _DescribeAbilityProtocolHandler(registry).execute({"protocol_id": protocol.protocol_id}, None)
        assert _model_message(direct, capability_id="beichen.sequence.describe_protocol",
            max_bytes=COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES)["output"] == direct
        context = disclosure.context()
        with pytest.raises(HubRuntimeError) as denied:
            _DescribeCapabilityHandler(registry, disclosure.state.capability_disclosures).execute(
                {"name": protocol.protocol_id, "target_kind": "ability_protocol"}, context)
        assert denied.value.code == HUB_CAPABILITY_RESULT_TOO_LARGE
        assert not _eligible(disclosure, context)
    finally:
        registry.stop()


@pytest.mark.parametrize("target_kind", ["tool", "ability_protocol"])
def test_definition_budget_is_exact_serialized_utf8_including_wrapper(target_kind):
    output = {"target_kind": target_kind, "definition": {"schema": "中\U0001f9ea\\\"\n" * 31}}
    output["definition"]["schema"] += "x" * (131_072 - _size(output))
    assert _size(output) == COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES == 131_072
    _require_complete_definition_budget(output)
    with pytest.raises(HubRuntimeError) as wrapped:
        _require_complete_definition_budget({**output, "extra": True})
    assert wrapped.value.code == HUB_CAPABILITY_RESULT_TOO_LARGE
    assert wrapped.value.details["limit_bytes"] == 131_072


def test_small_definition_promotes_with_original_scope_and_expired_d2_does_not(disclosure, monkeypatch):
    from core.beichen_hub.capabilities import disclosure_repository

    leaf = CapabilityDefinition(capability_id="fixture.small", llm_name="fixture_small", description="Small")
    context = disclosure.context(leaf)
    payload = _DescribeCapabilityHandler(None, disclosure.state.capability_disclosures).execute(
        {"name": leaf.capability_id}, context)
    assert _bounded_tool_output(payload) is payload
    receipt, = _eligible(disclosure, context)
    assert (receipt.expires_at - receipt.issued_at).total_seconds() == 300
    assert not _eligible(disclosure, context, run_id=new_run_id())
    promoted, invocation = _promote(disclosure, context)
    assert leaf.capability_id in promoted.provider_capability_ids
    assert disclosure.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=invocation, llm_name=leaf.llm_name) is not None
    monkeypatch.setattr(disclosure_repository, "utc_now", lambda: receipt.expires_at)
    assert not _eligible(disclosure, context)
    expired, invocation = _promote(disclosure, context)
    assert not expired.provider_capability_ids
    assert disclosure.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=invocation, llm_name=leaf.llm_name) is None


def test_legacy_oversized_protocol_d2_cannot_promote_after_its_original_ttl(disclosure, monkeypatch):
    from core.beichen_hub.capabilities import disclosure_repository

    protocol = _protocol("中" * 8192)
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("legacy", (protocol,)),))
    registry.start()
    try:
        context = disclosure.context()
        # Simulate a receipt previously issued without the new delivery-budget check.
        receipt = disclosure.state.capability_disclosures.issue_protocol_receipt(
            protocol_id=protocol.protocol_id, protocol_pin=registry.pin(protocol),
            catalog_generation=context.catalog_snapshot.generation, catalog_hash=context.catalog_snapshot.catalog_hash,
            work_mode=context.work_mode, control_mode=context.control_mode, run_id=context.run_id,
            invocation_id=context.invocation_id, logical_work_thread=context.logical_work_thread)
        assert (receipt.expires_at - receipt.issued_at).total_seconds() == 300
        monkeypatch.setattr(disclosure_repository, "utc_now", lambda: receipt.expires_at)
        assert not _eligible(disclosure, context)
        promoted, invocation = _promote(disclosure, context)
        assert not promoted.provider_capability_ids
        assert disclosure.state.capability_disclosures.lookup_invocation_grant(
            invocation_id=invocation, llm_name="beichen_sequence_run_protocol") is None
    finally:
        registry.stop()


def _model_message(output, *, capability_id="beichen.sequence.run_protocol", status=ToolExecutionStatus.SUCCEEDED,
    max_bytes=TOOL_RESULT_INLINE_MAX_BYTES):
    call = ToolCallItem(tool_name=capability_id.replace(".", "_"), provider_call_id="provider-fixture", arguments={})
    result = ToolExecutionResult(execution_id=new_execution_id(), run_id=new_run_id(), invocation_id=new_invocation_id(),
        tool_call_id=call.tool_call_id, provider_call_id=call.provider_call_id, item_index=0,
        capability_id=capability_id, llm_name=call.tool_name, status=status, output=output,
        result_bytes=_size(output), catalog_generation=1, catalog_hash="0" * 64, started_at=utc_now(), finished_at=utc_now(),
        error_code="fixture.uncertain" if status != ToolExecutionStatus.SUCCEEDED else None,
        error_message="Original execution state" if status != ToolExecutionStatus.SUCCEEDED else None)
    original = result.model_dump(mode="json")
    first = tool_results_to_messages([call], [result])[0]
    assert first == tool_results_to_messages([call], [result])[0]
    assert result.model_dump(mode="json") == original
    payload = json.loads(first.content[0].text)
    assert _size(payload["output"]) <= max_bytes
    return payload


def test_xingshi_write_definition_reaches_the_model_and_can_be_promoted(disclosure):
    registry = CapabilityRegistry(persona_store=disclosure.persona,
        providers=(YichenGatewayCapabilityProvider(object()),))
    leaf = next(item.definition for item in registry._load_registrations(CapabilitiesConfig())
        if item.definition.llm_name == "xingshi_mutate_business")
    context = disclosure.context(leaf)
    output = _DescribeCapabilityHandler(None, disclosure.state.capability_disclosures).execute(
        {"name": leaf.llm_name}, context)
    assert 24 * 1024 < _size(output) <= COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES
    assert _model_message(output, capability_id="beichen.describe_capability",
        max_bytes=COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES)["output"] == output
    receipt, = _eligible(disclosure, context)
    assert receipt.target_id == leaf.capability_id
    promoted, _ = _promote(disclosure, context)
    assert leaf.capability_id in promoted.provider_capability_ids


def test_large_complete_protocol_and_tool_definitions_use_only_their_own_delivery_budget(disclosure):
    body = "x" * TOOL_RESULT_INLINE_MAX_BYTES
    leaf = CapabilityDefinition(capability_id="fixture.large", llm_name="fixture_large", description="Large",
        input_schema={"type": "object", "properties": {"text": {"type": "string", "description": body}}})
    context = disclosure.context(leaf)
    protocol = _protocol("\u4e2d" * (TOOL_RESULT_INLINE_MAX_BYTES // 3), node_count=3)
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("fixture", (protocol,)),))
    registry.start()
    try:
        describe = _DescribeCapabilityHandler(registry, disclosure.state.capability_disclosures)
        for args in ({"name": leaf.llm_name}, {"name": protocol.protocol_id, "target_kind": "ability_protocol"}):
            output = describe.execute(args, context)
            assert _size(output) > TOOL_RESULT_INLINE_MAX_BYTES
            assert _model_message(output, capability_id="beichen.describe_capability",
                max_bytes=COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES)["output"] == output
            assert _model_message(output, capability_id="fixture.other_tool")["output"]["truncated"] is True
            assert _model_message(output, capability_id="beichen.describe_capability",
                status=ToolExecutionStatus.UNCERTAIN)["output"]["truncated"] is True
        assert {receipt.target_id for receipt in _eligible(disclosure, context)} == {leaf.capability_id, protocol.protocol_id}
    finally:
        registry.stop()


def test_actual_protocol_final_result_survives_duplicated_steps_without_changing_raw_effect():
    marker = "MIDDLE_BUSINESS_VALUE"
    document = "A" * 20000 + marker + "B" * 20000

    class FixtureOwner:
        def dispatch(self, request):
            return ProtocolNodeDispatchResult(status=ProtocolNodeDispatchStatus.COMPLETED, reason_code="fixture",
                message="Local inert fixture", output={"document": document}, child_receipt={"fixture": True})

    protocol = AbilityProtocol(protocol_id="fixture.output", protocol_name="Output", entry_node="source",
        description="Isolated result projection fixture.",
        nodes=[ProtocolNode(node_id="source", node_type=ProtocolNodeType.LLM_STEP, title="Source"),
            ProtocolNode(node_id="done", node_type=ProtocolNodeType.OUTPUT, title="Done")],
        bindings=[ProtocolBinding(from_node="source", to_node="done")])
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("fixture", (protocol,)),))
    registry.start()
    runtime = ProtocolRuntime(registry=registry,
        node_dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.LLM_STEP: FixtureOwner()}))
    runtime.start()
    try:
        context = SimpleNamespace(run_id=new_run_id(), invocation_id=new_invocation_id(), event_id="fixture",
            runtime_generation=1, logical_work_thread=None, is_cancelled=lambda: False,
            execution_caller_binding=lambda: SimpleNamespace(origin_kind=ToolExecutionOriginKind.LEGACY))
        outcome = _RunAbilityProtocolHandler(runtime).execute({"protocol_id": protocol.protocol_id}, context)
        original, receipt = deepcopy(outcome.output), outcome.effect_receipt.model_dump(mode="json")
        assert _size(outcome.output["output"]) < TOOL_RESULT_INLINE_MAX_BYTES < _size(outcome.output)
        assert json.dumps(outcome.output).count(marker) == 2
        model = _model_message(outcome.output)
        assert model["status"] == "succeeded" and model["output"]["status"] == "completed"
        assert model["output"]["output"] == {"document": document}
        assert model["output"]["step_outputs_omitted"] is True
        assert json.dumps(model).count(marker) == 1
        assert outcome.output == original and outcome.effect_receipt.model_dump(mode="json") == receipt
    finally:
        runtime.stop()
        registry.stop()


@pytest.mark.parametrize("protocol_status,tool_status", [
    ("completed", ToolExecutionStatus.SUCCEEDED), ("awaiting_child", ToolExecutionStatus.SUCCEEDED),
    ("uncertain", ToolExecutionStatus.UNCERTAIN), ("cancelled_partial", ToolExecutionStatus.UNCERTAIN),
])
def test_large_projection_preserves_protocol_and_tool_states(protocol_status, tool_status):
    protocol = {"protocol_id": "fixture.output", "status": protocol_status,
        "message": "Original protocol state", "reason_code": "original_reason",
        "steps": [{"title": "Source", "status": "completed", "output": {"body": "中" * 25000}}]}
    if protocol_status == "completed":
        protocol["output"] = {"document": "中" * 25000}
    output = {"protocol_result": protocol} if tool_status == ToolExecutionStatus.UNCERTAIN else protocol
    original = deepcopy(output)
    model = _model_message(output, status=tool_status)
    projected = model["output"]["protocol_result"] if tool_status == ToolExecutionStatus.UNCERTAIN else model["output"]
    assert model["status"] == tool_status.value and projected["status"] == protocol_status
    assert projected["reason_code"] == "original_reason"
    assert projected["message"] == "Original protocol state"
    if protocol_status == "completed":
        assert projected["output"]["truncated"] is True
        assert "不要仅为补读而重复执行" in projected["output"]["summary"]
    else:
        assert "output" not in projected
    assert output == original


def test_many_steps_do_not_crowd_out_a_small_complete_final_output():
    output = {"protocol_id": "fixture.output", "status": "completed", "output": {"answer": 42},
        "steps": [{"title": "A" * 128, "status": "completed"}] * 4096}
    model = _model_message(output)
    assert model["output"]["output"] == {"answer": 42}
    assert model["output"]["step_summary"] == {"count": 4096, "status_counts": {"completed": 4096}}


def test_other_tools_are_not_reinterpreted_as_protocol_results():
    output = {"protocol_id": "fixture.output", "status": "completed", "output": {"answer": 42},
        "steps": [{"title": "Source", "status": "completed", "output": "A" * TOOL_RESULT_INLINE_MAX_BYTES}]}
    model = _model_message(output, capability_id="fixture.other_tool")
    assert model["output"] == _bounded_tool_output(output)
    assert model["output"]["truncated"] is True


@pytest.mark.parametrize("character", ["中", "\U0001f9ea", "\\\"\n"])
def test_truncated_projection_stays_inside_its_utf8_json_budget(character):
    output = {"document": character * 30000}
    for budget in (1024, TOOL_RESULT_INLINE_MAX_BYTES):
        bounded = _bounded_tool_output(output, max_bytes=budget)
        assert bounded["truncated"] is True and _size(bounded) <= budget
