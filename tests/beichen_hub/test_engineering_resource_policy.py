from __future__ import annotations

import hashlib
import os
import threading
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub import EngineeringCapabilityProvider, ToolCallItem, ToolExecutionStatus
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.contracts import (
    CapabilityDefinition, CapabilitySideEffect, ControlMode,
    ProtocolInterfaceKind, ProtocolInterfaceRef, ProtocolNode, ProtocolNodeType, new_execution_id,
)
from core.beichen_hub.errors import HUB_ENGINEERING_HASH_MISMATCH, HubRuntimeError
from core.beichen_hub.sequence_protocol.dispatcher import CapabilityExecutorNodePort, ProtocolNodeDispatcher
from core.beichen_hub.sequence_protocol.node_arguments import resolve_node_arguments

from .test_capability_executor import setup_executor
from .test_sequence_protocol_dispatcher import _protocol, _runtime


@pytest.fixture
def engineering(tmp_path):
    root = tmp_path / "profile"
    (root / "documents").mkdir(parents=True)
    (root / "documents/notes.md").write_bytes(b"original\n")
    allowed, observed = {"PID_A": True, "PID_B": False}, []

    def authorize(binding, permission):
        observed.append((binding.principal_id, permission.value))
        return allowed[binding.principal_id]

    policy = BeichenAuthorizationCapabilityPolicy(effect_authorizer=authorize)
    provider = EngineeringCapabilityProvider(project_root=str(root), workspace_root=str(root))
    provider.bind_resource_policy(policy)
    registry, executor, recorder, catalog, context = setup_executor(tmp_path, provider.load(), policy=policy)
    context = replace(context, governance_caller_binding=GovernanceCallerBinding(
        run_id=context.run_id, principal_id="PID_A", permission_group_id="group-fixture", governance_revision=1))

    def call(name, arguments, current=None):
        return executor.execute_ordered([ToolCallItem(tool_name=name, arguments=arguments)],
            catalog=catalog, context=current or context).results[0]

    yield SimpleNamespace(root=root, provider=provider, registry=registry, executor=executor,
        recorder=recorder, catalog=catalog, context=context, call=call, allowed=allowed, observed=observed)
    executor.stop()
    registry.stop()


def _arguments(operation, path):
    revision = hashlib.sha256(b"original\n").hexdigest()
    return {"path": path, **{
        "documents_append_text": {"expected_revision": revision, "content": "new\n"},
        "documents_replace_text": {"expected_revision": revision,
            "replacements": [{"old": "original", "new": "new", "expected_count": 1}]},
        "fs_write_text": {"content": "new\n"},
        "fs_replace_text": {"replacements": [{"old": "original", "new": "new", "expected_count": 1}]},
        "fs_edit_text": {"expected_revision": revision, "content": "new\n"},
    }[operation]}


@pytest.mark.parametrize("sequence", [False, True])
@pytest.mark.parametrize("operation", ["documents_append_text", "documents_replace_text", "fs_write_text", "fs_replace_text", "fs_edit_text"])
@pytest.mark.parametrize("alias", ["relative", "absolute", "dot"])
def test_same_physical_document_uses_same_current_hard_permission(engineering, sequence, operation, alias):
    env = engineering
    path = "notes.md" if operation.startswith("documents_") else "documents/notes.md"
    if not operation.startswith("documents_"):
        path = str(env.root / path) if alias == "absolute" else "./documents/./notes.md" if alias == "dot" else path
    arguments = _arguments(operation, path)
    for allowed in (False, True):
        env.allowed["PID_A"] = allowed
        env.observed.clear()
        if sequence:
            definition = next(item for item in env.catalog.capabilities if item.llm_name == "engineering_" + operation)
            node = ProtocolNode(node_id="write", node_type=ProtocolNodeType.TOOL, title="Write",
                interface_ref=ProtocolInterfaceRef(kind=ProtocolInterfaceKind.TOOL, ref_id=definition.capability_id),
                metadata={"argument_bindings": {key: {"literal": value} for key, value in arguments.items()}})
            protocol = _protocol(node)
            port = CapabilityExecutorNodePort(executor=env.executor,
                context_factory=lambda request: request.owner_context,
                argument_resolver=lambda request: resolve_node_arguments(request.node, request.context))
            result = _runtime(protocol, dispatcher=ProtocolNodeDispatcher({ProtocolNodeType.TOOL: port})).run(
                protocol.protocol_id, owner_context=replace(env.context, current_execution_id=new_execution_id()))
            assert result.status == ("completed" if allowed else "failed"), result
            assert result.node_receipts[0]["status"] == ("succeeded" if allowed else "denied")
        else:
            result = env.call("engineering_" + operation, arguments)
            assert result.status == (ToolExecutionStatus.SUCCEEDED if allowed else ToolExecutionStatus.DENIED), result
        assert env.observed and set(env.observed) == {("PID_A", "workspace.write")}
        assert (env.root / "documents/notes.md").read_bytes() != b"original\n" if allowed else (env.root / "documents/notes.md").read_bytes() == b"original\n"


def test_unbound_public_document_owner_fails_closed_but_non_document_is_unchanged(tmp_path):
    root = tmp_path / "root"
    root.mkdir()
    provider = EngineeringCapabilityProvider(project_root=str(root), workspace_root=str(root))
    registry, executor, _, catalog, context = setup_executor(tmp_path, provider.load())
    try:
        for path, expected in (("documents/notes.md", ToolExecutionStatus.DENIED), ("ordinary.txt", ToolExecutionStatus.SUCCEEDED)):
            result = executor.execute_ordered([ToolCallItem(tool_name="engineering_fs_write_text",
                arguments={"path": path, "content": "new", "create_parents": True})], catalog=catalog, context=context).results[0]
            assert result.status == expected, result
        assert not (root / "documents").exists()
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize("binding", ["missing", "mismatched"])
def test_unbound_direct_public_handler_cannot_reuse_a_trusted_internal_service(engineering, binding):
    registration = next(item for item in engineering.provider.load()
                        if item.definition.llm_name == "engineering_fs_write_text")
    context = engineering.context
    if binding == "mismatched":
        result = engineering.call("engineering_fs_write_text", {"path": "documents/notes.md", "content": "original\n"})
        assert result.status == ToolExecutionStatus.SUCCEEDED
        request = engineering.recorder.requests[-1][0]
        context = replace(context, current_execution_id=request.execution_id, current_execution_request=request)
    with pytest.raises(HubRuntimeError) as error:
        registration.handler.execute({"path": "documents/notes.md", "content": "bad"}, context)
    assert error.value.details["disposition"] == "no_effect"
    assert (engineering.root / "documents/notes.md").read_bytes() == b"original\n"


def test_revoke_at_commit_refuses_all_content_changes(engineering, monkeypatch):
    env = engineering
    original = env.provider.files._atomic_write

    def revoke(*args, **kwargs):
        env.allowed["PID_A"] = False
        return original(*args, **kwargs)

    monkeypatch.setattr(env.provider.files, "_atomic_write", revoke)
    result = env.call("engineering_fs_write_text", _arguments("fs_write_text", "documents/notes.md"))
    assert result.status == ToolExecutionStatus.FAILED
    assert result.error_code == "beichen_governance_effect_denied"
    assert result.output == {"disposition": "no_effect", "resource_effect_started": False}
    assert (env.root / "documents/notes.md").read_bytes() == b"original\n"
    assert not list((env.root / "documents").glob("*.tmp"))


def test_revoke_after_commit_does_not_claim_no_effect(engineering, monkeypatch):
    env = engineering
    original = os.replace

    def revoke_after(source, destination):
        original(source, destination)
        env.allowed["PID_A"] = False

    monkeypatch.setattr("core.beichen_hub.capabilities.engineering.filesystem.os.replace", revoke_after)
    result = env.call("engineering_fs_write_text", _arguments("fs_write_text", "documents/notes.md"))
    assert result.status == ToolExecutionStatus.SUCCEEDED, result
    assert (env.root / "documents/notes.md").read_bytes() == b"new\n"


def test_concurrent_subjects_keep_execution_local_resource_authority(engineering, monkeypatch):
    env = engineering
    second = replace(env.context, governance_caller_binding=replace(env.context.governance_caller_binding, principal_id="PID_B"))
    barrier = threading.Barrier(2)
    original = env.provider.resource_policy.require_write
    seen = set()
    lock = threading.Lock()

    def overlap(request, definition, context):
        subject = context.governance_caller_binding.principal_id
        assert request.arguments["path"] == f"documents/{subject}.md"
        with lock:
            first = subject not in seen
            seen.add(subject)
        if first:
            barrier.wait(timeout=10)
        return original(request, definition, context)

    monkeypatch.setattr(env.provider.resource_policy, "require_write", overlap)
    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(env.call, "engineering_fs_write_text", {"path": f"documents/{subject}.md", "content": subject}, context)
                   for subject, context in (("PID_A", env.context), ("PID_B", second))]
        results = [future.result(timeout=15) for future in futures]
    assert [result.status for result in results] == [ToolExecutionStatus.SUCCEEDED, ToolExecutionStatus.DENIED]
    assert (env.root / "documents/PID_A.md").read_text() == "PID_A"
    assert not (env.root / "documents/PID_B.md").exists()
    assert env.provider.resolver._directory_use.get() is None
    assert env.provider.resolver._resource_check.get() is None


def test_independently_granted_external_file_does_not_gain_document_gate(tmp_path):
    from .test_tool_approval_directory_access import build, close, grant
    _, outside, _, provider, runtime, call = build(tmp_path)
    observed = []
    provider.bind_resource_policy(BeichenAuthorizationCapabilityPolicy(
        effect_authorizer=lambda binding, permission: observed.append(permission) or False))
    try:
        grant(call, outside, "read_write")
        result = call("engineering_fs_write_text", {"path": str(outside / "a.txt"), "content": "independent"})
        assert result.status == ToolExecutionStatus.SUCCEEDED, result
        assert (outside / "a.txt").read_text() == "independent"
        assert observed == []
    finally:
        close(runtime)


def test_new_read_edit_cas_rejects_stale_read_without_changing_blind_overwrite(engineering):
    env = engineering
    read = env.call("engineering_fs_read_for_edit", {"path": "documents/notes.md"})
    assert read.status == ToolExecutionStatus.SUCCEEDED
    assert read.output["content"] == "original\n"
    assert "sha256" not in read.output and read.output["revision"] == hashlib.sha256(b"original\n").hexdigest()
    assert env.call("engineering_fs_write_text", {"path": "documents/notes.md", "content": "other writer"}).status == ToolExecutionStatus.SUCCEEDED
    stale = env.call("engineering_fs_edit_text", {"path": "documents/notes.md", "expected_revision": read.output["revision"], "content": "stale edit"})
    assert stale.error_code == HUB_ENGINEERING_HASH_MISMATCH
    assert (env.root / "documents/notes.md").read_text() == "other writer"
    fresh = env.call("engineering_fs_read_for_edit", {"path": "documents/notes.md"})
    saved = env.call("engineering_fs_edit_text", {"path": "documents/notes.md", "expected_revision": fresh.output["revision"], "content": "fresh edit"})
    assert saved.status == ToolExecutionStatus.SUCCEEDED
    assert saved.output["revision"] == hashlib.sha256(b"fresh edit").hexdigest()
    assert env.call("engineering_fs_edit_text", {"path": "documents/notes.md", "content": "missing revision"}).status == ToolExecutionStatus.FAILED


def test_legacy_overwrite_and_replace_definition_pins_are_unchanged(engineering):
    path = {"type": "string", "minLength": 1, "maxLength": 4096}
    schemas = {
        "write_text": ({"path": path, "content": {"type": "string"}, "create_parents": {"type": "boolean"}}, ["path", "content"],
                       "新建或原子覆盖 UTF-8 文件；覆盖前由宿主绑定现有文件的当前状态。"),
        "replace_text": ({"path": path, "replacements": {"type": "array", "minItems": 1, "maxItems": 100,
            "items": {"type": "object", "properties": {"old": {"type": "string", "minLength": 1}, "new": {"type": "string"},
                "expected_count": {"type": "integer", "minimum": 1}}, "required": ["old", "new", "expected_count"], "additionalProperties": False}}},
            ["path", "replacements"], "精确替换文本并原子保存；宿主先绑定当前文件，再核验每项预期匹配次数。"),
    }
    for operation, (properties, required, description) in schemas.items():
        original = CapabilityDefinition(capability_id=f"engineering.fs.{operation}", llm_name=f"engineering_fs_{operation}",
            description=description, input_schema={"type": "object", "properties": properties, "required": required, "additionalProperties": False},
            output_schema={"type": "object"}, strict=False, side_effect=CapabilitySideEffect.WRITE,
            allowed_control_modes=(ControlMode.WORKSPACE, ControlMode.PROJECT))
        actual = next(item.definition for item in engineering.provider.load() if item.definition.capability_id == original.capability_id)
        assert actual.definition_hash == original.definition_hash


def test_hardlink_alias_outside_documents_cannot_mutate_protected_object(engineering):
    env = engineering
    alias = env.root / "alias.md"
    os.link(env.root / "documents/notes.md", alias)
    env.allowed["PID_A"] = False
    result = env.call("engineering_fs_write_text", {"path": "alias.md", "content": "bad"})
    assert result.status == ToolExecutionStatus.FAILED
    assert result.error_code == "HUB-ENGINEERING-PATH-INVALID"
    assert (env.root / "documents/notes.md").read_bytes() == b"original\n"
