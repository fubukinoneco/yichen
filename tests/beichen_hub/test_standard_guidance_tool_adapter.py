"""Foundation adapters keep cold reading separate from complete D2 disclosure."""
from __future__ import annotations

import pytest

from core.beichen_hub.capabilities.builtins import (
    _DescribeAbilityProtocolHandler, _DescribeCapabilityHandler, _protocol_model_dump,
)
from core.beichen_hub.contracts import AbilityProtocol, CapabilitySideEffect
from core.beichen_hub.contracts.capability import COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES
from core.beichen_hub.errors import HUB_CAPABILITY_RESULT_TOO_LARGE, HubRuntimeError
from core.beichen_hub.sequence_protocol.guidance import STANDARD_GUIDE_IDS
from core.beichen_hub.sequence_protocol.guidance_reader import (
    GUIDANCE_OUTPUT_MAX_BYTES, StandardGuidanceReader, guidance_output_size_bytes,
)
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry, StaticAbilityProtocolProvider

from .test_sequence_owned_async import graph  # noqa: F401


def _protocol(identifier, instruction=""):
    return AbilityProtocol.model_validate({"protocol_id": identifier, "protocol_name": "Full static fixture",
        "version": "1", "description": "Final wrapper budget fixture", "entry_node": "done",
        "nodes": [{"node_id": "done", "node_type": "output", "title": "Done", "instruction": instruction}]})


def test_registered_cold_guide_tool_returns_exact_bounded_reader_output_without_d2(graph):
    context = graph.context()
    definition = next(item for item in context.catalog_snapshot.capabilities if item.capability_id == "beichen.sequence.read_guide")
    assert definition.foundational and definition.side_effect == CapabilitySideEffect.READ
    assert definition.canonical_action_ref is None and definition.capability_id in context.catalog_snapshot.provider_capability_ids
    result = graph.call(definition.llm_name, {"guide_id": STANDARD_GUIDE_IDS[0], "purpose": "index"}, context)
    assert result.output == StandardGuidanceReader().read(STANDARD_GUIDE_IDS[0], "index")
    assert guidance_output_size_bytes(result.output) <= GUIDANCE_OUTPUT_MAX_BYTES
    assert set(result.output) == set(definition.output_schema["required"])
    receipts = graph.state.capability_disclosures.list_eligible_definition_receipts(run_id=context.run_id,
        logical_work_thread=context.logical_work_thread, work_mode_id=context.work_mode.definition.mode_id,
        control_mode=context.control_mode, catalog_generation=context.catalog_snapshot.generation,
        catalog_hash=context.catalog_snapshot.catalog_hash)
    assert not any(item.target_id == STANDARD_GUIDE_IDS[0] for item in receipts)


def test_full_guide_wrapper_is_budgeted_before_complete_protocol_receipt(graph):
    identifier = STANDARD_GUIDE_IDS[0]
    empty = _protocol(identifier)
    text_bytes = GUIDANCE_OUTPUT_MAX_BYTES - guidance_output_size_bytes(_protocol_model_dump(empty)) - 100
    protocol = _protocol(identifier, "\u4e2d" * (text_bytes // 3))
    original = _protocol_model_dump(protocol)
    assert guidance_output_size_bytes(original) <= GUIDANCE_OUTPUT_MAX_BYTES
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("synthetic_full_guide", (protocol,)),))
    registry.start()
    try:
        assert _DescribeAbilityProtocolHandler(registry).execute({"protocol_id": identifier}, None) == original
        context = graph.context()
        with pytest.raises(HubRuntimeError) as denied:
            _DescribeCapabilityHandler(registry, graph.state.capability_disclosures).execute(
                {"name": identifier, "target_kind": "ability_protocol"}, context)
        assert denied.value.code == "guidance_output_too_large"
        assert "beichen_sequence_read_guide" in denied.value.message
        assert denied.value.details["output_bytes"] > GUIDANCE_OUTPUT_MAX_BYTES
        receipts = graph.state.capability_disclosures.list_eligible_definition_receipts(run_id=context.run_id,
            logical_work_thread=context.logical_work_thread, work_mode_id=context.work_mode.definition.mode_id,
            control_mode=context.control_mode, catalog_generation=context.catalog_snapshot.generation,
            catalog_hash=context.catalog_snapshot.catalog_hash)
        assert not any(item.target_id == identifier for item in receipts)
        assert registry.get(identifier).model_dump(mode="json") == protocol.model_dump(mode="json")
    finally:
        registry.stop()


def test_direct_complete_definition_budget_rejects_guides_and_ordinary_protocols_without_rewriting():
    guide = _protocol(STANDARD_GUIDE_IDS[0], "\u4e2d" * 8192)
    ordinary = _protocol("synthetic.ordinary_full").model_copy(update={
        "metadata": {"protocol_markdown": "x" * COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES},
    })
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("synthetic_full", (guide, ordinary)),))
    registry.start()
    try:
        handler = _DescribeAbilityProtocolHandler(registry)
        with pytest.raises(HubRuntimeError) as denied:
            handler.execute({"protocol_id": guide.protocol_id}, None)
        assert denied.value.code == "guidance_output_too_large" and "beichen_sequence_read_guide" in denied.value.message
        with pytest.raises(HubRuntimeError) as denied:
            handler.execute({"protocol_id": ordinary.protocol_id}, None)
        assert denied.value.code == HUB_CAPABILITY_RESULT_TOO_LARGE
        assert registry.get(ordinary.protocol_id).model_dump(mode="json") == ordinary.model_dump(mode="json")
    finally:
        registry.stop()
