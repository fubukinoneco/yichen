"""Real pinned SDK transport and original authored-tool lifecycle contracts."""
from __future__ import annotations

import base64
import hashlib
import json
import sys
import threading
from dataclasses import replace
from pathlib import Path

import pytest

from core.beichen_hub.capabilities.tool_package_author import ToolPackageAuthor
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.capabilities.tool_package_contracts import ToolPackageDefinition
from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate, save_tool_candidate
from core.beichen_hub.contracts import (
    AbilityProtocol, AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, ProtocolInterfaceKind, ProtocolInterfaceRef, ProtocolNode, ProtocolNodeType,
    ToolExecutionStatus, canonical_json_hash, new_execution_id,
)
from core.beichen_hub.sequence_protocol.dispatcher import ProtocolNodeDispatchRequest, ProtocolNodeDispatchStatus
from core.beichen_hub.sequence_protocol.invocation_journal import InMemoryProtocolInvocationJournal, ProtocolInvocationPin
from core.beichen_hub.sequence_protocol.managed_mcp_admission import MCP_CONFIG_PATH
from core.beichen_hub.sequence_protocol.managed_mcp_client import ManagedMcpClient
from core.beichen_hub.sequence_protocol.managed_mcp_node import ManagedMcpNodePort
from core.beichen_hub.sequence_protocol.managed_mcp_owner import ManagedMcpOwner, mcp_operation_id
from core.beichen_hub.sequence_protocol.package import ProtocolPackageStore
from core.beichen_hub.governance import (
    STRANGER_GROUP_ID, EffectAuthorizationRequest, GovernanceService, HardPermission,
    InMemoryGovernanceRepository, PermissionGroup, PrincipalRef,
)
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from .test_capability_executor import setup_executor
from .test_tool_package_lifecycle import owned_runtime  # noqa: F401


SERVER_PATH = Path(__file__).with_name("mcp_synthetic_server.py")
INPUT_SCHEMA = {"type": "object", "properties": {
    "value": {"type": "integer"}, "mode": {"type": "string"},
    "payload_size": {"type": "integer", "minimum": 0, "maximum": 1048576}},
    "required": ["value"], "additionalProperties": False}
OUTPUT_SCHEMA = {"type": "object", "properties": {
    "value": {"type": "integer"}, "pid": {"type": "integer"}, "calls": {"type": "integer"},
    "secret_inherited": {"type": "boolean"}, "payload": {"type": "string"}},
    "required": ["value", "pid", "calls", "secret_inherited", "payload"], "additionalProperties": False}


class RecordingClient(ManagedMcpClient):
    def __init__(self) -> None:
        self.outcomes = []
        self.call_boundary = threading.Event()

    def call(self, target, arguments, **kwargs):
        before_call = kwargs["before_call"]
        def boundary():
            before_call()
            self.call_boundary.set()
        kwargs["before_call"] = boundary
        result = super().call(target, arguments, **kwargs)
        self.outcomes.append(result)
        return result


def make_owner(tmp_path, authorizer=None):
    client = RecordingClient()
    owner = ManagedMcpOwner(workspace_root=tmp_path / "owner-data", client=client,
        authorizer=authorizer or (lambda context, action: None))
    return owner, client


def make_package(tmp_path, owner, *, timeout=15, drift=False):
    config = {"configuration_version": 1, "transport": "stdio", "connection_id": "synthetic_connection",
        "connection_version": "1", "server_name": "Beichen synthetic MCP", "server_version": "1",
        "tool_name": "bounded_tool", "program": {"path": str(Path(sys.executable).resolve()),
            "sha256": hashlib.sha256(Path(sys.executable).resolve().read_bytes()).hexdigest()},
        "arguments": ["-I", {"material_path": "materials/server.py"}] + (["--drift"] if drift else []),
        "server_output_schema": OUTPUT_SCHEMA, "timeout_seconds": timeout}
    envelope = {"type": "object", "properties": {
        "content": {"type": "array", "maxItems": 256, "items": {"type": "object"}},
        "structuredContent": OUTPUT_SCHEMA, "isError": {"type": "boolean"}, "_meta": {"type": "object"}},
        "required": ["content", "isError", "structuredContent"], "additionalProperties": False}
    definition = ToolPackageDefinition.model_validate({"package_id": "user.tools.synthetic_mcp", "version": "1",
        "llm_name": "user_tool_synthetic_mcp", "display_name": "Actual local MCP",
        "description": "A tracked SDK server proving the actual runtime and owner contracts.",
        "input_schema": INPUT_SCHEMA, "output_schema": envelope,
        "binding": {"kind": "mcp", "ref_id": "synthetic_mcp", "version": "1"}})
    materials = {MCP_CONFIG_PATH: json.dumps(config).encode(), "materials/server.py": SERVER_PATH.read_bytes()}
    pin = owner.candidate_pin(definition=definition, materials=materials)
    definition = definition.model_copy(update={"binding": definition.binding.model_copy(update={"definition_hash": canonical_json_hash(pin)})})
    store = ProtocolPackageStore(tmp_path / "candidates")
    manifest, _ = save_tool_candidate(store, definition, materials=materials)
    return load_tool_candidate(store, "tool_" + manifest.manifest_hash)


def context(tmp_path):
    registry, executor, _, _, ctx = setup_executor(tmp_path, ())
    executor.stop()
    registry.stop()
    return replace(ctx, current_execution_id="exec_synthetic_mcp_parent")


def admission(owner, triple, ctx):
    definition, manifest, files = triple
    return owner.admit_candidate(definition=definition, manifest=manifest, materials=files, context=ctx)


def passive(owner, triple, ctx=None):
    definition, manifest, files = triple
    return owner.resolve(definition=definition, manifest=manifest, materials=files, context=ctx)


def assert_closed(receipt):
    transport = receipt["transport"]
    assert transport["opened"] and transport["closed"] and transport["process_exit_verified"]
    assert isinstance(transport["process_id"], int) and isinstance(transport["exit_code"], int)
    assert transport["process_tree_exit_verified"] is False


@pytest.mark.parametrize("same_callback", [True, False])
def test_current_authorizer_deduplicates_only_identical_objects_at_each_boundary(tmp_path, same_callback):
    from core.beichen_hub.sequence_protocol.managed_mcp_admission import candidate_target
    calls = []

    def first(ctx, action):
        calls.append(("first", ctx.current_execution_id, action))

    def second(ctx, action):
        calls.append(("second", ctx.current_execution_id, action))

    owner, client = make_owner(tmp_path, first)
    definition, _, files = make_package(tmp_path, owner)
    target, ctx = candidate_target(owner, definition, files), context(tmp_path)
    extra = first if same_callback else second
    owner._authorize(target, ctx, extra)
    assert [name for name, _, _ in calls] == (["first"] if same_callback else ["first", "second"])
    owner._authorize(target, ctx, extra)
    assert len(calls) == (2 if same_callback else 4)
    assert all(action == "process.control" for _, _, action in calls)
    assert client.outcomes == []


def test_real_admission_call_raw_receipt_replay_and_passive_restart(tmp_path, monkeypatch):
    monkeypatch.setenv("PGPASSWORD", "synthetic-secret-not-exported")
    monkeypatch.setenv("OPENAI_API_KEY", "synthetic-secret-not-exported")
    monkeypatch.setenv("YICHEN_SIDECAR_SESSION_TOKEN", "synthetic-secret-not-exported")
    authorizations = []
    owner, client = make_owner(tmp_path, lambda ctx, action: authorizations.append((ctx.source.adapter, ctx.actor.external_id, action)))
    triple, ctx = make_package(tmp_path, owner), context(tmp_path)
    assert not passive(owner, triple, ctx).execution_admissible and client.outcomes == []
    assert admission(owner, triple, ctx).execution_admissible
    assert len(client.outcomes) == 1
    assert client.outcomes[0].reason_code == "mcp_discovery_completed" and not client.outcomes[0].call_started
    assert_closed(client.outcomes[0].receipt)
    resolution = passive(owner, triple, ctx)
    assert resolution.execution_admissible and resolution.effect_profile.canonical_action_ref == "process.control"
    assert resolution.effect_profile.side_effect.value == "process"
    handler = resolution.handler
    result = handler.execute({"value": 41, "payload_size": 48 * 1024}, ctx)
    assert result.output["structuredContent"]["value"] == 42
    assert result.output["structuredContent"]["secret_inherited"] is False
    assert result.output["structuredContent"]["calls"] == 1
    assert len(result.output["structuredContent"]["payload"]) == 48 * 1024
    assert len(client.outcomes) == 2
    observed = client.outcomes[-1]
    assert_closed(observed.receipt)
    server_pid, owned_pid = result.output["structuredContent"]["pid"], observed.receipt["transport"]["process_id"]
    if sys.platform == "win32" and sys.prefix != sys.base_prefix and server_pid != owned_pid:
        # Windows venv's redirector is the SDK-owned process; the server is its direct child.
        assert result.output["_meta"]["parent_pid"] == owned_pid
    else:
        assert server_pid == owned_pid
    assert observed.receipt["call_count"] == 1 and observed.receipt["automatic_replay"] is False
    assert result.effect_receipt is not None
    saved = owner.read_operation_receipt(result.effect_receipt.result_ref, expected_hash=result.effect_receipt.result_hash)
    assert saved["mcp_receipt"]["raw_result"] == observed.result
    assert saved["effect_status"] == "mcp_call_returned" and "committed_at" not in saved
    assert authorizations and all(item == (ctx.source.adapter, ctx.actor.external_id, "process.control")
        for item in authorizations)
    count = len(client.outcomes)
    replay = owner.execute(handler.target, {"value": 41}, ctx,
        operation_id=mcp_operation_id(str(ctx.current_execution_id), handler.target.binding_hash))
    assert replay.status == ProtocolNodeDispatchStatus.UNCERTAIN and replay.reason_code == "mcp_operation_replay_forbidden"
    assert replay.receipt["prior_receipt"] == saved and replay.receipt["automatic_replay"] is False
    assert len(client.outcomes) == count
    restarted = ManagedMcpOwner(workspace_root=owner.workspace_root, authorizer=owner.authorizer, client=client)
    assert passive(restarted, triple).execution_admissible and len(client.outcomes) == count


@pytest.mark.parametrize("mode,reason", [("invalid_schema", "mcp_output_schema_invalid"), ("error", "mcp_tool_error"),
    ("disconnect", "mcp_call_failed"), ("stdout", "mcp_frame_limit"), ("stderr", "mcp_session_output_limit")])
def test_actual_failed_calls_do_not_assert_no_effect_or_replay(tmp_path, mode, reason):
    owner, client = make_owner(tmp_path)
    triple, ctx = make_package(tmp_path, owner), context(tmp_path)
    resolution = admission(owner, triple, ctx)
    assert resolution.execution_admissible, resolution.issues
    result = owner.execute(resolution.handler.target, {"value": 1, "mode": mode}, ctx,
        operation_id=mcp_operation_id(mode, str(ctx.current_execution_id)))
    assert result.status == ProtocolNodeDispatchStatus.UNCERTAIN and result.reason_code == reason
    outcome = client.outcomes[-1]
    assert outcome.call_started and outcome.receipt["call_count"] == 1
    assert_closed(outcome.receipt)
    if mode in {"invalid_schema", "error"}:
        assert result.receipt["mcp_receipt"]["raw_result"]["structuredContent"]["calls"] == 1


def test_deadline_and_cancellation_close_real_process_with_call_unknown(tmp_path):
    owner, client = make_owner(tmp_path)
    triple, ctx = make_package(tmp_path, owner, timeout=3), context(tmp_path)
    resolution = admission(owner, triple, ctx)
    assert resolution.execution_admissible, resolution.issues
    timeout = owner.execute(resolution.handler.target, {"value": 1, "mode": "wait"}, ctx,
        operation_id=mcp_operation_id("timeout"))
    assert timeout.status == ProtocolNodeDispatchStatus.UNCERTAIN and timeout.reason_code == "mcp_timeout"
    assert_closed(client.outcomes[-1].receipt)
    cancelled = threading.Event()
    client.call_boundary.clear()
    def cancel_after_call():
        if client.call_boundary.wait(15):
            cancelled.set()
    watcher = threading.Thread(target=cancel_after_call, daemon=True)
    watcher.start()
    try:
        result = owner.execute(resolution.handler.target, {"value": 1, "mode": "wait"}, ctx,
            operation_id=mcp_operation_id("cancel"), cancellation_check=cancelled.is_set)
    finally:
        watcher.join(timeout=15)
    assert result.status == ProtocolNodeDispatchStatus.UNCERTAIN and result.reason_code == "mcp_cancelled"
    assert_closed(client.outcomes[-1].receipt)


def test_schema_pin_permissions_revocation_and_program_pin_are_live(tmp_path):
    calls = []
    deny = False
    def authorize(ctx, action):
        calls.append(action)
        return "original_m4_process_denied" if deny else None
    owner, client = make_owner(tmp_path, authorize)
    ctx = context(tmp_path)
    drifted = make_package(tmp_path / "drift", owner, drift=True)
    with pytest.raises(HubRuntimeError) as caught:
        admission(owner, drifted, ctx)
    assert caught.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
    assert caught.value.details["reason_code"] == "mcp_tool_schema_pin_mismatch"
    assert not client.outcomes[-1].call_started
    triple = make_package(tmp_path, owner)
    resolution = admission(owner, triple, ctx)
    assert resolution.execution_admissible
    count = len(client.outcomes)
    deny = True
    result = owner.execute(resolution.handler.target, {"value": 1}, ctx, operation_id=mcp_operation_id("denied"))
    assert result.status == ProtocolNodeDispatchStatus.BLOCKED and result.reason_code == "original_m4_process_denied"
    assert len(client.outcomes) == count
    deny = False
    target = resolution.handler.target
    source = next(item.path for item in target.connection.artifacts if item.path.name == "server.py")
    source.write_bytes(source.read_bytes() + b"\n# changed bytes\n")
    invalid = owner.execute(target, {"value": 1}, ctx, operation_id=mcp_operation_id("changed"))
    assert invalid.reason_code == "mcp_program_pin_mismatch" and not client.outcomes[-1].call_started
    assert not client.outcomes[-1].receipt["transport"]["opened"]


def test_public_import_register_call_and_owned_node_use_actual_admission(owned_runtime, tmp_path):
    runtime = owned_runtime
    owner, client = make_owner(tmp_path)
    runtime.author.binding_resolver.mcp_owner = owner
    definition, _, files = make_package(tmp_path, owner)
    manifest, path = runtime.author.store.save_tool_candidate(definition,
        materials={key: value for key, value in files.items() if key.startswith("materials/")})
    candidate = path.name
    _, exported = runtime.author.store.export_tool_candidate_zip(candidate, tmp_path / "exports")
    data = exported.read_bytes()
    attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename="actual-mcp.zip", mime_type="application/zip",
        size_bytes=len(data), locators=[AttachmentLocator(kind=AttachmentLocatorKind.BASE64, value=base64.b64encode(data).decode("ascii"))])
    ctx = runtime.fresh()
    event = ctx.root_event.model_copy(update={"payload": ctx.root_event.payload.model_copy(
        update={"content": [AttachmentContentPart(attachment=attachment)]})})
    imported = runtime.author.import_attachment(attachment.attachment_id,
        replace(ctx, root_event=event, current_execution_id=new_execution_id()))
    assert not imported["auto_registered"] and client.outcomes == []
    assert not runtime.author.validate(imported["candidate_id"], runtime.fresh())["execution_admissible"]
    registered = runtime.public("register", {"candidate_id": imported["candidate_id"]})
    assert registered.status == ToolExecutionStatus.SUCCEEDED, registered
    assert len(client.outcomes) == 1 and not client.outcomes[0].call_started
    runtime.describe(definition.package_id)
    used = runtime.call(definition.llm_name, {"value": 41})
    assert used.status == ToolExecutionStatus.SUCCEEDED and used.output["structuredContent"]["value"] == 42, used
    node = ProtocolNode(node_id="mcp", node_type=ProtocolNodeType.MCP, title="Actual MCP",
        interface_ref=ProtocolInterfaceRef(kind=ProtocolInterfaceKind.MCP, ref_id=definition.binding.ref_id))
    protocol = AbilityProtocol(protocol_id="synthetic.actual_mcp", protocol_name="Actual MCP", version="1",
        description="An original accepted MCP binding", entry_node="mcp", nodes=[node])
    ctx = replace(runtime.fresh(), current_execution_id=new_execution_id())
    request = ProtocolNodeDispatchRequest(protocol=protocol, node=node, context={"value": 41},
        protocol_invocation_id="protocol_actual_mcp", owner_context=ctx)
    journal = InMemoryProtocolInvocationJournal()
    journal.begin(ProtocolInvocationPin(invocation_id=request.protocol_invocation_id, protocol_id=protocol.protocol_id,
        protocol_version="1", caller_binding={}))
    port = ManagedMcpNodePort(owner=owner, binding_resolver=lambda request: runtime.author.resolve_owned_binding(definition.binding,
        request.owner_context, binding_hash=runtime.author.binding_hash(definition, manifest)),
        authorizer=lambda context, action: None, invocation_journal=journal, argument_resolver=lambda request: request.context)
    result = port.dispatch(request)
    assert result.status == ProtocolNodeDispatchStatus.COMPLETED and result.child_receipt["mcp_receipt"]["call_started"], result
    assert result.child_receipt["parent_operation_id"] == ctx.current_execution_id
    runtime.public("unregister", {"package_id": definition.package_id, "expected_revision": 1})
    count = len(client.outcomes)
    blocked = port.dispatch(request)
    assert blocked.status == ProtocolNodeDispatchStatus.BLOCKED and len(client.outcomes) == count
    restarted = ToolPackageAuthor(runtime.author.root, binding_resolver=runtime.author.binding_resolver)
    assert len(restarted.load()) == 1 and not restarted.load()[0].definition.llm_callable


def test_typed_configuration_cannot_claim_effects_secrets_or_install_dependencies(tmp_path):
    owner, client = make_owner(tmp_path)
    definition, manifest, files = make_package(tmp_path, owner)
    for field, value in (("side_effect", "read"), ("canonical_action_ref", "workspace.write"),
                         ("environment", {"OPENAI_API_KEY": "not-a-real-secret"}), ("install", ["pip", "install"])):
        config = json.loads(files[MCP_CONFIG_PATH])
        config[field] = value
        materials = {**files, MCP_CONFIG_PATH: json.dumps(config).encode()}
        assert not owner.admit_candidate(definition=definition, manifest=manifest, materials=materials,
            context=context(tmp_path)).execution_admissible
    assert client.outcomes == []


def test_current_original_m4_authorizes_qq_person_and_rechecks_changed_group(tmp_path):
    repository = InMemoryGovernanceRepository()
    principal = PrincipalRef.person("PID_" + "1" * 26)
    group_id = "PGR_" + "2" * 26
    repository.upsert_group(PermissionGroup(group_id=group_id, name="Synthetic actual MCP process group",
        soft_prompt_description="Original M4 policy, without a channel restriction.",
        hard_permissions=frozenset({HardPermission.PROCESS_CONTROL})))
    repository.assign_person_group(principal.principal_id, group_id)
    service = GovernanceService(repository)
    decisions = []
    def authorize(context, action):
        decision = service.authorize_effect(EffectAuthorizationRequest(
            principal=PrincipalRef.person(context.governance_caller_binding.principal_id), permission=HardPermission(action)))
        decisions.append(decision)
        return None if decision.allowed else decision.code
    owner, client = make_owner(tmp_path, authorize)
    ctx = context(tmp_path)
    ctx = replace(ctx, source=ctx.source.model_copy(update={"adapter": "qq"}),
        governance_caller_binding=GovernanceCallerBinding(run_id=ctx.run_id, principal_id=principal.principal_id,
            permission_group_id=group_id, governance_revision=1))
    resolution = admission(owner, make_package(tmp_path, owner), ctx)
    assert resolution.execution_admissible
    result = resolution.handler.execute({"value": 41}, ctx)
    assert result.output["structuredContent"]["value"] == 42
    count = len(client.outcomes)
    repository.assign_person_group(principal.principal_id, STRANGER_GROUP_ID)
    denied = owner.execute(resolution.handler.target, {"value": 41}, ctx, operation_id=mcp_operation_id("current-m4-denied"))
    assert denied.status == ProtocolNodeDispatchStatus.BLOCKED and denied.reason_code == "hard_permission_missing"
    assert decisions[-1].governance_revision > decisions[0].governance_revision
    assert len(client.outcomes) == count
