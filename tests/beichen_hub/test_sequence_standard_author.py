from dataclasses import replace
from contextlib import closing
import json
import zipfile

import pytest
from jsonschema import Draft202012Validator, ValidationError

from core.beichen_hub import (
    CapabilityRegistration, JsonPersonaStateStore, RuntimeStateConfig, RuntimeStateService,
    ToolCallItem, ToolExecutionStatus, FoundationCapabilityProvider,
)
from core.beichen_hub.application import _sequence_tool_arguments
from core.beichen_hub.capabilities.builtins import _DescribeAbilityProtocolHandler, _DescribeCapabilityHandler, _protocol_model_dump
from core.beichen_hub.contracts import AbilityProtocol, ProtocolBinding, ProtocolNodeType
from core.beichen_hub.sequence_protocol import AbilityProtocolRegistry, ProtocolRuntime, StaticAbilityProtocolProvider
from core.beichen_hub.sequence_protocol.dispatcher import CapabilityExecutorNodePort
from core.beichen_hub.sequence_protocol.guidance import (
    BEICHEN_OPERATING_GUIDE_ID, SEQUENCE_AUTHORING_GUIDE_ID, XINGSHI_OPERATING_GUIDE_ID,
    YICHEN_OPERATING_GUIDE_ID, StandardGuidanceProvider,
)
from core.beichen_hub.sequence_protocol.guidance_reader import StandardGuidanceReader
from core.beichen_hub.sequence_protocol.management import ProtocolCompositionAuthor, ProtocolAuthorHandler
from core.beichen_hub.sequence_protocol.package import ProtocolPackageStore
from .test_capability_executor import setup_executor, definition, FunctionHandler


def sample(version="1.0.0"):
    return {
        "protocol_id": "synthetic.echo", "protocol_name": "Synthetic composition",
        "version": version, "description": "Synthetic source-free release fixture",
        "entry_node": "echo", "nodes": [
            {"node_id": "echo", "node_type": "tool", "title": "Echo",
             "interface_ref": {"kind": "tool", "ref_id": "test.echo"},
             "metadata": {"tool_argument_bindings": {"value": {"literal": 7}}}},
            {"node_id": "done", "node_type": "output", "title": "Done"},
        ], "bindings": [{"from_node": "echo", "to_node": "done"}],
    }


def duplicate_markdown_guide(identifier=SEQUENCE_AUTHORING_GUIDE_ID):
    markdown = "# Synthetic guide\n\nComplete synthetic guide material."
    return AbilityProtocol.model_validate({
        "protocol_id": identifier, "protocol_name": "Synthetic duplicate guide",
        "version": "1.0.0", "description": "Projection-only compaction fixture",
        "entry_node": "done", "nodes": [
            {"node_id": "done", "node_type": "output", "title": "Done", "instruction": markdown},
        ], "bindings": [], "metadata": {"protocol_markdown": markdown},
    })


def test_source_free_authoring_disclosure_registration_runtime_and_restart(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "synthetic-runtime")))
    state.start()
    author = ProtocolCompositionAuthor(tmp_path / "source-free-data", disclosures=state.capability_disclosures)
    protocols = AbilityProtocolRegistry(providers=(StandardGuidanceProvider(), author))
    author.registry = protocols
    protocols.start()
    runtime = ProtocolRuntime(registry=protocols)
    echo = FunctionHandler(lambda arguments, context: arguments)
    echo_definition = definition("test.echo", "test_echo").model_copy(update={"input_schema":{
        "type":"object", "$defs":{"number":{"type":"integer"}},
        "properties":{"value":{"$ref":"#/$defs/number"}, "note":{"type":"string"}},
        "required":["value"], "additionalProperties":False,
    }})
    registrations = [CapabilityRegistration(definition=echo_definition, handler=echo)]
    provider = FoundationCapabilityProvider(JsonPersonaStateStore(tmp_path / "persona.json"), ability_protocol_author=author, ability_protocol_service=protocols, ability_protocol_runtime=runtime)
    registrations.extend(provider.load())
    registry, executor, _, catalog, context = setup_executor(tmp_path, registrations)
    context = replace(context, current_execution_id="exec_synthetic_parent")
    runtime.install_node_owner_port(ProtocolNodeType.TOOL, CapabilityExecutorNodePort(executor=executor, context_factory=lambda request: request.owner_context, argument_resolver=_sequence_tool_arguments))
    runtime.start()
    try:
        assert not (author.root / "core").exists()
        discovered = executor.execute_ordered([ToolCallItem(tool_name="beichen_list_capabilities", arguments={"query":"序轨"})], catalog=catalog, context=context).results[0]
        assert discovered.status == ToolExecutionStatus.SUCCEEDED
        assert "beichen.sequence.authoring_guide" in str(discovered.output)
        assert "beichen_sequence_create_protocol" in str(discovered.output)
        reader = StandardGuidanceReader()
        for identifier, purpose in (
            (SEQUENCE_AUTHORING_GUIDE_ID, "index"),
            (SEQUENCE_AUTHORING_GUIDE_ID, "compose"),
            (XINGSHI_OPERATING_GUIDE_ID, "xingshi"),
        ):
            read = executor.execute_ordered([ToolCallItem(tool_name="beichen_sequence_read_guide", arguments={"guide_id": identifier, "purpose": purpose})], catalog=catalog, context=context).results[0]
            assert read.status == ToolExecutionStatus.SUCCEEDED, read
            assert read.output == reader.read(identifier, purpose)
            assert read.output["complete"] is True and read.output["read_only"] is True
            assert "指南" in read.output["content"]
        assert read.output["guide_id"] == BEICHEN_OPERATING_GUIDE_ID
        assert read.output["requested_locator"] == XINGSHI_OPERATING_GUIDE_ID
        with pytest.raises(ValueError, match="Describe every"):
            author.create(sample(), context)
        describe = _DescribeCapabilityHandler(disclosure_repository=state.capability_disclosures)
        describe.execute({"name": "test.echo"}, context)
        invalid = sample()
        invalid["nodes"][0]["metadata"]["tool_argument_bindings"] = {"unknown":{"context_key":"value"}}
        with pytest.raises(ValueError, match="required tool argument"):
            author.create(invalid, context)
        invalid["nodes"][0]["metadata"]["tool_argument_bindings"] = {"value":{"context_key":"value"}, "unknown":{"context_key":"value"}}
        with pytest.raises(ValueError, match="undeclared fields"):
            author.create(invalid, context)
        invalid["nodes"][0]["metadata"]["tool_argument_bindings"] = {"value":{"literal":"wrong"}, "note":{"context_key":"note"}}
        with pytest.raises(ValidationError):
            author.create(invalid, context)
        for registration in provider.load():
            if registration.definition.capability_id.startswith("beichen.sequence."):
                Draft202012Validator.check_schema(registration.definition.input_schema)
        result = executor.execute_ordered([ToolCallItem(tool_name="beichen_sequence_create_protocol", arguments={"definition": sample()})], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED, result
        candidate = result.output["candidate_id"]
        assert author.load() == ()
        checked = executor.execute_ordered([ToolCallItem(tool_name="beichen_sequence_validate_protocol", arguments={"candidate_id": candidate})], catalog=catalog, context=context).results[0]
        assert checked.status == ToolExecutionStatus.SUCCEEDED, checked
        assert checked.output["valid"]
        admitted = executor.execute_ordered([ToolCallItem(tool_name="beichen_sequence_register_protocol", arguments={"candidate_id": candidate})], catalog=catalog, context=context).results[0]
        assert admitted.status == ToolExecutionStatus.SUCCEEDED, admitted
        registered = admitted.output
        assert registered["revision"] == 1
        disclosed = _DescribeCapabilityHandler(protocol_service=protocols, disclosure_repository=state.capability_disclosures).execute({"name":"synthetic.echo","target_kind":"ability_protocol"},context)
        details = disclosed["definition"]
        assert details["metadata"]["standard_registration_revision"] == 1
        outcome = runtime.run("synthetic.echo", owner_context=context)
        assert outcome.status.value == "completed", outcome
        assert echo.calls == 1
        assert outcome.node_receipts
        restarted = ProtocolCompositionAuthor(author.root, disclosures=state.capability_disclosures)
        assert restarted.load()[0].protocol_id == "synthetic.echo"
        newer = author.create(sample("2.0.0"), context)["candidate_id"]
        with pytest.raises(ValueError, match="revision conflict"):
            author.register(newer, None, replace(context, current_execution_id="exec_synthetic_next"))
        assert author.register(newer, 1, replace(context, current_execution_id="exec_synthetic_next"))["revision"] == 2
        assert (author.store.root / candidate).is_dir()
    finally:
        runtime.stop()
        executor.stop()
        registry.stop()
        protocols.stop()
        state.stop()


def test_standard_guides_are_source_independent_readable_callable_and_no_examples():
    registry = AbilityProtocolRegistry(providers=(StandardGuidanceProvider(),))
    registry.start()
    runtime = ProtocolRuntime(registry=registry)
    runtime.start()
    try:
        identifiers = {item.protocol_id for item in registry.list_protocols()}
        assert identifiers == {SEQUENCE_AUTHORING_GUIDE_ID, BEICHEN_OPERATING_GUIDE_ID, YICHEN_OPERATING_GUIDE_ID,
                               "yichen.workbench.use_guide"}
        assert XINGSHI_OPERATING_GUIDE_ID not in identifiers
        for identifier in identifiers:
            protocol = registry.get(identifier)
            projection = _protocol_model_dump(protocol)
            assert "protocol_markdown" not in projection["metadata"]
            assert [node["instruction"] for node in projection["nodes"]] == [node.instruction for node in protocol.nodes]
            index = next(node for node in protocol.nodes if node.node_id == protocol.entry_node)
            outcome = runtime.run(identifier)
            assert outcome.status.value == "completed", outcome
            assert outcome.completed_node_id == "index"
            assert outcome.message == index.instruction[:2048]
    finally:
        runtime.stop()
        registry.stop()


def test_standard_guides_preserve_complete_export(tmp_path):
    registry = AbilityProtocolRegistry(providers=(StandardGuidanceProvider(),))
    registry.start()
    try:
        for protocol in registry.list_protocols():
            original = protocol.model_dump(mode="json")
            instructions = [node["instruction"] for node in original["nodes"]]
            assert "protocol_markdown" not in original["metadata"]
            projection = _protocol_model_dump(protocol)
            assert [node["instruction"] for node in projection["nodes"]] == instructions
            exported = ProtocolPackageStore(tmp_path / "packages").export_zip(
                protocol, tmp_path / "exports",
            )
            with zipfile.ZipFile(exported) as archive:
                full = json.loads(archive.read("protocol.json"))
            assert full == original
            assert full["metadata"] == original["metadata"]
            assert [node["instruction"] for node in full["nodes"]] == instructions
            assert registry.get(protocol.protocol_id).model_dump(mode="json") == original
    finally:
        registry.stop()


@pytest.mark.parametrize("identifier", [SEQUENCE_AUTHORING_GUIDE_ID, XINGSHI_OPERATING_GUIDE_ID])
def test_guide_describe_compacts_only_response_and_preserves_complete_export(tmp_path, identifier):
    protocol = duplicate_markdown_guide(identifier)
    registry = AbilityProtocolRegistry(providers=(StaticAbilityProtocolProvider("synthetic_duplicate_guide", (protocol,)),))
    registry.start()
    try:
        original = protocol.model_dump(mode="json")
        markdown = protocol.metadata["protocol_markdown"]
        direct = _DescribeAbilityProtocolHandler(registry).execute({"protocol_id": identifier}, None)
        wrapped = _DescribeCapabilityHandler(protocol_service=registry).execute(
            {"name": identifier, "target_kind": "ability_protocol"}, None,
        )["definition"]
        assert wrapped == {**direct, "content_pin": registry.pin(protocol).model_dump(mode="json")}
        assert "protocol_markdown" not in direct["metadata"]
        assert direct["nodes"][0]["instruction"] == markdown
        exported = ProtocolPackageStore(tmp_path / "packages").export_zip(protocol, tmp_path / "exports")
        with zipfile.ZipFile(exported) as archive:
            full = json.loads(archive.read("protocol.json"))
        assert full == original
        assert full["metadata"]["protocol_markdown"] == markdown
        assert full["nodes"][0]["instruction"] == markdown
        assert registry.get(identifier).model_dump(mode="json") == original
        assert protocol.model_dump(mode="json") == original
    finally:
        registry.stop()


@pytest.mark.parametrize("variant", ["other_id", "different_body", "empty_body", "multiple_nodes", "binding", "not_output", "different_entry"])
def test_guide_compaction_does_not_change_other_protocol_content(variant):
    protocol = duplicate_markdown_guide()
    markdown = protocol.metadata["protocol_markdown"]
    node = protocol.nodes[0]
    if variant == "other_id":
        protocol = protocol.model_copy(update={"protocol_id": "synthetic.other"})
    elif variant == "different_body":
        protocol = protocol.model_copy(update={"metadata": {**protocol.metadata, "protocol_markdown": markdown + "\nDifferent."}})
    elif variant == "empty_body":
        protocol = protocol.model_copy(update={"metadata": {**protocol.metadata, "protocol_markdown": ""}, "nodes": [node.model_copy(update={"instruction": ""})]})
    elif variant == "multiple_nodes":
        protocol = protocol.model_copy(update={"nodes": [node, node.model_copy(update={"node_id": "other"})]})
    elif variant == "binding":
        protocol = protocol.model_copy(update={"bindings": [ProtocolBinding(from_node=node.node_id, to_node=node.node_id)]})
    elif variant == "not_output":
        protocol = protocol.model_copy(update={"nodes": [node.model_copy(update={"node_type": ProtocolNodeType.CONDITION})]})
    elif variant == "different_entry":
        protocol = protocol.model_copy(update={"entry_node": "other"})
    protocol = protocol.model_copy(update={"metadata": {**protocol.metadata, "standard_registration_revision": 7, "custom_passive": {"keep": True}}})
    original = protocol.model_dump(mode="json")
    projection = _protocol_model_dump(protocol)
    assert projection["metadata"]["protocol_markdown"] == protocol.metadata["protocol_markdown"]
    assert projection["metadata"]["standard_registration_revision"] == 7
    assert [item["instruction"] for item in projection["nodes"]] == [item.instruction for item in protocol.nodes]
    assert protocol.model_dump(mode="json") == original


def test_committed_registration_reload_failure_retries_same_receipt_and_restarts(tmp_path):
    class FailingProvider:
        provider_id = "synthetic_reload_fault"
        fail = False

        def load(self):
            if self.fail:
                raise ValueError("synthetic_sensitive_path")
            return ()

    author = ProtocolCompositionAuthor(tmp_path / "synthetic-data")
    fault = FailingProvider()
    protocols = AbilityProtocolRegistry(providers=(author, fault))
    author.registry = protocols
    protocols.start()
    registry, executor, _, _, context = setup_executor(tmp_path, [])
    context = replace(context, current_execution_id="exec_synthetic_durable")
    definition_value = {"protocol_id":"synthetic.guide", "protocol_name":"Synthetic guide",
                        "version":"1.0.0", "description":"Synthetic reload contract", "entry_node":"done",
                        "nodes":[{"node_id":"done","node_type":"output","title":"Done"}]}
    try:
        candidate = author.create(definition_value, context)["candidate_id"]
        generation = protocols.snapshot().generation
        fault.fail = True
        handler = ProtocolAuthorHandler(author, "register")
        committed = handler.execute({"candidate_id":candidate}, context)
        assert committed.output["state"] == "registered_not_loaded"
        assert not committed.output["catalog_loaded"]
        assert "synthetic_sensitive_path" not in str(committed.output)
        assert protocols.snapshot().generation == generation
        assert not protocols.list_protocols()
        restarted = ProtocolCompositionAuthor(author.root)
        assert restarted.load()[0].protocol_id == "synthetic.guide"
        fault.fail = False
        recovered = handler.execute({"candidate_id":candidate}, context)
        assert recovered.output["catalog_loaded"]
        assert recovered.effect_receipt == committed.effect_receipt
        assert recovered.output["revision"] == 1
        assert protocols.get("synthetic.guide").version == "1.0.0"
        with closing(author._connect()) as connection:
            assert connection.execute("SELECT COUNT(*) FROM registrations").fetchone()[0] == 1
    finally:
        executor.stop()
        registry.stop()
        protocols.stop()


@pytest.mark.parametrize("mutate", [
    lambda value: value["nodes"][0].update(node_type="script"),
    lambda value: value["nodes"][0]["metadata"].update(module_name="os"),
    lambda value: value["nodes"][0]["metadata"]["tool_argument_bindings"].update(value={"context_key": "_trusted"}),
    lambda value: value["bindings"].append({"from_node": "done", "to_node": "echo"}),
    lambda value: value.update(metadata={"unknown":"text"}),
    lambda value: value.update(metadata={"protocol_markdown":{}}),
    lambda value: value.update(metadata={"registration_prompt":"x" * 8193}),
    lambda value: value.update(metadata={"approval_ref":"model-claimed-approval"}),
    lambda value: value.update(metadata={"allow_normal_users":True}),
    lambda value: value.update(allow_normal_users=True),
])
def test_author_rejects_code_owner_metadata_private_context_and_cycles(tmp_path, mutate):
    author = ProtocolCompositionAuthor(tmp_path / "synthetic")
    value = sample()
    mutate(value)
    with pytest.raises(ValueError):
        author.create(value, None)
    assert not author.store.root.exists()
