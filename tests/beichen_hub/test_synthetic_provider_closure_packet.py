"""Pure packet contracts only; none of these tests starts App, PG or a provider."""
from __future__ import annotations

import json
import zipfile
from copy import deepcopy
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    AbilityProtocol, CapabilityPolicyDecision, CapabilityPolicyOutcome,
)
from core.beichen_hub.sequence_protocol.management import validate_composition
from core.beichen_hub.sequence_protocol.package_manifest import PackageReference, PackageRequirement
from core.beichen_hub.sequence_protocol.package_protocols import PackageProtocolDeclaration
from tests.fixtures.beichen_bounded_provider_runtime import FixtureError
from tests.fixtures.beichen_provider_closure_packet import (
    CHECKPOINT, LIMITS, TOOLS, ClosureScopePolicy, DeterministicClosureModel,
    consumer_prompt, load_packet, prepare_packet, producer_prompt, specimens, tool_output,
)
from tools.diagnostics import beichen_synthetic_provider_batch as harness


@pytest.fixture
def packet(tmp_path):
    owned = tmp_path / "owned"
    owned.mkdir()
    return prepare_packet(owned, tmp_path / "absent-source-config", "synthetic-route", "synthetic-model")


def test_exact_synthetic_material_is_complete_data_not_runtime_authority(packet):
    ordinary, package, files = specimens(packet["marker"])
    validate_composition(AbilityProtocol.model_validate(ordinary))
    AbilityProtocol.model_validate(package["definition"])
    for reference in package["references"]:
        PackageReference.model_validate(reference)
    for requirement in package["requirements"]:
        PackageRequirement.model_validate(requirement)
    for mapping in package["nested_protocols"]:
        PackageProtocolDeclaration.model_validate(mapping)
    assert len(package["nested_protocols"]) == 2
    assert len({item["definition_path"] for item in package["nested_protocols"]}) == 1
    assert len(files) == 11
    assert any(name.endswith(".exe") for name in files)
    with zipfile.ZipFile(packet["owned_root"] + "/synthetic-materials.zip") as archive:
        assert {"materials/" + name: archive.read(name) for name in archive.namelist()} == files
    assert "PROTOCOL has no execution owner" in package["requirements"][0]["reason"]


@pytest.mark.parametrize("live", [False, True])
def test_harness_native_checkpoint_only_prepares_without_reading_source(tmp_path, monkeypatch, capsys, live):
    monkeypatch.setattr(harness, "build_runtime", lambda *args: pytest.fail("packet preparation must not load a route"))
    root = tmp_path / "new-owned"
    assert harness.main([
        "--source-config", str(tmp_path / "absent-source"), "--owned-root", str(root),
        "--channel-id", "synthetic-route", "--model-id", "synthetic-model",
        "--checkpoint", CHECKPOINT, "--closure-mode", "live" if live else "fake",
    ]) == 0
    report = json.loads(capsys.readouterr().out)
    assert report["provider_calls"] == 0
    assert report["source_configuration_read"] is False
    assert report["execution"] == "pending_separate_native_and_provider_approval"
    prepared = load_packet(root / "closure-packet.json")
    assert prepared["mode"] == ("live" if live else "fake")
    assert prepared["limits"]["calls"] == 18
    assert prepared["limits"]["runs"] == 2


def test_harness_cannot_turn_native_packet_into_automatic_paid_execution(tmp_path, monkeypatch, capsys):
    monkeypatch.setattr(harness, "build_runtime", lambda *args: pytest.fail("native execution is separately gated"))
    root = tmp_path / "new-owned"
    assert harness.main([
        "--source-config", str(tmp_path / "absent-source"), "--owned-root", str(root),
        "--channel-id", "synthetic-route", "--model-id", "synthetic-model",
        "--checkpoint", CHECKPOINT, "--execute-live",
    ]) == 2
    assert json.loads(capsys.readouterr().out)["details_suppressed"] is True
    assert not (root / "closure-packet.json").exists()


@pytest.mark.parametrize("field,value", [
    ("limits", {"calls": 999}), ("material_filename", "../unowned.zip"),
    ("requests", {"producer": "unowned-request"}), ("execution", "approved"),
])
def test_packet_tampering_does_not_widen_roots_budget_or_request_scope(packet, field, value):
    path = Path(packet["owned_root"]) / "closure-packet.json"
    changed = deepcopy(packet)
    changed[field] = value
    path.write_text(json.dumps(changed), encoding="utf-8")
    with pytest.raises(FixtureError):
        load_packet(path)


def test_fixture_fence_preserves_original_denial_and_limits_writes(packet):
    class Original:
        def __init__(self, outcome):
            details = {} if outcome == CapabilityPolicyOutcome.ALLOW else {"code": "original.test", "message": "Original native policy"}
            self.decision = CapabilityPolicyDecision(outcome=outcome, **details)
        def evaluate(self, *args):
            return self.decision

    denied = Original(CapabilityPolicyOutcome.DENY)
    request = SimpleNamespace(llm_name=TOOLS[0], arguments={"definition": packet["ordinary"]})
    assert ClosureScopePolicy(denied, packet).evaluate(request, None, None) is denied.decision
    original = Original(CapabilityPolicyOutcome.ALLOW)
    policy = ClosureScopePolicy(original, packet)
    assert policy.evaluate(request, None, None) is original.decision
    assert policy._allowed("xingshi_mutate_business", {
        "dataset": "temporary_knowledge", "action": "create",
        "payload": {"content": packet["marker"] + " revision one"},
    })
    for name, arguments in [
        ("xingshi_mutate_business", {"dataset": "formal_memory", "action": "create", "payload": {"content": "forbidden"}}),
        ("xingshi_mutate_business", {"dataset": "temporary_knowledge", "action": "delete"}),
        ("beichen_sequence_run_protocol", {"protocol_id": packet["package"]["definition"]["protocol_id"]}),
        ("beichen_sequence_export_package", {"kind": "ability_protocol"}),
        ("yichen_framework_tool_invoke", {"operation": "unbounded"}),
    ]:
        refused = policy.evaluate(SimpleNamespace(llm_name=name, arguments=arguments), None, None)
        assert refused.outcome == CapabilityPolicyOutcome.DENY
        assert refused.code == "fixture.closure_scope_refused"


def test_model_substitute_cannot_fake_disclosure_or_parse_attachment_metadata_as_json(packet):
    model = DeterministicClosureModel(packet)
    prompt = producer_prompt(packet, "original-attachment-ref") + "\nOriginal file metadata follows the prompt."
    body = {"messages": [{"role": "user", "content": prompt}], "tools": []}
    with pytest.raises(FixtureError, match="tool_not_disclosed"):
        model.response(body)
    calls = model._calls("producer", 2, body, prompt)
    assert calls[0][2]["definition"] == packet["ordinary"]
    assert calls[1][2]["materials"] == [{"attachment_id": "original-attachment-ref", "destination": "materials", "format": "zip_tree"}]
    description_names = [arguments["name"] for _, _, arguments in model._calls("consumer", 1, {}, "")]
    assert all(name in description_names for name in (TOOLS[6], TOOLS[7], TOOLS[8], "xingshi_mutate_business"))
    assert {arguments["query"] for _, _, arguments in model._calls("consumer", 0, {}, "")} == {"sequence", "xingshi"}


def test_stale_cas_uses_the_same_actual_query_version_and_original_ids(packet):
    source_id, record_id, timestamp = "synthetic-native-source", "synthetic-native-record", "2026-10-09T00:00:00.000Z"
    messages = [
        {"role": "tool", "tool_call_id": name, "content": json.dumps({"status": "succeeded", "output": value})}
        for name, value in [
            ("source-query", {"records": [{"memory_id": source_id}]}),
            ("knowledge-create", {"record_id": record_id}),
            ("knowledge-query", {"records": [{"record_id": record_id, "modified_at": timestamp}]}),
        ]
    ]
    body = {"messages": messages}
    model = DeterministicClosureModel(packet)
    successful = model._calls("consumer", 5, body, "")[0][2]
    rejected = model._calls("consumer", 6, body, "")[0][2]
    assert successful["expected_modified_at"] == rejected["expected_modified_at"] == timestamp
    assert successful["record_id"] == rejected["record_id"] == record_id
    assert successful["source_refs"] == rejected["source_refs"] == [source_id]
    assert successful["payload"]["content"].endswith("revision two")
    assert rejected["payload"]["content"].endswith("revision rejected")
    assert model._calls("consumer", 8, body, "") == []
    with pytest.raises(FixtureError, match="step_exceeded"):
        model._calls("consumer", 9, body, "")
    with pytest.raises(FixtureError, match="tool_result_missing"):
        tool_output({"messages": []}, "knowledge-create")
    assert "your final claim is not proof" in consumer_prompt(packet, "original-export-ref")
    assert LIMITS.calls == 18 and LIMITS.calls_per_run == 9 and LIMITS.runs == 2
