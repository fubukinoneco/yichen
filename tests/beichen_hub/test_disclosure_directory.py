"""Display-only directory edits use real D2/D3, registry, owners and SQLite state."""
from __future__ import annotations

import json
import sqlite3
from dataclasses import replace
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub import (
    CapabilitiesConfig, CapabilityExecutor, CapabilityRegistration, CapabilityRegistry,
    FoundationCapabilityProvider, JsonPersonaStateStore, LogicalWorkThreadRef,
    PromptManager, RuntimeStateConfig, RuntimeStateService, StaticCapabilityProvider,
    ToolCallItem, ToolExecutionContext, ToolExecutionStatus, work_mode_scope_key,
)
from core.beichen_hub.application import _sequence_tool_arguments
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities.disclosure_directory import (
    CapabilityDisclosureDirectory, DirectoryEdit, DIRECTORY_INVALID, OPERATION_CONFLICT,
    REVISION_CONFLICT,
)
from core.beichen_hub.capabilities.disclosure_directory_provider import CapabilityDirectoryProvider
from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionCallerBinding, ToolExecutionOriginKind
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.capabilities.tool_package_author import ToolPackageAuthor
from core.beichen_hub.capabilities.tool_package_provider import CurrentToolBindingResolver
from core.beichen_hub.contracts import (
    CapabilityDirectorySnapshot, CapabilityExposureMode, ControlMode, ModelInvocationBinding,
    ProtocolNodeType, new_execution_id, new_invocation_id, new_run_id, utc_now,
)
from core.beichen_hub.errors import HUB_CAPABILITY_UNKNOWN, HubRuntimeError
from core.beichen_hub.information_control import HostCurrentEffectAuthorizer
from core.beichen_hub.sequence_protocol.dispatcher import CapabilityExecutorNodePort
from core.beichen_hub.sequence_protocol.guidance import (
    BEICHEN_OPERATING_GUIDE_ID, SEQUENCE_AUTHORING_GUIDE_ID, YICHEN_OPERATING_GUIDE_ID,
)
from core.beichen_hub.sequence_protocol.guidance_reader import StandardGuidanceReader
from core.beichen_hub.sequence_protocol.management import ProtocolCompositionAuthor
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime
from core.beichen_hub.state_store.config import RuntimeStateConfigStore
from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA_VERSION

from .runtime_factories import message_event
from .runtime_state_fixtures import legacy_runtime_database
from .test_capability_executor import FunctionHandler, RecordingRecorder, setup_executor
from .test_sequence_workspace_write_authorization import _CurrentGovernanceBridge, _disclosed_invocation
from .test_tool_package_lifecycle import _TargetGuard


READER = "user.tools.directory_reader"


class _CurrentLeaves:
    provider_id = "synthetic_directory_owners"

    def __init__(self, registrations):
        self.registrations = registrations
        self.installed = True

    def load(self):
        return self.registrations if self.installed else ()


@pytest.fixture
def directory_runtime(tmp_path):
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    (workspace / "owned.txt").write_text("Synthetic directory owner content.\n", encoding="utf-8")
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    persona, recorder = JsonPersonaStateStore(tmp_path / "persona.json"), RecordingRecorder()
    protocol_author = ProtocolCompositionAuthor(tmp_path / "protocols", disclosures=state.capability_disclosures)
    protocols = AbilityProtocolRegistry(providers=(protocol_author,))
    protocol_author.registry = protocols
    sequence = ProtocolRuntime(registry=protocols)
    resolver = CurrentToolBindingResolver()
    tools = ToolPackageAuthor(tmp_path / "tools", package_store=protocol_author.store,
        binding_resolver=resolver, disclosures=state.capability_disclosures)
    engineering = EngineeringCapabilityProvider(config=EngineeringConfig(), project_root=str(tmp_path), workspace_root=str(workspace))
    original = next(item for item in engineering.load() if item.definition.capability_id == "engineering.fs.read_text")
    guard = _TargetGuard()
    # This isolated owner declares its real content field for typed-node proof.
    # Production read_text retains its existing generic object output contract.
    leaf = CapabilityRegistration(definition=original.definition.model_copy(update={
        "output_schema": {"type": "object", "properties": {"content": {"type": "string"}},
                          "required": ["content"]}}), handler=original.handler, guard=guard)
    hidden = replace(leaf, definition=leaf.definition.model_copy(update={
        "capability_id": "synthetic.internal", "llm_name": "synthetic_internal",
        "exposure_mode": CapabilityExposureMode.INTERNAL, "llm_callable": False}))
    project_only = replace(leaf, definition=leaf.definition.model_copy(update={
        "capability_id": "synthetic.project_only", "llm_name": "synthetic_project_only",
        "allowed_control_modes": (ControlMode.PROJECT,)}))
    leaves = _CurrentLeaves((leaf, hidden, project_only))
    directory = CapabilityDisclosureDirectory(state.capability_directory)
    provider = CapabilityDirectoryProvider(directory)
    registry = CapabilityRegistry(providers=(FoundationCapabilityProvider(persona,
        ability_protocol_service=protocols, ability_protocol_runtime=sequence,
        ability_protocol_author=protocol_author, tool_package_author=tools,
        disclosure_repository=state.capability_disclosures), leaves, tools, provider),
        persona_store=persona, config=CapabilitiesConfig(), disclosure_directory=directory)
    tools.registry = registry
    executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions)
    resolver.executor = executor
    sequence.install_node_owner_port(ProtocolNodeType.TOOL, CapabilityExecutorNodePort(executor,
        context_factory=lambda request: request.owner_context, argument_resolver=_sequence_tool_arguments))

    def node_contract(_body, node, context):
        definition = next(item for item in context.catalog_snapshot.capabilities
                          if item.capability_id == node.metadata["owner_binding"]["ref_id"])
        return definition.input_schema, definition.output_schema

    protocol_author.node_contract_resolver = node_contract
    protocols.start()
    sequence.start()
    registry.start()
    executor.start()
    event, run_id, thread = message_event("disclosure-directory:synthetic", control_mode=ControlMode.WORKSPACE), new_run_id(), LogicalWorkThreadRef()
    manager = PromptManager(persona_store=persona, tool_navigation_provider=registry,
        sequence_protocol_provider=protocols, disclosure_repository=state.capability_disclosures)
    frozen_prompts = []

    def fresh(root_event=None):
        root_event = root_event or event
        mode = persona.resolve_work_mode(work_mode_scope_key(root_event))
        invocation = new_invocation_id()
        frozen = manager.freeze(root_event=root_event, trigger_event=root_event, run_id=run_id,
            invocation_id=invocation, logical_work_thread=thread,
            model_binding=ModelInvocationBinding(channel_id="test-channel", model_id="test-model", configuration_revision=3),
            runtime_generation=11)
        frozen_prompts.append(frozen)
        grants = {item.llm_name: grant for item in frozen.capability_catalog.capabilities
                  if (grant := state.capability_disclosures.lookup_invocation_grant(
                      invocation_id=invocation, llm_name=item.llm_name)) is not None}
        return ToolExecutionContext(run_id=run_id, invocation_id=invocation, event_id=root_event.event_id,
            source=root_event.source, actor=root_event.actor, session=root_event.session, reply_target=root_event.reply_target,
            control_mode=root_event.execution.control_mode, work_mode=mode, work_mode_scope_key=work_mode_scope_key(root_event),
            catalog_snapshot=frozen.capability_catalog, root_event=root_event, logical_work_thread=thread,
            cancellation_check=lambda: False, execution_context=root_event.execution,
            runtime_generation=11, model_generation=11, model_configuration_revision=3,
            provider_invocation_admitted_at=utc_now(), invocation_grants=grants,
            caller_binding=ToolExecutionCallerBinding(origin_kind=ToolExecutionOriginKind.MODEL,
                run_id=run_id, invocation_id=invocation, source_adapter=root_event.source.adapter,
                source_instance_id=root_event.source.instance_id, logical_thread_id=thread.thread_id,
                logical_thread_generation=thread.generation, thread_bound=True))

    def call(name, arguments, context=None):
        context = context or fresh()
        return executor.execute_ordered([ToolCallItem(tool_name=name, arguments=arguments,
            provider_call_id=f"synthetic-directory:{new_invocation_id()}")],
            catalog=context.catalog_snapshot, context=context).results[0]

    def succeeded(name, arguments, context=None):
        result = call(name, arguments, context)
        assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message, result.output)
        return result

    def describe(identifier, target_kind="tool"):
        return succeeded("beichen_describe_capability", {"name": identifier, "target_kind": target_kind}).output

    def formal(name, arguments):
        target = next(item for item in fresh().catalog_snapshot.capabilities if item.llm_name == name)
        describe(target.capability_id)
        return succeeded(name, arguments)

    def register_reader(*, version="1.0.0", expected_revision=None):
        target = next(item for item in fresh().catalog_snapshot.capabilities if item.capability_id == leaf.definition.capability_id)
        definition = {"package_id": READER, "version": version, "llm_name": "user_tool_directory_reader",
            "display_name": "Directory reader", "description": "Reads the synthetic file through its original registered owner.",
            "input_schema": target.input_schema, "output_schema": target.output_schema,
            "binding": {"kind": "tool", "ref_id": target.capability_id, "definition_hash": target.definition_hash}}
        candidate = formal("beichen_tools_create_package", {"definition": definition}).output["candidate_id"]
        describe(target.capability_id)
        registration = {"candidate_id": candidate}
        if expected_revision is not None:
            registration["expected_revision"] = expected_revision
        formal("beichen_tools_register_package", registration)
        return candidate

    def inspect():
        return formal("beichen_tools_inspect_directory", {}).output

    def edit(changes, revision=None):
        return formal("beichen_tools_edit_directory", {"expected_revision": inspect()["revision"] if revision is None else revision,
                                                       "changes": changes})

    value = SimpleNamespace(state=state, persona=persona, recorder=recorder, directory=directory, provider=provider,
        registry=registry, executor=executor, tools=tools, protocols=protocols, sequence=sequence,
        leaves=leaves, guard=guard, event=event, fresh=fresh, call=call, succeeded=succeeded,
        describe=describe, formal=formal, register_reader=register_reader, inspect=inspect, edit=edit,
        frozen_prompts=frozen_prompts)
    try:
        yield value
    finally:
        executor.stop()
        registry.stop()
        sequence.stop()
        protocols.stop()
        state.stop()


def _package(identifier, title, parent=None):
    return {"package_id": identifier, "display_name": title,
            "description": "Synthetic disclosure reference group.", "parent_package_id": parent}


def _create(identifier, title, parent=None):
    return {"kind": "create_package", "package": _package(identifier, title, parent)}


def _move(identifier, package):
    return {"kind": "move_tool", "capability_id": identifier, "package_id": package}


def test_directory_lifecycle_preserves_old_d2_d3_and_real_ability_node_pin(directory_runtime, monkeypatch):
    runtime = directory_runtime
    candidate = runtime.register_reader()
    reader = next(item for item in runtime.fresh().catalog_snapshot.capabilities if item.capability_id == READER)
    pin = {"kind": "tool", **runtime.describe(READER)["content_pin"]}
    body = {"protocol_id": "synthetic.directory_ability", "protocol_name": "Directory pin proof", "version": "1",
        "description": "The same TOOL pin must survive display-only reparenting.", "entry_node": "reader",
        "nodes": [{"node_id": "reader", "node_type": "tool", "title": "Read",
                   "interface_ref": {"kind": "tool", "ref_id": READER},
                   "metadata": {"owner_binding": pin, "argument_bindings": {"path": {"context_key": "path"}}}},
                  {"node_id": "done", "node_type": "output", "title": "Result",
                   "metadata": {"argument_bindings": {"content": {"node_output": {"node_id": "reader", "path": ["content"]}}}}}],
        "bindings": [{"from_node": "reader", "to_node": "done"}],
        "metadata": {"input_schema": reader.input_schema,
                     "output_schema": {"type": "object", "properties": {"content": {"type": "string"}}, "required": ["content"]}}}
    protocol_candidate = runtime.formal("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    runtime.formal("beichen_sequence_register_protocol", {"candidate_id": protocol_candidate})
    runtime.describe(body["protocol_id"], "ability_protocol")
    runtime.describe(READER)
    old_context = runtime.fresh()
    old_catalog = old_context.catalog_snapshot
    old_definition = next(item for item in old_catalog.capabilities if item.capability_id == READER)
    old_registration = runtime.registry.resolve(old_catalog, old_definition.llm_name)
    old_grant = old_context.invocation_grants[old_definition.llm_name]
    assert old_grant.used_count == 0
    assert old_catalog.disclosure_directory is None
    old_ability = runtime.protocols.get(body["protocol_id"])

    def forbid_reload():
        raise AssertionError("A display-only edit must never reload execution registrations")

    monkeypatch.setattr(runtime.registry, "reload", forbid_reload)
    runtime.edit([_create("user.directory.alpha", "Alpha"), _create("user.directory.beta", "Beta"),
                  _create("user.directory.empty", "Empty"), _move(READER, "user.directory.alpha"),
                  _move("engineering.fs.read_text", "user.directory.beta")], 0)
    roots = [item["package_id"] for item in runtime.inspect()["packages"] if item["parent_package_id"] is None]
    runtime.edit([{"kind": "reorder_packages", "parent_package_id": None,
                   "package_ids": ["user.directory.beta", "user.directory.alpha", *[item for item in roots
                                   if item not in {"user.directory.alpha", "user.directory.beta"}]]}])
    d0 = runtime.succeeded("beichen_list_capabilities", {"query": ""}).output["cards"]
    assert [item["target_id"] for item in d0[:2]] == ["user.directory.beta", "user.directory.alpha"]
    runtime.fresh()
    prompt = runtime.frozen_prompts[-1].fixed_messages[0].content[0].text
    assert prompt.index("package_id=user.directory.beta") < prompt.index("package_id=user.directory.alpha")
    runtime.edit([{"kind": "update_package", "package": _package("user.directory.beta", "Final Hub")},
                  {"kind": "update_package", "package": _package("user.directory.alpha", "Nested Reader", "user.directory.beta")},
                  _move("engineering.fs.read_text", "user.directory.alpha"),
                  {"kind": "reorder_tools", "package_id": "user.directory.alpha",
                   "capability_ids": [READER, "engineering.fs.read_text"]},
                  {"kind": "remove_package", "package_id": "user.directory.empty"}])
    current = runtime.fresh()
    final_prompt = runtime.frozen_prompts[-1].fixed_messages[0].content[0].text
    assert "Final Hub (package_id=user.directory.beta)" in final_prompt
    assert "Alpha (package_id=user.directory.alpha)" not in final_prompt
    assert "Beta (package_id=user.directory.beta)" not in final_prompt
    current_definition = next(item for item in current.catalog_snapshot.capabilities if item.capability_id == READER)
    assert current.catalog_snapshot.generation == old_catalog.generation == runtime.registry.generation
    assert current.catalog_snapshot.catalog_hash == old_catalog.catalog_hash
    assert current_definition == old_definition
    assert current_definition.canonical_action_ref == old_definition.canonical_action_ref
    assert runtime.registry.resolve(current.catalog_snapshot, old_definition.llm_name) is old_registration
    assert runtime.tools.registered_candidate(READER) == candidate
    assert runtime.protocols.get(body["protocol_id"]) == old_ability
    current_grant = current.invocation_grants[old_definition.llm_name]
    assert current_grant.capability_id == old_grant.capability_id == READER
    assert current_grant.definition_hash == old_grant.definition_hash == old_definition.definition_hash
    # Multiple descriptions can select different receipts for the same execution pin.
    eligible = {receipt.receipt_id: receipt for receipt in runtime.state.capability_disclosures.list_eligible_definition_receipts(
        run_id=current.run_id, logical_work_thread=current.logical_work_thread,
        work_mode_id=current.catalog_snapshot.work_mode_id, control_mode=current.control_mode,
        catalog_generation=current.catalog_snapshot.generation, catalog_hash=current.catalog_snapshot.catalog_hash)}
    for grant in (old_grant, current_grant):
        receipt = eligible[grant.definition_receipt_id]
        assert receipt.target_id == READER and receipt.llm_name == old_definition.llm_name
        assert receipt.definition_hash == old_definition.definition_hash
    assert runtime.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=old_context.invocation_id, llm_name=old_definition.llm_name) == old_grant
    assert current.catalog_snapshot.disclosure_directory.revision == 3
    foundational = {item.capability_id for item in old_catalog.capabilities if item.foundational}
    assert not foundational.intersection(item.capability_id for item in current.catalog_snapshot.disclosure_directory.tools)
    assert [item for item in current.catalog_snapshot.capabilities if item.foundational] == [item for item in old_catalog.capabilities if item.foundational]

    explored = runtime.succeeded("beichen_explore_package", {"package_id": "user.directory.alpha"}).output
    assert [item["capability_id"] for item in explored["tools"]] == [READER, "engineering.fs.read_text"]
    assert explored["tools"][0]["behavior_path"][:2] == ["Final Hub", "Nested Reader"]
    old_group = runtime.call("beichen_explore_package", {"package_id": old_definition.package_id})
    assert (old_group.error_code == HUB_CAPABILITY_UNKNOWN
            or READER not in {item["capability_id"] for item in old_group.output["tools"]})
    search = runtime.succeeded("beichen_list_capabilities", {"query": "Nested Reader"}).output["cards"]
    assert READER in {item["target_id"] for item in search}
    assert all(item["behavior_path"][:2] == ["Final Hub", "Nested Reader"] for item in search if item["target_kind"] == "tool")
    native = runtime.registry.inspection_snapshot()
    native_tool = next(item for item in native["tools"] if item["capability_id"] == READER)
    assert all("directory_order" not in item for item in native["tools"] if item["capability_id"] in foundational)
    assert native_tool["package_id"] == "user.directory.alpha"
    assert native_tool["definition_hash"] == old_definition.definition_hash
    assert native_tool["execution_package_id"] == old_definition.package_id
    assert native_tool["behavior_path"][:2] == ["Final Hub", "Nested Reader"]
    assert native_tool["directory_order"] < next(item["directory_order"] for item in native["tools"]
                                                if item["capability_id"] == "engineering.fs.read_text")
    old_call = runtime.succeeded(old_definition.llm_name, {"path": "owned.txt"}, old_context)
    assert "Synthetic directory owner content." in old_call.output["content"]
    consumed = runtime.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=old_context.invocation_id, llm_name=old_definition.llm_name)
    assert consumed is not None
    assert consumed.grant_id == old_grant.grant_id
    assert consumed.definition_receipt_id == old_grant.definition_receipt_id
    assert consumed.definition_hash == old_grant.definition_hash
    assert consumed.used_count == old_grant.used_count + 1
    ability = runtime.succeeded("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"],
                                "input": {"path": "owned.txt"}})
    assert ability.output["status"] == "completed" and "Synthetic directory owner content." in ability.output["output"]["content"]
    assert runtime.guard.calls == 2


def test_directory_invalid_changes_are_atomic_and_cas_does_not_reload(directory_runtime):
    runtime = directory_runtime
    runtime.register_reader()
    runtime.describe("beichen.tools.edit_directory")
    assert runtime.event.execution.control_mode == ControlMode.WORKSPACE
    assert "synthetic.project_only" not in {item.capability_id for item in runtime.fresh().catalog_snapshot.capabilities}
    initial_generation = runtime.registry.generation
    for invalid in (
        _move("synthetic.unknown", None), _move("synthetic.internal", None),
        _move("synthetic.project_only", None), _move("beichen.list_capabilities", None),
        _move(READER, "user.directory.unknown"),
        {"kind": "reorder_packages", "parent_package_id": None, "package_ids": ["user.directory.good"]},
    ):
        result = runtime.call("beichen_tools_edit_directory", {"expected_revision": 0,
            "changes": [_create("user.directory.good", "Good"), invalid]})
        assert result.status == ToolExecutionStatus.FAILED and result.error_code == DIRECTORY_INVALID, (invalid, result)
        assert runtime.state.capability_directory.load().revision == 0
        assert "user.directory.good" not in {item["package_id"] for item in runtime.inspect()["packages"]}
    cycle = runtime.call("beichen_tools_edit_directory", {"expected_revision": 0, "changes": [
        _create("user.directory.parent", "Parent"), _create("user.directory.child", "Child", "user.directory.parent"),
        {"kind": "update_package", "package": _package("user.directory.parent", "Parent", "user.directory.child")}]})
    assert cycle.error_code == DIRECTORY_INVALID and runtime.state.capability_directory.load().revision == 0
    runtime.edit([_create("user.directory.good", "Good"), _move(READER, "user.directory.good")], 0)
    stale = runtime.call("beichen_tools_edit_directory", {"expected_revision": 0, "changes": [_move(READER, None)]})
    assert stale.error_code == REVISION_CONFLICT and runtime.state.capability_directory.load().revision == 1
    nonempty = runtime.call("beichen_tools_edit_directory", {"expected_revision": 1,
        "changes": [{"kind": "remove_package", "package_id": "user.directory.good"}]})
    assert nonempty.error_code == DIRECTORY_INVALID
    assert runtime.registry.generation == initial_generation
    assert runtime.tools.registered_candidate(READER) is not None


def test_directory_depth_and_root_paths_do_not_rewrite_execution_l1_l4(directory_runtime):
    runtime = directory_runtime
    runtime.register_reader()
    runtime.describe(READER)
    original = runtime.fresh().catalog_snapshot
    definition = next(item for item in original.capabilities if item.capability_id == READER)
    identifiers = [f"user.directory.level{index}" for index in range(16)]
    runtime.edit([*[_create(identifier, f"Level {index}", identifiers[index - 1] if index else None)
                   for index, identifier in enumerate(identifiers)], _move(READER, identifiers[-1])], 0)
    nested = runtime.fresh().catalog_snapshot
    path = nested.disclosure_behavior_path(definition)
    assert len(path) == 17 and path[0] == "Level 0"
    assert CapabilityDirectorySnapshot.model_validate(nested.disclosure_directory.model_dump(mode="json")) == nested.disclosure_directory
    assert next(item for item in nested.capabilities if item.capability_id == READER) == definition
    assert len(definition.behavior_path) <= 4 and nested.catalog_hash == original.catalog_hash
    runtime.describe("beichen.tools.edit_directory")
    overdeep = runtime.call("beichen_tools_edit_directory", {"expected_revision": 1,
        "changes": [_create("user.directory.too_deep", "Too deep", identifiers[-1])]})
    assert overdeep.error_code == DIRECTORY_INVALID and runtime.state.capability_directory.load().revision == 1
    runtime.edit([{"kind": "update_package", "package": _package(identifiers[0], "Renamed root")}, _move(READER, None)], 1)
    current = runtime.fresh().catalog_snapshot
    assert len(current.disclosure_behavior_path(definition)) == 1
    root = runtime.succeeded("beichen_explore_package", {}).output["direct_tools"]
    assert READER in {item["capability_id"] for item in root}
    assert current.catalog_hash == original.catalog_hash
    assert next(item for item in current.capabilities if item.capability_id == READER) == definition


def test_saved_refs_filter_withdrawal_uninstall_and_context_without_resurrecting(directory_runtime):
    runtime = directory_runtime
    candidate = runtime.register_reader()
    runtime.edit([_create("user.directory.active", "Active"), _create("user.directory.other", "Other"),
                  _move(READER, "user.directory.active"), _move("engineering.fs.read_text", "user.directory.other")])
    stale = runtime.fresh()
    revision = runtime.state.capability_directory.load().revision
    runtime.formal("beichen_tools_unregister_package", {"package_id": READER, "expected_revision": 1})
    fresh = runtime.fresh()
    assert READER not in {item.capability_id for item in fresh.catalog_snapshot.disclosure_directory.tools}
    assert READER not in {item["capability_id"] for item in runtime.inspect()["tools"]}
    # A frozen, formerly valid read does not resurrect a withdrawn reference either.
    result = runtime.succeeded("beichen_tools_inspect_directory", {}, stale)
    assert READER not in {item["capability_id"] for item in result.output["tools"]}
    old_move = runtime.call("beichen_tools_edit_directory", {"expected_revision": revision,
        "changes": [_move(READER, "user.directory.other")]}, stale)
    assert old_move.error_code == DIRECTORY_INVALID
    runtime.edit([{"kind": "reorder_tools", "package_id": "user.directory.other",
                   "capability_ids": ["engineering.fs.read_text"]}])
    runtime.describe("engineering.fs.read_text")
    restored_candidate = runtime.register_reader(version="2.0.0", expected_revision=2)
    assert restored_candidate != candidate and runtime.tools.registered_candidate(READER) == restored_candidate
    assert READER in {item["capability_id"] for item in runtime.inspect()["tools"]}
    assert next(item for item in runtime.inspect()["tools"] if item["capability_id"] == READER)["package_id"] == "user.directory.active"
    runtime.leaves.installed = False
    runtime.registry.reload()
    assert "engineering.fs.read_text" not in {item["capability_id"] for item in runtime.inspect()["tools"]}
    runtime.leaves.installed = True
    runtime.registry.reload()
    assert "engineering.fs.read_text" in {item["capability_id"] for item in runtime.inspect()["tools"]}
    project_event = runtime.event.model_copy(update={"execution": runtime.event.execution.model_copy(update={"control_mode": ControlMode.PROJECT})})
    project = runtime.fresh(project_event)
    runtime.directory.edit({"expected_revision": runtime.state.capability_directory.load().revision,
        "changes": [_move("synthetic.project_only", "user.directory.other")]},
        replace(project, current_execution_id=new_execution_id()))
    assert "synthetic.project_only" not in {item["capability_id"] for item in runtime.inspect()["tools"]}
    assert "synthetic.project_only" in {item.capability_id for item in runtime.fresh(project_event).catalog_snapshot.disclosure_directory.tools}


@pytest.mark.parametrize("legacy_version", [None, 30])
def test_directory_operation_replay_and_metadata_restart_do_not_copy_execution_truth(directory_runtime, legacy_version):
    runtime = directory_runtime
    runtime.register_reader()
    runtime.describe("beichen.tools.edit_directory")
    arguments = {"expected_revision": 0, "changes": [_create("user.directory.replay", "Replay"), _move(READER, "user.directory.replay")]}
    context = replace(runtime.fresh(), current_execution_id=new_execution_id())
    first = runtime.directory.edit(arguments, context)
    assert runtime.directory.edit(arguments, context) == first
    other_run_id = new_run_id()
    other_caller = context.caller_binding.model_copy(update={"run_id": other_run_id})
    for changed, changed_context in (
        ({**arguments, "changes": [_move(READER, None)]}, context),
        (arguments, replace(context, run_id=other_run_id, caller_binding=other_caller)),
    ):
        with pytest.raises(HubRuntimeError) as error:
            runtime.directory.edit(changed, changed_context)
        assert error.value.code == OPERATION_CONFLICT
    recovered = CapabilityDisclosureDirectory(runtime.state.capability_directory)
    inventory = runtime.registry.directory_inventory()
    assert recovered.project(inventory).directory_hash == runtime.directory.project(inventory).directory_hash
    stored = runtime.state.capability_directory.load().model_dump(mode="json")
    assert stored["tool_packages"] == {READER: "user.directory.replay"}
    assert not any(name in json.dumps(stored) for name in ("definition_hash", "handler", "canonical_action_ref", "authorization"))
    noop = runtime.directory.edit({"expected_revision": 1, "changes": [
        {"kind": "update_package", "package": _package("user.directory.replay", "Replay")}]},
        replace(context, current_execution_id=new_execution_id()))
    assert not noop["changed"] and noop["revision"] == 1
    snapshot = recovered.project(inventory)
    with pytest.raises(ValueError, match="hash"):
        CapabilityDirectorySnapshot.model_validate({**snapshot.model_dump(mode="json"), "directory_hash": "0" * 64})
    Draft202012Validator.check_schema(DirectoryEdit.model_json_schema())
    executions = [dict(row) for row in runtime.state._database.read_all(
        "SELECT execution_id, status, effect_receipt_sha256 FROM tool_executions ORDER BY execution_id")]
    assert executions
    runtime.state.stop()
    if legacy_version == 30:
        tables = ("sequence_caller_access_state", "sequence_caller_access_operations")
        connection = sqlite3.connect(RuntimeStateConfigStore.database_path(runtime.state.config))
        try:
            connection.execute("DROP TABLE sequence_caller_access_state")
            connection.execute("DROP TABLE sequence_caller_access_operations")
            connection.execute("UPDATE schema_meta SET value='30' WHERE key='schema_version'")
            connection.commit()
            assert connection.execute(
                "SELECT name FROM sqlite_master WHERE type='table' AND name IN (?, ?)", tables
            ).fetchall() == []
            assert connection.execute(
                "SELECT value FROM schema_meta WHERE key='schema_version'"
            ).fetchone() == ("30",)
        finally:
            connection.close()
    reopened = RuntimeStateService(config=runtime.state.config)
    reopened.start()
    try:
        if legacy_version == 30:
            assert {row["name"] for row in reopened._database.read_all(
                "SELECT name FROM sqlite_master WHERE type='table' AND name IN "
                "('sequence_caller_access_state', 'sequence_caller_access_operations')"
            )} == set(tables)
            assert reopened._database.read_one(
                "SELECT value FROM schema_meta WHERE key='schema_version'"
            )["value"] == "31"
        persisted = CapabilityDisclosureDirectory(reopened.capability_directory)
        assert persisted.project(inventory) == snapshot
        assert persisted.edit(arguments, context) == first
        assert [dict(row) for row in reopened._database.read_all(
            "SELECT execution_id, status, effect_receipt_sha256 FROM tool_executions ORDER BY execution_id")] == executions
    finally:
        reopened.stop()


def test_schema_27_adds_directory_tables_without_resetting_existing_state(tmp_path):
    config = RuntimeStateConfig(data_directory=str(tmp_path / "state"))
    path = RuntimeStateConfigStore.database_path(config)
    path.parent.mkdir(parents=True)
    with legacy_runtime_database(path, version=27) as connection:
        connection.executemany("INSERT INTO schema_meta(key, value) VALUES (?, ?)", [
            ("schema_name", "runtime_state"), ("synthetic_identity_sentinel", "unchanged")])
    state = RuntimeStateService(config=config)
    state.start()
    try:
        assert state.capability_directory.load().revision == 0
        assert state._database.read_one("SELECT value FROM schema_meta WHERE key='synthetic_identity_sentinel'")["value"] == "unchanged"
        assert state._database.read_one("SELECT value FROM schema_meta WHERE key='schema_version'")["value"] == str(RUNTIME_STATE_SCHEMA_VERSION)
        assert state._database.read_all("SELECT operation_id FROM capability_directory_operations") == []
        assert state.capability_disclosures is not None and state.tool_executions is not None
    finally:
        state.stop()


def test_three_guides_distinguish_directory_refs_from_execution_material_versions():
    reader = StandardGuidanceReader()
    evolution = reader.read(SEQUENCE_AUTHORING_GUIDE_ID, "evolve_export")
    assert evolution["complete"] and evolution["read_only"]
    for fragment in ("beichen_tools_inspect_directory", "beichen_tools_edit_directory", "expected_revision",
                     "不重新加载执行注册表", "D2/D3", "package_id=null", "执行材料 definition"):
        assert fragment in evolution["content"]
    assert "独立执行实体" in reader.read(BEICHEN_OPERATING_GUIDE_ID, "conversation")["content"]
    assert "可编排引用树" in reader.read(YICHEN_OPERATING_GUIDE_ID, "native_control")["content"]
    script = reader.read(SEQUENCE_AUTHORING_GUIDE_ID, "script")["content"]
    assert "默认入口" in script and "text_materials" in script and "source_tree_sha256" in script


@pytest.mark.parametrize("source_adapter", ["native_frontend", "napcat"])
def test_directory_write_uses_current_beichen_governance_not_display_or_yichen_roles(tmp_path, source_adapter):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    directory = CapabilityDisclosureDirectory(state.capability_directory)
    definition = CapabilityDirectoryProvider(directory).load()[1].definition
    assert definition.canonical_action_ref == "workspace.write"
    handler = FunctionHandler(lambda arguments, context: {"display_contract": True})
    bridge = _CurrentGovernanceBridge()
    registry, executor, _, catalog, context = setup_executor(tmp_path,
        [CapabilityRegistration(definition=definition, handler=handler)],
        policy=BeichenAuthorizationCapabilityPolicy(effect_authorizer=HostCurrentEffectAuthorizer(bridge).authorize_tool),
        repository=state.tool_executions, automatic_tool_approval=lambda: True)
    context = replace(context, logical_work_thread=LogicalWorkThreadRef(), runtime_generation=1,
        model_configuration_revision=1, source=context.source.model_copy(update={"adapter": source_adapter,
            "metadata": {"authorization": {"role": "core_admin"}}}),
        governance_caller_binding=GovernanceCallerBinding(run_id=context.run_id,
            principal_id="PID_SYNTHETIC_CALLER", permission_group_id="PGR_SYNTHETIC_FROZEN", governance_revision=7))
    try:
        for allowed, revision, status in ((False, 7, ToolExecutionStatus.DENIED), (True, 8, ToolExecutionStatus.SUCCEEDED),
                                           (False, 9, ToolExecutionStatus.DENIED)):
            bridge.allowed, bridge.revision = allowed, revision
            invocation = _disclosed_invocation(state, context, definition)
            result = executor.execute_ordered([ToolCallItem(tool_name=definition.llm_name,
                arguments={"expected_revision": 0, "changes": [_create("user.directory.governance", "Governance")]},
                provider_call_id=f"synthetic_directory_governance_{revision}")], catalog=catalog, context=invocation).results[0]
            assert result.status == status, result
        assert handler.calls == 1 and len(bridge.calls) == 3
        assert state.capability_directory.load().revision == 0
    finally:
        executor.stop()
        registry.stop()
        state.stop()
