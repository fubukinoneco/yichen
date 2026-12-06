from __future__ import annotations

import json
from uuid import uuid4

import pytest

from core.conversation_framework import FRAMEWORK_OPERATIONS
from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_INVOKE
from core.yichen_llm_workbench.v2.plugins.manifest import load_package
from core.yichen_llm_workbench.v2.plugins.mcp_host import MCPAttemptStore
from core.yichen_llm_workbench.v2.plugins.mcp_registry import MCPStoredRoute, _Registry
from core.yichen_llm_workbench.v2.plugins.mcp_transport import DiscoveredMCPTool, MCPEndpoint, MCPServiceError

from .test_sidecar_runtime import _call, _runtime


def test_durable_attempt_intent_fences_replay_after_restart(tmp_path):
    root = tmp_path / "attempts"
    scope = ("approved-server", "a" * 64, "exact_tool")
    attempts = MCPAttemptStore(root)
    assert attempts.lookup(scope, "idempotency", "attempt", "b" * 64) is None
    attempts.begin(scope, "idempotency", "attempt", "b" * 64)
    restored = MCPAttemptStore(root)
    assert restored.lookup(scope, "idempotency", "attempt", "b" * 64) is False
    with pytest.raises(MCPServiceError, match="plugin_mcp_attempt_already_started"):
        restored.begin(scope, "idempotency", "attempt", "b" * 64)
    with pytest.raises(MCPServiceError, match="plugin_mcp_attempt_conflict"):
        restored.lookup(scope, "idempotency", "attempt", "c" * 64)


def test_production_native_legacy_plugin_mcp_preserves_history_but_never_exposes_a_tool(tmp_path):
    runtime, *_ = _runtime(tmp_path, configured=False)
    source = tmp_path / "plugin"
    source.mkdir()
    endpoint = "http://127.0.0.1:65534/mcp"
    (source / "yichen-plugin.json").write_text(json.dumps({
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "mcp.fixture", "version": "1",
        "display_name": "Historic MCP fixture", "files": ["service.json"], "mcp_configs": ["service.json"],
    }), encoding="utf-8")
    (source / "service.json").write_text(json.dumps({"schema_id": "yichen.llm_workbench.plugin-mcp.v1",
        "transport": "streamable_http", "endpoint": endpoint, "tools": ["echo"]}), encoding="utf-8")
    route = MCPStoredRoute.make(route_id=uuid4().hex, plugin_id="mcp.fixture", package_digest=load_package(source).digest,
        declaration="service.json", workspace_id="native-workspace", subject_id="native-principal",
        target=MCPEndpoint.parse(endpoint), tools=(DiscoveredMCPTool(name="echo", description="Echo",
            input_schema={"type": "object"}, output_schema=None),), conversation_policy_tools=("echo",))
    legacy = runtime._roots.data_root / "conversation_plugin_mcp"
    legacy.mkdir(parents=True)
    registry = legacy / "registrations.json"
    registry.write_text(_Registry(routes={route.route_id: route}).model_dump_json(), encoding="utf-8")
    attempts = MCPAttemptStore(legacy / "attempts")
    prior_scope = ("plugin-mcp:" + route.route_id, route.configuration_sha256, "echo")
    attempts.begin(prior_scope, "prior-owned-attempt", "attempt", "b" * 64)
    before = {path.relative_to(legacy): path.read_bytes() for path in legacy.rglob("*.json")}

    def transport(**kwargs):
        assert kwargs["operation"] == NATIVE_CALLBACK and kwargs["payload"]["action"] == "plugin.select-directory"
        return {"path": str(source)}

    def envelope(operation, payload):
        return {"owner_person_id": "native-person", "subject_id": "native-principal", "workspace_id": "native-workspace",
                "identity_epoch": "native-epoch", "operation": "conversation.framework." + operation, "payload": payload}

    def native(operation, *, failure=None, **payload):
        response = _call(runtime, NATIVE_INVOKE, envelope(operation, payload))
        if failure is None:
            assert response.failure is None, response.failure
            return response.completed
        assert response.failure is not None and response.failure[0].endswith(failure), response.failure

    runtime._host_gateway.request = transport
    runtime.start()
    try:
        preview = native("plugin.import.preview", request_id=uuid4().hex)
        installed = native("plugin.import.commit", mutation_id=uuid4().hex,
            preview_id=preview["preview_id"], expected_revision=preview["revision"])
        assert installed["plugin"]["mcp_state"] == "unavailable"
        native("plugin.enable", plugin_id=route.plugin_id, enabled=True,
               expected_revision=installed["revision"], mutation_id=uuid4().hex, failure="plugin_owner_admission_required")
        where = {"plugin_id": route.plugin_id, "expected_digest": route.package_digest}
        assert native("plugin.mcp.list", **where)["routes"] == [route.project()]
        assert "conversation.framework.plugin.mcp.probe" not in FRAMEWORK_OPERATIONS
        code = "plugin_dependency_mcp_owner_unavailable"
        native("plugin.mcp.probe", **where, request_id=uuid4().hex, declaration=route.declaration, failure=code)
        native("plugin.mcp.commit", preview_id=uuid4().hex, expected_sha256=route.configuration_sha256, failure=code)
        native("plugin.mcp.revoke", **where, route_id=route.route_id, expected_sha256=route.configuration_sha256, failure=code)
        row = native("session.create", mutation_id=uuid4().hex, title="Historical endpoint", project_id=None,
                     permission_mode="full")["session"]
        binding_ref = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        owner = runtime._interactive_framework
        with owner.invocation(envelope("plugin.list", {})):
            assert owner.issue_binding(**binding_ref).read_plugin_mcp() is None
    finally:
        runtime.stop()
    assert before == {path.relative_to(legacy): path.read_bytes() for path in legacy.rglob("*.json")}
    assert not (legacy / "registrations.lock").exists() and not (legacy / "scratch").exists()
    assert attempts.lookup(prior_scope, "prior-owned-attempt", "attempt", "b" * 64) is False
