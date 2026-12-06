"""Source-free packages use real registry/disclosure/executor and installed owners."""
from __future__ import annotations

import base64
import hashlib
import io
import os
import sqlite3
import zipfile
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub import (
    CapabilitiesConfig, CapabilityExecutor, CapabilityRegistration, CapabilityRegistry,
    CompositeContextProvider, FoundationCapabilityProvider, JsonPersonaStateStore,
    LogicalWorkThreadRef, PromptManager, PromptingConfig, RuntimeStateConfig,
    RuntimeStateService, StaticCapabilityProvider, ToolCallItem, ToolExecutionContext,
    ToolExecutionStatus, work_mode_scope_key,
)
from core.beichen_hub.capabilities.config import CapabilityOverride
from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
from core.beichen_hub.capabilities.execution_evidence import (
    ToolEvidenceTier, ToolExecutionCallerBinding, ToolExecutionOriginKind,
)
from core.beichen_hub.capabilities.tool_package_author import (
    BINDING_BLOCKED, OPERATION_CONFLICT, REVISION_CONFLICT, ToolPackageAuthor,
)
from core.beichen_hub.capabilities.tool_package_contracts import ToolBinding, ToolPackageDefinition
from core.beichen_hub.capabilities.tool_package_provider import (
    CurrentToolBindingResolver, OwnedToolBindingHandler, ToolPackageAuthorHandler, tool_package_registrations,
)
from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, CapabilityPolicyDecision, CapabilityPolicyOutcome,
    ModelInvocationBinding, new_execution_id, new_invocation_id, new_run_id, utc_now,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol.package import ProtocolPackageStore
from core.beichen_hub.sequence_protocol.package_archive import archive_bytes, read_archive
from .runtime_factories import message_event
from .test_capability_executor import RecordingRecorder


class _TargetGuard:
    deny = False
    calls = 0

    def evaluate(self, request, definition, context):
        del request, definition, context
        self.calls += 1
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.DENY if self.deny else CapabilityPolicyOutcome.ALLOW,
            code="synthetic_target_denied" if self.deny else None,
            message="Synthetic target guard denied execution." if self.deny else None,
        )


class _ReloadFault:
    provider_id = "synthetic_reload_fault"
    fail = False

    def load(self):
        if self.fail:
            raise ValueError("synthetic_sensitive_path")
        return ()


@pytest.fixture
def owned_runtime(tmp_path):
    data_root = tmp_path / "source-free-data"
    workspace = data_root / "workspace"
    workspace.mkdir(parents=True)
    (workspace / "owned.txt").write_text("Synthetic owned material.\n", encoding="utf-8")
    persona = JsonPersonaStateStore(data_root / "persona.json")
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(data_root / "state")))
    state.start()
    resolver = CurrentToolBindingResolver()
    author = ToolPackageAuthor(data_root / "tool-author", binding_resolver=resolver, disclosures=state.capability_disclosures)
    foundation = FoundationCapabilityProvider(persona, disclosure_repository=state.capability_disclosures)
    engineering = EngineeringCapabilityProvider(config=EngineeringConfig(), project_root=str(data_root), workspace_root=str(workspace))
    read_registration = next(item for item in engineering.load() if item.definition.capability_id == "engineering.fs.read_text")
    guard = _TargetGuard()
    leaf = CapabilityRegistration(definition=read_registration.definition, handler=read_registration.handler, guard=guard)
    fault = _ReloadFault()
    public = StaticCapabilityProvider("synthetic_public_author", tool_package_registrations(author))
    registry = CapabilityRegistry(providers=(foundation, StaticCapabilityProvider("synthetic_real_file_owner", (leaf,)), public, author, fault),
                                  persona_store=persona, config=CapabilitiesConfig())
    author.registry = registry
    registry.start()
    recorder = RecordingRecorder()
    executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions)
    resolver.executor = executor
    executor.start()
    event = message_event("tool-package:source-free")
    mode = persona.resolve_work_mode(work_mode_scope_key(event))
    run_id, thread = new_run_id(), LogicalWorkThreadRef()
    manager = PromptManager(config=PromptingConfig(), persona_store=persona, context_retriever=CompositeContextProvider(),
                            tool_navigation_provider=registry, disclosure_repository=state.capability_disclosures)

    def fresh():
        invocation = new_invocation_id()
        frozen = manager.freeze(root_event=event, trigger_event=event, run_id=run_id, invocation_id=invocation,
            logical_work_thread=thread, model_binding=ModelInvocationBinding(channel_id="test-channel", model_id="test-model", configuration_revision=3), runtime_generation=11)
        grants = {item.llm_name: grant for item in frozen.capability_catalog.capabilities
                  if (grant := state.capability_disclosures.lookup_invocation_grant(invocation_id=invocation, llm_name=item.llm_name)) is not None}
        return ToolExecutionContext(run_id=run_id, invocation_id=invocation, event_id=event.event_id,
            source=event.source, actor=event.actor, session=event.session, control_mode=event.execution.control_mode,
            work_mode=mode, work_mode_scope_key=work_mode_scope_key(event), catalog_snapshot=frozen.capability_catalog,
            reply_target=event.reply_target, cancellation_check=lambda: False, root_event=event, logical_work_thread=thread,
            execution_context=event.execution, runtime_generation=11, model_generation=11, model_configuration_revision=3,
            provider_invocation_admitted_at=utc_now(), invocation_grants=grants,
            caller_binding=ToolExecutionCallerBinding(origin_kind=ToolExecutionOriginKind.MODEL,
                run_id=run_id, invocation_id=invocation, source_adapter=event.source.adapter, source_instance_id=event.source.instance_id,
                logical_thread_id=thread.thread_id, logical_thread_generation=thread.generation, thread_bound=True))

    def call(name, arguments, context=None):
        context = context or fresh()
        return executor.execute_ordered([ToolCallItem(tool_name=name, arguments=arguments, provider_call_id=f"synthetic:{new_invocation_id()}")],
                                        catalog=context.catalog_snapshot, context=context).results[0]

    def describe(identifier):
        result = call("beichen_describe_capability", {"name": identifier})
        assert result.status == ToolExecutionStatus.SUCCEEDED, result
        return result.output

    def public_call(action, arguments):
        describe(f"beichen.tools.{action}_package")
        return call(f"beichen_tools_{action}_package", arguments)

    def definition(version="1.0.0"):
        target = next(item for item in registry.snapshot(mode, event.execution.control_mode).capabilities if item.capability_id == "engineering.fs.read_text")
        return {"package_id": "user.tools.synthetic_reader", "version": version, "llm_name": "user_tool_synthetic_reader",
                "display_name": "合成工具", "description": "读取合成 owned 资料，证明实际原文件 owner。",
                "input_schema": target.input_schema, "output_schema": target.output_schema,
                "binding": {"kind": "tool", "ref_id": target.capability_id, "definition_hash": target.definition_hash}}

    runtime = SimpleNamespace(author=author, registry=registry, executor=executor, state=state, recorder=recorder,
                              data_root=data_root, fresh=fresh, call=call, public=public_call, describe=describe,
                              definition=definition, guard=guard, fault=fault, persona=persona, leaf=leaf)
    try:
        yield runtime
    finally:
        executor.stop()
        registry.stop()
        state.stop()


@pytest.mark.parametrize("extended_root", [
    False,
    pytest.param(True, marks=pytest.mark.skipif(os.name != "nt", reason="Windows extended paths only")),
], ids=["plain", "windows_extended"])
def test_public_script_candidate_lifecycle_uses_readonly_database_uri(owned_runtime, monkeypatch, extended_root):
    runtime = owned_runtime
    if extended_root:
        monkeypatch.setattr(runtime.author, "root", Path("\\\\?\\" + str(runtime.author.root.resolve())))
        monkeypatch.setattr(runtime.author.store, "root", Path("\\\\?\\" + str(runtime.author.store.root.resolve())))
    assert runtime.author._read("SELECT 1") == []
    assert not runtime.author.database_path.exists()

    source = 'def run(payload):\n    return {"sum": payload["a"] + payload["b"], "marker": "synthetic-add"}\n'
    definition = {
        "package_id": "user.tools.synthetic_add", "version": "1.0.0", "llm_name": "user_tool_synthetic_add",
        "display_name": "Synthetic add", "description": "Passive source material; no runtime or user code is started.",
        "input_schema": {"type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}},
                         "required": ["a", "b"], "additionalProperties": False},
        "output_schema": {"type": "object", "properties": {"sum": {"type": "integer"},
                          "marker": {"type": "string", "const": "synthetic-add"}},
                          "required": ["sum", "marker"], "additionalProperties": False},
        "binding": {"kind": "script", "ref_id": "synthetic_add", "version": "1.0.0",
                    "material_path": "materials/add.py", "runtime_profile": "python_run_json_v1", "entrypoint": "run"},
    }
    arguments = {"definition": definition, "script_text": source, "required_paths": ["materials/add.py"]}
    created = runtime.public("create", arguments)
    assert created.status == ToolExecutionStatus.SUCCEEDED and created.output["content_complete"], created
    candidate = created.output["candidate_id"]
    source_hash = hashlib.sha256(source.encode("utf-8")).hexdigest()

    inspected = runtime.public("inspect", {"candidate_id": candidate})
    assert inspected.status == ToolExecutionStatus.SUCCEEDED, inspected
    preparation = inspected.output["binding_preparation"]
    assert preparation["state"] == "ready" and preparation["definition_hash"] == source_hash
    assert not preparation["matches_declared_pin"] and not inspected.output["registered"]
    checked = runtime.public("validate", {"candidate_id": candidate})
    assert checked.status == ToolExecutionStatus.SUCCEEDED, checked
    assert not checked.output["valid"] and checked.output["reason_code"] == "script_owner_unavailable"

    prepared = runtime.public("prepare", {"candidate_id": candidate})
    assert prepared.status == ToolExecutionStatus.SUCCEEDED and prepared.output["prepared"], prepared
    assert prepared.output["candidate_id"] != candidate
    assert prepared.output["binding"]["definition_hash"] == source_hash
    assert prepared.output["owner_binding_pin"]["owner_pin"]["manifest_hash"] == prepared.output["manifest_hash"]
    original_definition, _, original_files = load_tool_candidate(runtime.author.store, candidate)
    assert original_definition.binding.definition_hash is None and original_files["materials/add.py"] == source.encode("utf-8")

    repeated = runtime.public("create", arguments)
    assert repeated.status == ToolExecutionStatus.SUCCEEDED and repeated.output["candidate_id"] == candidate, repeated
    assert created.output["operation_id"] == created.execution_id
    assert repeated.output["operation_id"] == repeated.execution_id != created.execution_id
    rejected = runtime.public("register", {"candidate_id": prepared.output["candidate_id"]})
    assert rejected.error_code == BINDING_BLOCKED and runtime.author.load() == ()
    assert len(runtime.author._read("SELECT operation_id FROM operations")) == 3

    with pytest.raises(sqlite3.OperationalError, match="readonly"):
        runtime.author._read("CREATE TABLE author_reads_must_not_write (value INTEGER)")
    assert runtime.author._read("SELECT name FROM sqlite_master WHERE name='author_reads_must_not_write'") == []


@pytest.mark.skipif(os.name != "nt", reason="Windows extended paths only")
def test_windows_extended_author_root_registers_only_disclosed_current_owner(owned_runtime, monkeypatch):
    runtime = owned_runtime
    monkeypatch.setattr(runtime.author, "root", Path("\\\\?\\" + str(runtime.author.root.resolve())))
    monkeypatch.setattr(runtime.author.store, "root", Path("\\\\?\\" + str(runtime.author.store.root.resolve())))
    created = runtime.public("create", {"definition": runtime.definition()})
    assert created.status == ToolExecutionStatus.SUCCEEDED, created
    candidate = created.output["candidate_id"]
    undisclosed = runtime.public("validate", {"candidate_id": candidate})
    assert undisclosed.status == ToolExecutionStatus.SUCCEEDED and not undisclosed.output["valid"], undisclosed
    assert undisclosed.output["reason_code"] == "binding_definition_not_described"

    runtime.describe("engineering.fs.read_text")
    checked = runtime.public("validate", {"candidate_id": candidate})
    assert checked.status == ToolExecutionStatus.SUCCEEDED and checked.output["valid"], checked
    registered = runtime.public("register", {"candidate_id": candidate})
    assert registered.status == ToolExecutionStatus.SUCCEEDED and registered.output["catalog_loaded"], registered
    assert registered.output["revision"] == 1
    inspected = runtime.public("inspect", {"candidate_id": candidate})
    assert inspected.status == ToolExecutionStatus.SUCCEEDED and inspected.output["registered"], inspected
    assert inspected.output["registration_id"] == registered.output["registration_id"]
    assert runtime.author.registered_candidate("user.tools.synthetic_reader") == candidate
    withdrawn = runtime.public("unregister", {"package_id": "user.tools.synthetic_reader", "expected_revision": 1})
    assert withdrawn.status == ToolExecutionStatus.SUCCEEDED and withdrawn.output["revision"] == 2, withdrawn
    assert runtime.author.registered_candidate("user.tools.synthetic_reader") is None
    assert not runtime.author.load()[0].definition.llm_callable


def test_source_free_real_owner_lifecycle_discovery_d2_d3_cas_withdrawal_restart_roundtrip(owned_runtime, tmp_path):
    runtime = owned_runtime
    owned_path = "workspace/owned.txt"
    assert not (runtime.data_root / "core").exists()
    created = runtime.public("create", {"definition": runtime.definition()})
    assert created.status == ToolExecutionStatus.SUCCEEDED, created
    candidate = created.output["candidate_id"]
    assert runtime.author.load() == ()
    runtime.describe("engineering.fs.read_text")
    checked = runtime.public("validate", {"candidate_id": candidate})
    assert checked.status == ToolExecutionStatus.SUCCEEDED and checked.output["valid"], checked
    registered = runtime.public("register", {"candidate_id": candidate})
    assert registered.status == ToolExecutionStatus.SUCCEEDED and registered.output["catalog_loaded"], registered
    assert registered.output["revision"] == 1
    cards = runtime.call("beichen_list_capabilities", {"query": "合成工具"})
    assert "user.tools.synthetic_reader" in str(cards.output)
    described = runtime.describe("user.tools.synthetic_reader")
    assert "Accepted binding:" in described["definition"]["description"]
    dynamic_context = runtime.fresh()
    # A real model D3 outer call need not expose its owned leaf to the provider.
    catalog = dynamic_context.catalog_snapshot
    from core.beichen_hub import CapabilityCatalogSnapshot
    selected = [item for item in catalog.provider_capability_ids if item != "engineering.fs.read_text"]
    dynamic_context = replace(dynamic_context, catalog_snapshot=CapabilityCatalogSnapshot.create(
        generation=catalog.generation, work_mode_id=catalog.work_mode_id, control_mode=catalog.control_mode,
        capabilities=catalog.capabilities, packages=catalog.packages, provider_capability_ids=selected))
    assert "user.tools.synthetic_reader" in dynamic_context.catalog_snapshot.provider_capability_ids
    assert "engineering.fs.read_text" not in dynamic_context.catalog_snapshot.provider_capability_ids
    used = runtime.call("user_tool_synthetic_reader", {"path": owned_path}, dynamic_context)
    assert used.status == ToolExecutionStatus.SUCCEEDED and "Synthetic owned material." in str(used.output), (used.error_code, used.error_message)
    parent = runtime.executor.project_execution_evidence(used.execution_id, ToolEvidenceTier.T0).content
    assert parent["effect"]["receipt"] is None
    child_id = next(result.execution_id for result, _ in runtime.recorder.results if result.capability_id == "engineering.fs.read_text")
    child = runtime.executor.project_execution_evidence(child_id, ToolEvidenceTier.T0).content
    assert child["request"]["capability_id"] == "engineering.fs.read_text"
    assert child["caller_binding"]["origin_kind"] == "system"
    assert child["caller_binding"]["parent_operation_id"] == used.execution_id
    assert child["caller_binding"]["source_adapter"] == dynamic_context.source.adapter
    assert child["request"]["catalog_hash"] == catalog.catalog_hash
    assert child["result"]["status"] == "succeeded"

    runtime.describe("user.tools.synthetic_reader")
    stale_context = runtime.fresh()
    newer = runtime.public("create", {"definition": runtime.definition("2.0.0")}).output["candidate_id"]
    runtime.describe("engineering.fs.read_text")
    conflict = runtime.public("register", {"candidate_id": newer})
    assert conflict.error_code == REVISION_CONFLICT
    updated = runtime.public("register", {"candidate_id": newer, "expected_revision": 1})
    assert updated.status == ToolExecutionStatus.SUCCEEDED and updated.output["revision"] == 2, updated
    stale = runtime.call("user_tool_synthetic_reader", {"path": owned_path}, stale_context)
    assert stale.status == ToolExecutionStatus.DENIED and stale.error_code == BINDING_BLOCKED, stale
    runtime.describe("user.tools.synthetic_reader")
    assert runtime.call("user_tool_synthetic_reader", {"path": owned_path}).status == ToolExecutionStatus.SUCCEEDED
    exported = runtime.public("export", {"candidate_id": newer})
    assert exported.status == ToolExecutionStatus.SUCCEEDED and len(exported.response_attachments) == 1, exported
    data = runtime.author.artifact_path(exported.output["artifact_id"]).read_bytes()
    withdrawn = runtime.public("unregister", {"package_id": "user.tools.synthetic_reader", "expected_revision": 2})
    assert withdrawn.status == ToolExecutionStatus.SUCCEEDED and withdrawn.output["revision"] == 3, withdrawn
    assert runtime.author.registered_candidate("user.tools.synthetic_reader") is None
    assert not any(item.capability_id == "user.tools.synthetic_reader" for item in runtime.fresh().catalog_snapshot.capabilities)
    restarted = ToolPackageAuthor(runtime.author.root)
    assert len(restarted.load()) == 1 and not restarted.load()[0].definition.llm_callable
    restart_registry = CapabilityRegistry(providers=(restarted,), persona_store=runtime.persona,
        config=CapabilitiesConfig(overrides={"user.tools.synthetic_reader": CapabilityOverride(enabled=True)}))
    restarted.registry = restart_registry
    restart_registry.start()
    try:
        assert not restart_registry.snapshot(dynamic_context.work_mode, dynamic_context.control_mode).capabilities
    finally:
        restart_registry.stop()
    importer = ToolPackageAuthor(tmp_path / "independent-importer")
    manifest, path = importer.store.import_tool_package_zip(data)
    assert manifest.content_complete and importer.load() == ()
    imported_definition, _, imported_files = load_tool_candidate(importer.store, path.name)
    assert imported_definition.version == "2.0.0" and "registrations.sqlite3" not in imported_files
    _, export_path = importer.store.export_tool_candidate_zip(path.name, tmp_path / "independent-export")
    assert read_archive(export_path.read_bytes()) == read_archive(data)
    assert export_path.read_bytes() == data


def test_nested_call_honors_real_target_guard_not_only_outer_admission(owned_runtime):
    runtime = owned_runtime
    candidate = runtime.public("create", {"definition": runtime.definition()}).output["candidate_id"]
    runtime.describe("engineering.fs.read_text")
    assert runtime.public("register", {"candidate_id": candidate}).status == ToolExecutionStatus.SUCCEEDED
    runtime.describe("user.tools.synthetic_reader")
    runtime.guard.deny = True
    denied = runtime.call("user_tool_synthetic_reader", {"path": "owned.txt"})
    assert denied.status != ToolExecutionStatus.SUCCEEDED and denied.error_code == "synthetic_target_denied", denied
    assert runtime.guard.calls == 1
    child_results = [item for item, _ in runtime.recorder.results if item.capability_id == "engineering.fs.read_text"]
    assert len(child_results) == 1 and child_results[0].status == ToolExecutionStatus.DENIED


def test_owned_node_binding_uses_exact_durable_pin_and_blocks_ambiguous_heads(owned_runtime):
    runtime = owned_runtime
    first = runtime.public("create", {"definition": runtime.definition()}).output["candidate_id"]
    runtime.describe("engineering.fs.read_text")
    first_registered = runtime.public("register", {"candidate_id": first})
    assert first_registered.status == ToolExecutionStatus.SUCCEEDED, first_registered
    second_definition = runtime.definition()
    second_definition.update(package_id="user.tools.synthetic_reader_alias", llm_name="user_tool_synthetic_reader_alias")
    second = runtime.public("create", {"definition": second_definition}).output["candidate_id"]
    runtime.describe("engineering.fs.read_text")
    second_registered = runtime.public("register", {"candidate_id": second})
    assert second_registered.status == ToolExecutionStatus.SUCCEEDED, second_registered
    binding = ToolBinding.model_validate(runtime.definition()["binding"])
    context = runtime.fresh()
    ambiguous = runtime.author.resolve_owned_binding(binding, context)
    assert not ambiguous.execution_admissible and ambiguous.issues[0].reason_code == "owned_binding_ambiguous"
    precise = runtime.author.resolve_owned_binding(binding, context, binding_hash=first_registered.output["binding_hash"])
    assert precise.execution_admissible and isinstance(precise.handler, OwnedToolBindingHandler)
    assert precise.handler.node_contract(context) == (runtime.definition()["input_schema"], runtime.definition()["output_schema"])
    assert runtime.author.resolve_owned_binding(binding, context, binding_hash="0" * 64).issues[0].reason_code == "owned_binding_unresolved"
    withdrawn = runtime.public("unregister", {"package_id": "user.tools.synthetic_reader", "expected_revision": 1})
    assert withdrawn.status == ToolExecutionStatus.SUCCEEDED, withdrawn
    with pytest.raises(HubRuntimeError) as old_pin:
        precise.handler.assert_current_binding(runtime.fresh())
    assert old_pin.value.code == BINDING_BLOCKED
    assert not runtime.author.resolve_owned_binding(binding, runtime.fresh(), binding_hash=first_registered.output["binding_hash"]).execution_admissible


def test_source_test_managed_script_actual_process_lifecycle_and_owned_node_withdrawal(owned_runtime, tmp_path):
    from core.beichen_hub.sequence_protocol.dispatcher import ProtocolNodeDispatchStatus
    from core.beichen_hub.sequence_protocol.managed_script_owner import ManagedScriptNodePort
    from .test_managed_script_runtime import SOURCE, VALUE_SCHEMA, journal_for, make_owner, node_request

    runtime = owned_runtime
    owner, process = make_owner(tmp_path / "actual-fixed-worker")
    runtime.author.binding_resolver.script_owner = owner

    def script_definition(version):
        return {"package_id": "user.tools.synthetic_script", "version": version, "llm_name": "user_tool_synthetic_script",
            "display_name": "Synthetic managed SCRIPT", "description": "Actual fixed worker mechanism, not a packaged release assertion.",
            "input_schema": VALUE_SCHEMA, "output_schema": VALUE_SCHEMA,
            "binding": {"kind": "script", "ref_id": "synthetic_script", "version": version,
                "material_path": "materials/entry.py", "runtime_profile": "python_run_json_v1", "entrypoint": "run"}}

    created = runtime.public("create", {"definition": script_definition("1"), "script_text": SOURCE})
    assert created.status == ToolExecutionStatus.SUCCEEDED and created.output["content_complete"], created
    first = created.output["candidate_id"]
    checked = runtime.public("validate", {"candidate_id": first})
    assert checked.status == ToolExecutionStatus.SUCCEEDED and checked.output["execution_admissible"], checked
    assert process.execution_count() == 0
    registered = runtime.public("register", {"candidate_id": first})
    assert registered.status == ToolExecutionStatus.SUCCEEDED and registered.output["catalog_loaded"], registered
    listing = runtime.call("beichen_list_capabilities", {"query": "Synthetic managed SCRIPT"})
    assert "user.tools.synthetic_script" in str(listing.output)
    described = runtime.describe("user.tools.synthetic_script")
    assert "Accepted binding:" in described["definition"]["description"]
    assert described["definition"]["canonical_action_ref"] == "process.control"
    assert described["definition"]["side_effect"] == "process"
    stale_context = runtime.fresh()
    ran = runtime.call("user_tool_synthetic_script", {"value": 41}, stale_context)
    assert ran.status == ToolExecutionStatus.SUCCEEDED and ran.output == {"value": 42}, ran
    assert process.execution_count() == 1
    evidence = runtime.executor.project_execution_evidence(ran.execution_id, ToolEvidenceTier.T0).content
    effect_receipt = evidence["effect"]["receipt"]
    actual = owner.read_operation_receipt(effect_receipt["result_ref"], expected_hash=effect_receipt["result_hash"])
    assert actual["deployment"] == "source_test_only" and actual["exit_code"] == 0
    assert actual["pin"]["version"] == "1" and actual["parent_operation_id"] == ran.execution_id
    assert actual["canonical_action_ref"] == "process.control"

    binding = ToolBinding.model_validate(script_definition("1")["binding"])
    node_context = replace(runtime.fresh(), current_execution_id=new_execution_id())
    resolution = runtime.author.resolve_owned_binding(binding, node_context, binding_hash=registered.output["binding_hash"])
    assert resolution.execution_admissible and isinstance(resolution.handler, OwnedToolBindingHandler)
    assert resolution.handler.node_contract(node_context) == (VALUE_SCHEMA, VALUE_SCHEMA)
    request = node_request(node_context)
    node = request.node.model_copy(update={"metadata": {"owner_binding": binding.model_dump(mode="json"),
                                                       "owner_binding_hash": registered.output["binding_hash"]}})
    request = replace(request, node=node, protocol=request.protocol.model_copy(update={"nodes": [node]}))
    authorizations = []
    port = ManagedScriptNodePort(owner=owner,
        binding_resolver=lambda req: runtime.author.resolve_owned_binding(
            ToolBinding.model_validate(req.node.metadata["owner_binding"]), req.owner_context,
            binding_hash=req.node.metadata["owner_binding_hash"]),
        authorizer=lambda ctx, action: authorizations.append((ctx.current_execution_id, action)),
        invocation_journal=journal_for(request))
    node_result = port.dispatch(request)
    assert node_result.status == ProtocolNodeDispatchStatus.COMPLETED and node_result.output == {"value": 42}, node_result
    assert authorizations == [(node_context.current_execution_id, "process.control")]
    assert process.execution_count() == 2

    newer = runtime.public("create", {"definition": script_definition("2"), "script_text": SOURCE.replace("+ 1", "+ 2")})
    assert newer.status == ToolExecutionStatus.SUCCEEDED, newer
    second = newer.output["candidate_id"]
    missing_cas = runtime.public("register", {"candidate_id": second})
    assert missing_cas.error_code == REVISION_CONFLICT
    updated = runtime.public("register", {"candidate_id": second, "expected_revision": 1})
    assert updated.status == ToolExecutionStatus.SUCCEEDED and updated.output["revision"] == 2, updated
    blocked = runtime.call("user_tool_synthetic_script", {"value": 41}, stale_context)
    assert blocked.status == ToolExecutionStatus.DENIED and process.execution_count() == 2, blocked
    runtime.describe("user.tools.synthetic_script")
    changed = runtime.call("user_tool_synthetic_script", {"value": 41})
    assert changed.status == ToolExecutionStatus.SUCCEEDED and changed.output == {"value": 43}, changed
    assert process.execution_count() == 3

    restarted = ToolPackageAuthor(runtime.author.root, package_store=runtime.author.store,
        binding_resolver=runtime.author.binding_resolver, disclosures=runtime.state.capability_disclosures)
    restarted_registry = CapabilityRegistry(providers=(restarted,), persona_store=runtime.persona, config=CapabilitiesConfig())
    restarted.registry = restarted_registry
    restarted_registry.start()
    restarted_executor = CapabilityExecutor(registry=restarted_registry, recorder=runtime.recorder, repository=runtime.state.tool_executions)
    restarted_executor.start()
    try:
        context = runtime.fresh()
        origin = new_execution_id()
        trusted = ToolExecutionCallerBinding(origin_kind=ToolExecutionOriginKind.SYSTEM,
            run_id=context.run_id, invocation_id=context.invocation_id, source_adapter=context.source.adapter,
            source_instance_id=context.source.instance_id, logical_thread_id=context.logical_work_thread.thread_id,
            logical_thread_generation=context.logical_work_thread.generation, thread_bound=True,
            trusted_binding_ref=f"tool-package:{updated.output['manifest_hash']}", origin_operation_id=origin, parent_operation_id=origin)
        context = replace(context, catalog_snapshot=restarted_registry.snapshot(context.work_mode, context.control_mode),
                          caller_binding=trusted, invocation_grants=None, model_generation=None,
                          model_configuration_revision=None, provider_invocation_admitted_at=None)
        resumed = restarted_executor.execute_ordered(
            [ToolCallItem(tool_name="user_tool_synthetic_script", arguments={"value": 41}, provider_call_id="synthetic:restart")],
            catalog=context.catalog_snapshot, context=context).results[0]
        assert resumed.status == ToolExecutionStatus.SUCCEEDED and resumed.output == {"value": 43}, resumed
        assert process.execution_count() == 4
        exported = runtime.public("export", {"candidate_id": second})
        assert exported.status == ToolExecutionStatus.SUCCEEDED, exported
        data = runtime.author.artifact_path(exported.output["artifact_id"]).read_bytes()
        assert read_archive(data)["materials/entry.py"] == SOURCE.replace("+ 1", "+ 2").encode()
        importer = ToolPackageAuthor(tmp_path / "script-import-only")
        manifest, imported = importer.store.import_tool_package_zip(data)
        assert manifest.content_complete and importer.load() == () and process.execution_count() == 4
        assert not importer.validate(imported.name, None)["owner_available"]
        _, reexported = importer.store.export_tool_candidate_zip(imported.name, tmp_path / "script-reexport")
        assert reexported.read_bytes() == data
        current_binding = ToolBinding.model_validate(script_definition("2")["binding"])
        current_context = replace(runtime.fresh(), current_execution_id=new_execution_id())
        retained = runtime.author.resolve_owned_binding(current_binding, current_context, binding_hash=updated.output["binding_hash"])
        assert retained.execution_admissible
        withdrawn = runtime.public("unregister", {"package_id": "user.tools.synthetic_script", "expected_revision": 2})
        assert withdrawn.status == ToolExecutionStatus.SUCCEEDED and withdrawn.output["revision"] == 3, withdrawn
        request = node_request(current_context, "protocol_after_script_withdrawal")
        stale_port = ManagedScriptNodePort(owner=owner, binding_resolver=lambda _: retained,
            authorizer=lambda ctx, action: None, invocation_journal=journal_for(request))
        assert stale_port.dispatch(request).status == ProtocolNodeDispatchStatus.BLOCKED
        assert process.execution_count() == 4
        restarted_registry.reload()
        assert not restarted_registry.snapshot(context.work_mode, context.control_mode).capabilities
    finally:
        restarted_executor.stop()
        restarted_registry.stop()


def test_commit_reload_fault_same_operation_receipt_recovery_and_nonreused_versions(owned_runtime):
    runtime = owned_runtime
    first = runtime.public("create", {"definition": runtime.definition()}).output["candidate_id"]
    runtime.describe("engineering.fs.read_text")
    before = runtime.registry.generation
    context = replace(runtime.fresh(), current_execution_id=new_execution_id())
    handler = ToolPackageAuthorHandler(runtime.author, "register")
    runtime.fault.fail = True
    committed = handler.execute({"candidate_id": first}, context)
    assert committed.output["registered"] and committed.output["state"] == "registered_not_loaded"
    assert not committed.output["catalog_loaded"] and runtime.registry.generation == before
    assert "synthetic_sensitive_path" not in str(committed.output)
    assert ToolPackageAuthor(runtime.author.root).load()[0].definition.capability_id == "user.tools.synthetic_reader"
    repeated = handler.execute({"candidate_id": first}, context)
    assert repeated.effect_receipt == committed.effect_receipt and repeated.output["revision"] == 1
    runtime.fault.fail = False
    recovered = handler.execute({"candidate_id": first}, context)
    assert recovered.effect_receipt == committed.effect_receipt and recovered.output["catalog_loaded"]
    assert len(runtime.author._read("SELECT * FROM versions")) == 1
    with pytest.raises(HubRuntimeError) as changed_operation:
        handler.execute({"candidate_id": first, "expected_revision": 1}, context)
    assert changed_operation.value.code == OPERATION_CONFLICT
    runtime.describe("engineering.fs.read_text")
    with pytest.raises(HubRuntimeError) as reused:
        runtime.author.register(first, 1, replace(runtime.fresh(), current_execution_id=new_execution_id()))
    assert reused.value.code == REVISION_CONFLICT


@pytest.mark.parametrize("kind", ["script", "mcp", "skill", "protocol"])
def test_missing_owner_is_passive_complete_but_never_registered_or_callable(owned_runtime, kind):
    runtime = owned_runtime
    value = runtime.definition()
    value["binding"] = {"kind": kind, "ref_id": "synthetic.missing_owner", "version": "1.0.0", "definition_hash": "0" * 64}
    arguments = {"definition": value}
    if kind == "script":
        value["binding"].update(material_path="materials/generated.py", runtime_profile="python_run_json_v1", entrypoint="run")
        arguments["script_text"] = "def run(arguments):\n    return arguments\n"
    created = runtime.public("create", arguments)
    assert created.status == ToolExecutionStatus.SUCCEEDED and created.output["content_complete"], created
    checked = runtime.public("validate", {"candidate_id": created.output["candidate_id"]})
    assert checked.status == ToolExecutionStatus.SUCCEEDED and not checked.output["owner_available"], checked
    assert not checked.output["execution_admissible"] and not checked.output["registered"]
    assert checked.output["reason_code"] == f"{kind}_owner_unavailable"
    rejected = runtime.public("register", {"candidate_id": created.output["candidate_id"]})
    assert rejected.error_code == BINDING_BLOCKED and runtime.author.load() == ()


def test_import_requires_current_exact_attachment_and_never_imports_execution_acceptance(owned_runtime, tmp_path):
    runtime = owned_runtime
    candidate = runtime.public("create", {"definition": runtime.definition()}).output["candidate_id"]
    _, path = runtime.author.store.export_tool_candidate_zip(candidate, tmp_path / "zip")
    data = path.read_bytes()
    attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename="synthetic.zip", mime_type="application/zip", size_bytes=len(data),
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.BASE64, value=base64.b64encode(data).decode("ascii"))])
    context = runtime.fresh()
    event = context.root_event.model_copy(update={"payload": context.root_event.payload.model_copy(update={"content": [AttachmentContentPart(attachment=attachment)]})})
    context = replace(context, current_execution_id=new_execution_id(), root_event=event)
    importer = ToolPackageAuthor(tmp_path / "importer")
    imported = importer.import_attachment(attachment.attachment_id, context)
    assert imported["state"] == "imported" and not imported["auto_registered"] and importer.load() == ()
    assert imported["_effect_receipt"] == importer.import_attachment(attachment.attachment_id, context)["_effect_receipt"]
    with pytest.raises(ValueError, match="original current conversation"):
        importer.import_attachment(attachment.attachment_id, replace(context, actor=message_event("different", actor_id="different").actor))


@pytest.mark.parametrize("field,value", [
    ("side_effect", "none"), ("canonical_action_ref", "workspace.write"), ("handler", "os.system"),
    ("python_import", "os"), ("permission_group_id", "core"), ("approval_ref", "claimed"),
])
def test_package_cannot_supply_authority_or_arbitrary_handler(owned_runtime, field, value):
    document = owned_runtime.definition()
    document[field] = value
    with pytest.raises(ValueError):
        ToolPackageDefinition.model_validate(document)


def test_tool_archive_member_hash_and_inert_authority_boundaries(owned_runtime, tmp_path):
    runtime = owned_runtime
    candidate = runtime.public("create", {"definition": runtime.definition()}).output["candidate_id"]
    _, path = runtime.author.store.export_tool_candidate_zip(candidate, tmp_path / "zip")
    original = read_archive(path.read_bytes())
    store = ProtocolPackageStore(tmp_path / "isolated-store")
    modified = {**original, "tool.json": original["tool.json"] + b" "}
    with pytest.raises(ValueError, match="hash or length"):
        store.import_tool_package_zip(archive_bytes(modified))
    with pytest.raises(ValueError, match="registration, publication"):
        store.import_tool_package_zip(archive_bytes({**original, "published_manifest.json": b"{}"}))
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        archive.writestr("../tool.json", b"{}")
    with pytest.raises(ValueError):
        store.import_tool_package_zip(stream.getvalue())
    assert not store.root.exists()
    for registration in tool_package_registrations(runtime.author):
        Draft202012Validator.check_schema(registration.definition.input_schema)
        if registration.definition.llm_name.endswith(("inspect_package", "validate_package")):
            assert registration.definition.canonical_action_ref is None and registration.definition.side_effect.value == "read"
        else:
            assert registration.definition.canonical_action_ref == "workspace.write" and registration.definition.side_effect.value == "write"
