"""Exact public protocol admission; deterministic source tests, no model calls."""
from __future__ import annotations

import hashlib
import json
from copy import deepcopy
from dataclasses import replace

import pytest

from core.beichen_hub import ToolCallItem
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionOriginKind
from core.beichen_hub.contracts import (
    CapabilityDefinition,
    CapabilityInvocationTarget,
    CapabilityProtocolInvocationProjection,
    CapabilityProtocolInvocationTarget,
    ControlMode,
    LogicalWorkThreadRef,
    ToolExecutionStatus,
    new_execution_id,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.contracts.capability import ProtocolVersionPin as ContractProtocolPin
from core.beichen_hub.contracts.capability import build_protocol_invocation_projection
from core.beichen_hub.errors import HUB_SEQUENCE_PROTOCOL_UNKNOWN, HubRuntimeError
from core.beichen_hub.sequence_protocol.protocol_pin import ProtocolVersionPin

from .test_protocol_grant_binding import ADAPTER_ID, ADAPTER_NAME, BROWSER, case  # noqa: F401
from .test_sequence_owned_async import graph  # noqa: F401
from .test_sequence_public_author_lifecycle import _invoke, _parent, _register_read_protocol


def _update(graph, body, *, result=99):
    changed = deepcopy(body)
    changed["version"] = "2"
    changed["nodes"][-1]["metadata"]["argument_bindings"]["sum"] = {"literal": result}
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": changed}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate, "expected_revision": 1})
    return changed


def _public_target(context, protocol_id):
    projection = context.invocation_grants[ADAPTER_NAME].invocation_projection
    assert isinstance(projection, CapabilityProtocolInvocationProjection)
    return next(target for target in projection.protocol_targets if target.protocol_id == protocol_id)


def test_public_d2_pin_is_persisted_and_fresh_disclosure_selects_changed_head(graph):
    body, _ = _register_read_protocol(graph, "synthetic.exact_public")
    description = graph.describe(body["protocol_id"], "ability_protocol")
    old_context = graph.context()
    old_target = _public_target(old_context, body["protocol_id"])
    assert old_target.protocol_pin.model_dump(mode="json") == description["definition"]["content_pin"]
    row = graph.state._database.read_one(
        "SELECT invocation_target_json, invocation_target_sha256 FROM capability_definition_receipts WHERE receipt_id=?",
        (old_target.definition_receipt_id,),
    )
    assert json.loads(row["invocation_target_json"]) == old_target.protocol_pin.model_dump(mode="json")
    assert row["invocation_target_sha256"] == hashlib.sha256(row["invocation_target_json"].encode()).hexdigest()
    _update(graph, body)
    # Protocol display-name disclosure resolves to the stable ID and current pin.
    description = graph.describe(body["protocol_name"].upper(), "ability_protocol")
    fresh_context = graph.context()
    new_target = _public_target(fresh_context, body["protocol_id"])
    assert new_target.protocol_pin.version == "2" and new_target.protocol_pin != old_target.protocol_pin
    assert new_target.protocol_pin.model_dump(mode="json") == description["definition"]["content_pin"]
    with pytest.raises(HubRuntimeError, match="disclose its current exact version"):
        graph.protocols.get_current_exact(new_target.protocol_pin.model_copy(
            update={"definition_hash": old_target.protocol_pin.definition_hash}))
    actual = _invoke(graph, ADAPTER_NAME, {"protocol_id": body["protocol_id"], "input": {"value": 7}}, fresh_context)
    assert actual.status == ToolExecutionStatus.SUCCEEDED and actual.output["output"] == {"sum": 99}
    assert graph.left.values == [7]
    rejected = _invoke(graph, ADAPTER_NAME, {"protocol_id": body["protocol_id"], "input": {"value": 8}}, old_context)
    assert rejected.status == ToolExecutionStatus.FAILED and rejected.error_code == HUB_SEQUENCE_PROTOCOL_UNKNOWN
    assert "disclose" in rejected.error_message.casefold() and graph.left.values == [7]
    assert graph.protocols.read_accepted(old_target.protocol_pin).version == "1"


def test_unpinned_legacy_d2_remains_readable_but_cannot_be_promoted(case):
    receipt = case.issue(BROWSER, protocol_pin=None)
    eligible = case.state.capability_disclosures.list_eligible_definition_receipts(
        run_id=case.run_id, logical_work_thread=case.thread, work_mode_id=case.work_mode.definition.mode_id,
        control_mode=ControlMode.PROJECT, catalog_generation=case.catalog.generation, catalog_hash=case.catalog.catalog_hash,
    )
    assert eligible == (receipt,) and eligible[0].protocol_pin is None
    frozen = case.freeze()
    assert ADAPTER_ID not in frozen.capability_catalog.provider_capability_ids
    with pytest.raises(HubRuntimeError, match="exact content-pinned D2"):
        case.state.capability_disclosures.issue_invocation_grant(
            receipt_id=receipt.receipt_id, invocation_id=new_invocation_id(), provider_id="channel-a",
            model_id="model-a", model_generation=11, configuration_revision=3, invocation_definition=case.adapter,
        )
    target = CapabilityProtocolInvocationTarget(protocol_id=BROWSER, definition_receipt_id=receipt.receipt_id)
    assert build_protocol_invocation_projection(definition=case.adapter, targets=[target]) is None
    assert case.state._database.read_one("SELECT COUNT(*) AS count FROM capability_invocation_grants")["count"] == 0


def test_pre_pin_d3_remains_decodable_but_cannot_be_reused(case):
    case.issue(BROWSER)
    frozen = case.freeze()
    grant = case.state.capability_disclosures.lookup_invocation_grant(invocation_id=frozen.invocation_id, llm_name=ADAPTER_NAME)
    legacy = grant.invocation_projection.model_dump(mode="json")
    for target in legacy["protocol_targets"]:
        target.pop("protocol_pin")
    raw = json.dumps(legacy, sort_keys=True, separators=(",", ":"))
    with case.state._database.transaction() as connection:
        connection.execute(
            "UPDATE capability_invocation_grants SET invocation_projection_json=?, invocation_projection_sha256=? WHERE grant_id=?",
            (raw, hashlib.sha256(raw.encode()).hexdigest(), grant.grant_id),
        )
    historical = case.state.capability_disclosures.lookup_invocation_grant(invocation_id=frozen.invocation_id, llm_name=ADAPTER_NAME)
    assert historical.grant_id == grant.grant_id and historical.invocation_projection.protocol_targets[0].protocol_pin is None
    assert not case.state.capability_disclosures.protocol_invocation_grant_is_active(historical)
    retried = case.freeze(frozen.invocation_id)
    assert ADAPTER_ID not in retried.capability_catalog.provider_capability_ids
    denied = case.execute(frozen, [ToolCallItem(tool_name=ADAPTER_NAME, arguments={"protocol_id": BROWSER},
        provider_call_id=new_invocation_id())], actual_context=case.context(frozen, grant=historical)).results[0]
    assert denied.status == ToolExecutionStatus.DENIED and not case.handler.calls
    assert case.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=frozen.invocation_id, llm_name=ADAPTER_NAME).used_count == 0


@pytest.mark.parametrize("mutation", [{"version": "fixture-2"}, {"definition_hash": "b" * 64}])
def test_protocol_projection_cannot_substitute_another_content_pin(case, mutation):
    receipt = case.issue(BROWSER)
    target = CapabilityProtocolInvocationTarget(protocol_id=BROWSER, definition_receipt_id=receipt.receipt_id,
        protocol_pin=receipt.protocol_pin.model_copy(update=mutation))
    projection = build_protocol_invocation_projection(definition=case.adapter, targets=[target])
    with pytest.raises(HubRuntimeError, match="not eligible"):
        case.state.capability_disclosures.issue_invocation_grant(
            receipt_id=receipt.receipt_id, invocation_id=new_invocation_id(), provider_id="channel-a",
            model_id="model-a", model_generation=11, configuration_revision=3,
            invocation_definition=case.adapter, invocation_projection=projection,
        )
    assert case.state._database.read_one("SELECT COUNT(*) AS count FROM capability_invocation_grants")["count"] == 0


def test_protocol_d2_pin_uses_the_existing_hash_checked_target_column(case):
    receipt = case.issue(BROWSER)
    with case.state._database.transaction() as connection:
        row = connection.execute("SELECT invocation_target_json FROM capability_definition_receipts WHERE receipt_id=?",
            (receipt.receipt_id,)).fetchone()
        tampered = json.loads(row["invocation_target_json"])
        tampered["version"] = "tampered"
        connection.execute("UPDATE capability_definition_receipts SET invocation_target_json=? WHERE receipt_id=?",
            (json.dumps(tampered), receipt.receipt_id))
    with pytest.raises(HubRuntimeError, match="metadata is corrupt"):
        case.freeze()


def test_pin_type_is_shared_and_typed_tool_target_json_has_no_protocol_fields(case):
    assert ProtocolVersionPin is ContractProtocolPin
    definition = CapabilityDefinition(capability_id="beichen.yichen.invoke_tool", llm_name="yichen_invoke_tool",
        description="Existing typed host invocation.")
    target = CapabilityInvocationTarget(tool_id="yichen.browser.open", definition_hash="b" * 64,
        catalog_generation=7, catalog_hash="c" * 64, input_schema={"type": "object"})
    original_json = json.dumps(target.model_dump(mode="json"), ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    receipt = case.state.capability_disclosures.issue_definition_receipt(
        definition=definition, invocation_target=target, catalog_generation=case.catalog.generation,
        catalog_hash=case.catalog.catalog_hash, work_mode=case.work_mode, control_mode=ControlMode.PROJECT,
        run_id=case.run_id, invocation_id=new_invocation_id(), logical_work_thread=case.thread,
    )
    row = case.state._database.read_one(
        "SELECT invocation_target_json, invocation_target_sha256 FROM capability_definition_receipts WHERE receipt_id=?",
        (receipt.receipt_id,),
    )
    assert row["invocation_target_json"] == original_json
    assert row["invocation_target_sha256"] == hashlib.sha256(original_json.encode()).hexdigest()
    assert "protocol_pin" not in json.loads(original_json) and receipt.protocol_pin is None


def test_unrelated_protocol_reload_preserves_the_same_exact_public_grant(graph):
    body, _ = _register_read_protocol(graph, "synthetic.exact_unchanged")
    graph.describe(body["protocol_id"], "ability_protocol")
    context = graph.context()
    target = _public_target(context, body["protocol_id"])
    generation = graph.protocols.generation
    _register_read_protocol(graph, "synthetic.unrelated_protocol")
    assert graph.protocols.generation > generation
    assert graph.protocols.pin(graph.protocols.get(body["protocol_id"])) == target.protocol_pin
    actual = _invoke(graph, ADAPTER_NAME, {"protocol_id": body["protocol_id"], "input": {"value": 8}}, context)
    assert actual.status == ToolExecutionStatus.SUCCEEDED and actual.output["output"] == {"sum": 8}
    assert graph.left.values == [8]


def test_public_run_executes_the_same_immutable_object_that_passed_current_pin_lookup(graph, monkeypatch):
    body, _ = _register_read_protocol(graph, "synthetic.exact_no_second_lookup")
    graph.describe(body["protocol_id"], "ability_protocol")
    context = graph.context()
    changed = deepcopy(body)
    changed["version"] = "2"
    changed["nodes"][-1]["metadata"]["argument_bindings"]["sum"] = {"literal": 99}
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": changed}).output["candidate_id"]
    original_lookup = graph.protocols.get_current_exact
    looked_up = []

    def lookup_then_change_head(pin):
        protocol = original_lookup(pin)
        looked_up.append(protocol)
        graph.author.register(candidate, 1, replace(graph.context(), current_execution_id=new_execution_id()))
        return protocol

    def no_second_lookup(_):
        raise AssertionError("public admission must not re-resolve its protocol by ID")

    monkeypatch.setattr(graph.protocols, "get_current_exact", lookup_then_change_head)
    monkeypatch.setattr(graph.protocols, "get", no_second_lookup)
    actual = _invoke(graph, ADAPTER_NAME, {"protocol_id": body["protocol_id"], "input": {"value": 6}}, context)
    assert actual.status == ToolExecutionStatus.SUCCEEDED and actual.output["output"] == {"sum": 6}
    assert len(looked_up) == 1 and actual.output["protocol_version"] == looked_up[0].version == "1"
    assert next(item for item in graph.protocols.list_protocols() if item.protocol_id == body["protocol_id"]).version == "2"
    assert graph.left.values == [6]
    assert graph.author.get_version(body["protocol_id"], "2").version == "2"


def test_public_model_legacy_escape_hatch_cannot_start_without_a_disclosed_pin(graph):
    body, _ = _register_read_protocol(graph, "synthetic.exact_no_legacy_start")
    graph.describe(body["protocol_id"], "ability_protocol")
    context = replace(graph.context(), invocation_grants={}, allow_legacy_model_without_invocation_grant=True)
    assert context.execution_caller_binding().origin_kind == ToolExecutionOriginKind.MODEL
    actual = graph.executor.execute_ordered([
        # The migration flag is not protocol target authority.
        ToolCallItem(
            tool_name=ADAPTER_NAME, arguments={"protocol_id": body["protocol_id"], "input": {"value": 6}},
            provider_call_id=new_invocation_id()),
    ], catalog=context.catalog_snapshot, context=context).results[0]
    assert actual.status == ToolExecutionStatus.FAILED and "exact disclosed content pin" in actual.error_message
    assert graph.left.values == []


def test_pending_public_resume_keeps_original_pin_after_update_and_rejects_forged_requests(graph):
    child, body, held = _parent(graph, "direct")
    first = graph.call(ADAPTER_NAME, {"protocol_id": body["protocol_id"], "input": {"value": 3}})
    assert first.output["status"] == "awaiting_child" and held.admissions == 1 and not graph.left.values
    pending_id = first.output["protocol_invocation_id"]
    before = graph.sequence.invocation_journal.checkpoint(pending_id)
    _update(graph, body)
    graph.describe(body["protocol_id"], "ability_protocol")
    context = graph.context()
    assert _public_target(context, body["protocol_id"]).protocol_pin.version == "2"
    wrong_caller = replace(context, run_id=new_run_id(), caller_binding=None, current_execution_id=new_execution_id())
    with pytest.raises(ValueError, match="different original caller"):
        graph.sequence.resume(pending_id, owner_context=wrong_caller, expected_protocol_id=body["protocol_id"])
    wrong_thread = replace(context, logical_work_thread=LogicalWorkThreadRef(), caller_binding=None,
        current_execution_id=new_execution_id())
    with pytest.raises(ValueError, match="different original caller"):
        graph.sequence.resume(pending_id, owner_context=wrong_thread, expected_protocol_id=body["protocol_id"])
    with pytest.raises(ValueError, match="another protocol"):
        graph.sequence.resume(pending_id, owner_context=replace(context, current_execution_id=new_execution_id()),
            expected_protocol_id=child["protocol_id"])
    forged = _invoke(graph, ADAPTER_NAME, {"protocol_id": body["protocol_id"], "resume_invocation_id": "inv_not_accepted"})
    assert forged.status == ToolExecutionStatus.FAILED and not graph.left.values and held.admissions == 1
    assert graph.sequence.invocation_journal.checkpoint(pending_id) == before
    resumed = graph.call(ADAPTER_NAME, {"protocol_id": body["protocol_id"], "resume_invocation_id": pending_id})
    assert resumed.output["status"] == "completed" and resumed.output["output"] == {"sum": 3}
    assert resumed.output["protocol_version"] == "1" and graph.left.values == [3] and held.admissions == 1
    assert before["parent_operation_id"] == first.execution_id
    with pytest.raises(ValueError, match="no resumable child checkpoint"):
        graph.sequence.resume(pending_id, owner_context=replace(graph.context(), current_execution_id=new_execution_id()))


def test_explicit_internal_historical_execution_contract_is_preserved(graph):
    body, _ = _register_read_protocol(graph, "synthetic.exact_internal_history")
    pin = graph.protocols.pin(graph.protocols.get(body["protocol_id"]))
    _update(graph, body)
    context = replace(graph.context(), current_execution_id=new_execution_id())
    result = graph.sequence.run(body["protocol_id"], {"value": 4}, exact_pin=pin, owner_context=context)
    assert result.protocol_version == "1" and result.output == {"sum": 4} and graph.left.values == [4]
