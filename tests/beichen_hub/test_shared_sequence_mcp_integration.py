"""Original accepted MCP target and real Workbench approval over loopback."""
from __future__ import annotations

import json
from shutil import copytree
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.contracts import ToolExecutionStatus, canonical_json_hash
from core.beichen_hub.sequence_protocol.caller_access import CallerAccessFlags, CallerAccessTarget
from core.beichen_hub.sequence_protocol.monitoring_owner import owned_monitoring_resource
from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
from core.beichen_hub.sequence_protocol.shared_mcp_broker import SharedMcpBroker
from core.beichen_hub.sidecar_protocol import SidecarHostGateway as BeichenGateway
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.sequence_effect_lease import MCP_DESCRIPTOR_REF, check_supervised_mcp_lease
from core.conversation_framework.sequence_preference import SET_SEQUENCE_PREFERENCE
from core.shared.sequence_mcp_wire import MCP_BORROW_OPERATION, MCP_GATE_OPERATION, MCP_GATE_ROUTE
from core.shared.sequence_tool_groups import (BEICHEN_BROWSER_GROUP, BROWSER_PACKAGE_ID, BROWSER_PACKAGE_SHA256,
                                              WORKBENCH_BROWSER_GROUP, WORKBENCH_ENGINEERING_GROUP)
from core.yichen_llm_workbench.v2.task_tool_transport import PRIVATE_TOOL_HOST_OPERATION
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway as WorkbenchGateway
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_framework import scope
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call

from .test_managed_mcp_runtime import make_owner, make_package, assert_closed
from .test_sequence_monitoring_owner import eventually, factory, start as start_monitor, stop as stop_monitor  # noqa: F401
from .test_standard_skill_integration import _import, _skill_files, graph  # noqa: F401
from .test_tool_package_lifecycle import owned_runtime  # noqa: F401


def _registered(runtime, tmp_path):
    owner, client = make_owner(tmp_path)
    runtime.author.binding_resolver.mcp_owner = owner
    definition, _, files = make_package(tmp_path, owner, timeout=5)
    _, path = runtime.author.store.save_tool_candidate(definition, materials={
        key: value for key, value in files.items() if key.startswith("materials/")})
    row = runtime.public("register", {"candidate_id": path.name})
    assert row.status == ToolExecutionStatus.SUCCEEDED, (
        row.error_code, row.error_message, row.output, [outcome.reason_code for outcome in client.outcomes])
    assert row.output["catalog_loaded"]
    assert len(client.outcomes) == 1 and not client.outcomes[0].call_started
    return owner, client, definition


class _Loopback:
    """Inject at authenticated host carriers; no fake owner/receipt/approval."""

    def __init__(self, gateway, answer):
        self.gateway, self.answer = gateway, answer

    def write(self, request):
        try:
            result = self.answer(request)
            body = {"type": "host_result", "payload": result}
        except Exception:
            body = {"type": "host_failure", "code": "sidecar.fixture_denied"}
        self.gateway.resolve({**body, "gateway_request_id": request["gateway_request_id"],
                              "protocol_version": request["protocol_version"]})


def _native(current, operation, *, subject="fixture-principal", epoch="fixture-epoch", **payload):
    response = _call(current.sidecar, NATIVE_INVOKE, {"owner_person_id": "fixture-person", "subject_id": subject,
        "workspace_id": "fixture-workspace", "identity_epoch": epoch,
        "operation": operation, "payload": payload})
    assert response.failure is None, (operation, response.failure)
    return response.completed


def test_plugin_dependency_is_a_read_only_exact_shared_mcp_pin(owned_runtime, tmp_path):
    owner, client, definition = _registered(owned_runtime, tmp_path)
    target = CallerAccessTarget(kind="mcp", id=definition.package_id)
    flags = owned_runtime.state.create_sequence_caller_access_store(
        resolve_defaults=lambda item: CallerAccessFlags(beichen=True, workbench=True) if item == target else None)
    application = SimpleNamespace(managed_mcp_owner=owner, tool_package_author=owned_runtime.author,
                                  runtime_state=owned_runtime.state, sequence_resources_access=flags)
    broker = SharedMcpBroker(application, BeichenGateway(), native_owner_person="fixture-person")
    try:
        original = broker._targets.resolve(definition.package_id, surface="discovery")
        exact = dict(owner_person_id="fixture-person", subject_id="fixture-principal", workspace_id="fixture-workspace",
                     identity_epoch="fixture-epoch", workbench_worker_generation=1, package_id=original.package_id,
                     version=original.package_version, resource_sha256=original.resource_sha256)

        def query(**change):
            return broker.handle("mcp_offer", {"plugin_dependency": {**exact, **change}})

        assert query() == {"state": "current", "availability_revision": 0}
        assert query(owner_person_id="wrong") == query(version="wrong") == query(resource_sha256="0" * 64) == {"state": "unavailable"}
        assert query(workbench_worker_generation=True) == {"state": "rejected"}
        flags.set_flags(operation_id="off", actor_id="fixture-person", caller="native_admin", target=target,
            flags=CallerAccessFlags(beichen=True, workbench=False), expected_revision=0, authorize=lambda *_: True)
        assert query() == {"state": "unavailable"}
        flags.set_flags(operation_id="on", actor_id="fixture-person", caller="native_admin", target=target,
            flags=CallerAccessFlags(beichen=True, workbench=True), expected_revision=1, authorize=lambda *_: True)
        assert query() == {"state": "current", "availability_revision": 2}
        assert len(client.outcomes) == 1 and not client.outcomes[0].call_started  # Original registration only.
        assert not tuple(owner.workspace_root.glob("mcpop_*"))
    finally:
        broker.close()


def test_plugin_resource_dependencies_read_exact_owner_and_live_group_policy(graph, tmp_path):
    from core.conversation_framework.native_host import NativeConversationHost
    from core.conversation_framework.engineering_tools import create_engineering_tool_bundle
    from core.yichen_llm_workbench.v2.sequence_skill_transport import skill_tool_bundle
    from core.conversation_framework.tools import create_agent_tool_bundle
    from tests.yichen_llm_workbench.v2.test_interactive_plugin_pages import create, enable, install
    from tests.yichen_llm_workbench.v2.test_plugin_extension_runtime import declaration, open_declared, pages, write_extension

    candidate = _import(graph, _skill_files())
    assert graph.call('beichen_tools_register_package', {'candidate_id': candidate['candidate_id']}).output['catalog_loaded']
    identifier = candidate['package_id']
    accepted = graph.tools.read_current_owned_head(identifier, ToolBindingKind.SKILL)
    access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
    owner, client = make_owner(tmp_path)
    graph.tools.binding_resolver.mcp_owner = owner
    app = SimpleNamespace(tool_package_author=graph.tools, managed_mcp_owner=owner, runtime_state=graph.state,
        sequence_resources_access=access, managed_skill_owner=SimpleNamespace(runtime=SimpleNamespace(monitoring=None)))
    native = SharedMcpBroker(app, BeichenGateway(), native_owner_person='fixture-person')
    proof = dict(owner_person_id='fixture-person', subject_id='fixture-principal', workspace_id='fixture-workspace',
                 identity_epoch='fixture-epoch', workbench_worker_generation=1)

    def check(kind, ref_id, version=None, **overrides):
        return native.handle('mcp_offer', {'plugin_resource_dependency': {**proof, 'kind': kind,
            'ref_id': ref_id, 'version': version, **overrides}})

    def change_flags(kind, ref_id, enabled):
        target = CallerAccessTarget(kind=kind, id=ref_id)
        return access.set_flags(operation_id=uuid4().hex, actor_id='fixture-person', caller='native_admin', target=target,
            flags=CallerAccessFlags(beichen=True, workbench=enabled), expected_revision=access.visibility_revision(),
            authorize=lambda *_: True)['revision']

    framework = None
    try:
        assert check('skill', identifier) == {'state': 'unavailable'}
        revision = change_flags('skill', identifier, True)
        current = check('skill', identifier, accepted.definition.version)
        assert current == {'state': 'current', 'availability_revision': revision, 'version': accepted.definition.version,
                           'content_pin': graph.tools.binding_hash(accepted.definition, accepted.manifest)}
        assert check('skill', identifier, 'old', owner_person_id='someone-else') == {'state': 'unavailable'}
        assert check('skill', identifier, 'old') == {'state': 'version_mismatch'}
        assert check('tool_group', BEICHEN_BROWSER_GROUP) == {'state': 'unavailable'}
        assert check('tool_group', WORKBENCH_ENGINEERING_GROUP) == {
            'state': 'current', 'availability_revision': revision, 'version': None, 'content_pin': None}
        change_flags('tool_group', WORKBENCH_ENGINEERING_GROUP, False)
        assert check('tool_group', WORKBENCH_ENGINEERING_GROUP) == {'state': 'unavailable'}
        change_flags('skill', identifier, False)
        assert check('skill', identifier, 'old') == {'state': 'unavailable'}

        source = tmp_path / 'plugin'
        connector = {'fixture.connector': '1'}
        channel_generation = 1
        forwarded = []
        descriptors = (*create_engineering_tool_bundle(checked_at_unix_ms=1, execute_effect=lambda: None).descriptors,
                       *create_agent_tool_bundle(checked_at_unix_ms=1, execute_effect=lambda: None).descriptors,
                       *skill_tool_bundle(checked_at_unix_ms=1).descriptors)
        allowed = [item.descriptor_ref for item in descriptors]

        class Gateway:
            def request(self, **frame):
                body = frame['payload']
                action = body['action']
                if action == 'plugin.select-directory':
                    return {'path': str(source)}
                if action == 'plugin.channel-catalog':
                    return {'channels': dict(connector), 'identity_epoch': 1, 'worker_generation': 1,
                            'generation': channel_generation}
                assert action == 'plugin.sequence-resource.current'
                forwarded.append(body)
                return native.handle('mcp_offer', {'plugin_resource_dependency': {**proof, **body['payload']}})

        framework = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / 'workbench'),
            gateway=Gateway(), model_options=lambda: (), tool_options=lambda: tuple(allowed),
            enable_plugin_mcp=False, plugin_tool_descriptors=lambda: descriptors)

        def call(operation, **payload):
            native_proof = {key: value for key, value in proof.items() if key != 'workbench_worker_generation'}
            with framework.invocation({**native_proof, 'operation': 'conversation.framework.' + operation,
                                       'payload': payload}) as request:
                return framework.dispatch(request.operation, request.payload)

        write_extension(source, dependencies=(
            {'kind': 'channel', 'dependency_id': 'connector', 'ref_id': 'fixture.connector', 'version': '1'},
            {'kind': 'tool_group', 'dependency_id': 'engineering', 'ref_id': WORKBENCH_ENGINEERING_GROUP, 'version': '1'},
            {'kind': 'skill', 'dependency_id': 'skill', 'ref_id': identifier, 'version': accepted.definition.version},
        ), pages=(declaration('controlled', dependencies=('engineering', 'skill')), declaration('unrelated')))
        _, installed = install(call)
        row = enable(call, installed)['plugin']
        assert pages(row)['controlled']['effective_reason'] == 'plugin_dependency_tool_group_owner_unavailable'
        change_flags('tool_group', WORKBENCH_ENGINEERING_GROUP, True)
        change_flags('skill', identifier, True)
        page = open_declared(call, row, 'controlled')
        write = create(call, page, {'name': 'owned record'})
        assert write['revision'] == 1
        assert any(item['payload']['kind'] == 'tool_group' for item in forwarded)
        assert any(item['payload']['kind'] == 'skill' for item in forwarded)
        change_flags('skill', identifier, False)
        assert open_declared(call, row, 'unrelated')['revision'] == 0
        change_flags('skill', identifier, True)
        from core.conversation_framework import FrameworkError

        with pytest.raises(FrameworkError, match='plugin_interactive_instance_unavailable'):
            create(call, page, {'name': 'stale after restore'}, revision=1)
        assert open_declared(call, row, 'controlled')['records'] == write['records']
        allowed.clear()
        with pytest.raises(FrameworkError, match='plugin_dependency_tool_group_owner_unavailable'):
            open_declared(call, row, 'controlled')
        connector['fixture.connector'] = '2'
        channel_generation += 1
        with pytest.raises(FrameworkError, match='plugin_dependency_version_mismatch'):
            open_declared(call, row, 'unrelated')
        assert not client.outcomes  # Dependency inspection is not MCP admission or execution.
    finally:
        if framework is not None:
            framework.close()
        native.close()


def test_browser_group_borrow_rejects_off_and_old_revision_after_reenable(owned_runtime, tmp_path, factory):
    owner, _ = make_owner(tmp_path)
    owned_runtime.author.binding_resolver.mcp_owner = owner
    target = CallerAccessTarget(kind="tool_group", id=WORKBENCH_BROWSER_GROUP)
    flags = owned_runtime.state.create_sequence_caller_access_store(
        resolve_defaults=lambda item: CallerAccessFlags(beichen=False, workbench=True) if item == target else None)
    application = SimpleNamespace(managed_mcp_owner=owner, tool_package_author=owned_runtime.author,
                                  runtime_state=owned_runtime.state, sequence_resources_access=flags)
    monitor = owner.monitoring = factory(tmp_path / 'browser-monitor.sqlite3')
    start_monitor(monitor)
    broker = SharedMcpBroker(application, BeichenGateway(), native_owner_person="fixture-person")
    proof = dict(owner_person_id="fixture-person", subject_id="fixture-principal", workspace_id="fixture-workspace",
                 identity_epoch="fixture-epoch", workbench_worker_generation=1, package_id=BROWSER_PACKAGE_ID,
                 package_sha256=BROWSER_PACKAGE_SHA256, scope=None, execution_id=None, attempt_ref=None,
                 expected_revision=None)
    def check(**fields):
        return broker.handle("mcp_offer", {"tool_group": {**proof, **fields}})

    attempted = dict(execution_id="task-exact", attempt_ref="attempt-exact", expected_revision=0)
    def change(operation, revision, enabled):
        flags.set_flags(operation_id=operation, actor_id="fixture-person", caller="native_admin", target=target,
            flags=CallerAccessFlags(beichen=False, workbench=enabled), expected_revision=revision, authorize=lambda *_: True)

    try:
        assert check() == check(**attempted) == {"state": "current", "availability_revision": 0}
        assert check(package_sha256="a" * 64) == {"state": "rejected"}
        change("off", 0, False)
        assert check() == check(**attempted) == {"state": "unavailable"}
        change("on", 1, True)
        assert check(**attempted) == {"state": "unavailable"}
        assert check() == check(**{**attempted, "expected_revision": 2}) == {"state": "current", "availability_revision": 2}
        observation = {'package_id': BROWSER_PACKAGE_ID, 'version_sha256': BROWSER_PACKAGE_SHA256,
                       'execution_id': 'task-exact', 'attempt_ref': 'attempt-exact', 'execution_harness': 'workbench'}
        def observe(phase, **facts):
            return broker.handle('mcp_offer', {'tool_group_observation': {'owner_person_id': 'fixture-person',
                'observation': {**observation, 'phase': phase, **facts}}})

        assert observe('start') == {'state': 'observed'}
        assert observe('start') == {'state': 'observed'}
        assert observe('terminal', outcome='failed', elapsed_ms=14, artifact_refs=['browser-artifact:one']) == {'state': 'observed'}
        resource = owned_monitoring_resource('tool_group', WORKBENCH_BROWSER_GROUP)
        eventually(lambda: any(item.outcome == 'failed' for item in monitor.query(resource).snapshots))
        [saved] = monitor.query(resource, execution_harness='workbench').snapshots
        assert saved.attempts[0].elapsed_ms == 14 and not saved.attempts[0].requests
        assert saved.artifact_refs == ('browser-artifact:one',) and saved.request_coverage is None
        assert observe('start', browser_lane='beichen_desktop') == {'state': 'rejected'}
        assert observe('start', execution_harness='beichen') == {'state': 'rejected'}
        desktop = {'browser_lane': 'beichen_desktop', 'execution_harness': 'beichen',
                   'execution_id': 'beichen-browser', 'attempt_ref': 'actual-desktop-attempt'}
        assert observe('start', **desktop) == {'state': 'observed'}
        assert observe('terminal', outcome='succeeded', elapsed_ms=5, **desktop) == {'state': 'observed'}
        resource = owned_monitoring_resource('tool_group', BEICHEN_BROWSER_GROUP)
        eventually(lambda: any(item.outcome == 'succeeded' for item in monitor.query(resource).snapshots))
        [saved] = monitor.query(resource, execution_harness='beichen').snapshots
        assert saved.origin_harness == 'beichen' and saved.attempts[0].elapsed_ms == 5
        assert not monitor.query(resource, execution_harness='workbench').snapshots
        assert 'monitoring_alerts' in check()
    finally:
        broker.close()
        stop_monitor(monitor)


def test_interactive_argument_digest_uses_the_validated_canonical_bytes(owned_runtime, tmp_path):
    owner, _ = make_owner(tmp_path)
    owned_runtime.author.binding_resolver.mcp_owner = owner
    broker = SharedMcpBroker(SimpleNamespace(managed_mcp_owner=owner, tool_package_author=owned_runtime.author,
                                             runtime_state=owned_runtime.state), BeichenGateway())
    # A closed broker stops valid submissions before owner resolution, without a business call.
    broker.close()
    lookup = dict(scope=dict(owner_person_id="fixture-person", subject_id="fixture-principal",
        workspace_id="fixture-workspace", identity_epoch="fixture-epoch", project_id="a" * 32,
        conversation_id="b" * 32, owner_epoch=0, workbench_worker="fixture:1"),
        dispatch_id="c" * 32, lease_id="a" * 64, binding_sha256="b" * 64, resource_sha256="c" * 64,
        controller_request_sha256="d" * 64, source="interactive", package_id="user.tools.fixture")

    def submit(arguments, *, digest=None):
        return broker.handle("mcp_submit", {**lookup, "arguments": arguments,
            "arguments_sha256": canonical_json_hash(arguments) if digest is None else digest})

    arguments = {"z": [{"z": True, "a": -0.0}], "\u5317": [None, "\u8fb0"]}
    assert submit(arguments) == {"state": "busy"}
    assert submit({**arguments, "z": []}, digest=canonical_json_hash(arguments)) == {"state": "rejected"}
    budget = 64 * 1024 - len(b'{"value":""}')
    chars, remainder = divmod(budget, 3)
    at_limit = "\u5317" * chars + "x" * remainder
    assert submit({"value": at_limit}) == {"state": "busy"}
    assert submit({"value": at_limit + "x"}) == {"state": "rejected"}
    for non_finite in (float("nan"), float("inf"), float("-inf")):
        assert submit({"value": [non_finite]}) == {"state": "rejected"}


@pytest.mark.parametrize("revoke_phase", [None, "pre_connect", "business_call"])
def test_interactive_actual_owner_once_and_live_availability(owned_runtime, tmp_path, monkeypatch, revoke_phase):
    owner, client, definition = _registered(owned_runtime, tmp_path)
    beichen = BeichenGateway()
    broker = SharedMcpBroker(SimpleNamespace(managed_mcp_owner=owner, tool_package_author=owned_runtime.author,
                                             runtime_state=owned_runtime.state), beichen)
    original = broker._targets.resolve(definition.package_id, surface="discovery")
    flags = owned_runtime.state.create_sequence_caller_access_store(
        resolve_defaults=lambda target: CallerAccessFlags(beichen=True, workbench=True)
        if target.kind == "mcp" and target.id == definition.package_id else None)
    phases, requests = [], []
    edges = []

    def checkpoint(request):
        assert request["parent_request_id"] == MCP_GATE_ROUTE and request["operation"] == MCP_GATE_OPERATION
        data = dict(request["payload"])
        native_lookup = {key: data.pop(key) for key in ("scope", "dispatch_id", "source")}
        assert native_lookup["scope"]["workbench_worker"] == "fixture:1"
        assert data["resource_sha256"] == original.resource_sha256
        admitted = check_supervised_mcp_lease(data)
        phases.append(data["phase"])
        if data["phase"] == revoke_phase:
            flags.set_flags(operation_id="revoke", actor_id="fixture-admin", caller="native_admin",
                target=CallerAccessTarget(kind="mcp", id=definition.package_id),
                flags=CallerAccessFlags(beichen=True, workbench=False), expected_revision=0,
                authorize=lambda *_: True)
        return admitted

    beichen.bind(_Loopback(beichen, checkpoint))

    def transport(request):
        if request["operation"] != MCP_BORROW_OPERATION:
            return {"state": "unavailable"}
        data = dict(request["payload"])
        action = data.pop("kind")
        data["scope"] = {**data["scope"], "workbench_worker": "fixture:1"}
        response = broker.handle("mcp_" + action, data)
        edges.append((action, response["state"]))
        return response

    def respond(request):
        payload = json.loads(request.content)
        requests.append(payload)
        if len(requests) == 1:
            [selected] = [item for item in payload["tools"]
                          if "Call one exact Sequence MCP tool" in item["function"]["description"]]
            assert definition.package_id in json.dumps(payload["messages"])
            assert "program" not in json.dumps(payload["messages"])
            message = {"content": "", "tool_calls": [{"id": "one_native_call", "type": "function",
                "function": {"name": selected["function"]["name"], "arguments":
                    json.dumps({"package_id": definition.package_id, "arguments": {"value": 41}})}}]}
            reason = "tool_calls"
        else:
            message, reason = {"content": "Complete."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}]})

    try:
        with current_kernel_fixture(tmp_path / "wb", monkeypatch, respond, sidecar_facade=True) as current:
            gateway = current.sidecar._host_gateway
            assert type(gateway) is WorkbenchGateway
            gateway.bind(_Loopback(gateway, transport))

            def native(operation, **payload):
                return _native(current, operation, **payload)

            row = native("conversation.framework.session.create", mutation_id=uuid4().hex,
                         project_id=None, title="Actual MCP", permission_mode="full")["session"]
            target = scope(row)
            turn = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Use exact MCP")
            cursor, resolved, terminal = 0, False, None
            limit = monotonic() + 30
            seen = []
            while terminal is None and monotonic() < limit:
                page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
                cursor = page["next_sequence"]
                seen.extend(page["events"])
                for event in page["events"]:
                    body = event["payload"]
                    if event["kind"] == "approval.requested":
                        assert not resolved and body["ref"] == MCP_DESCRIPTOR_REF and not phases
                        receipt = native("conversation.framework.approval.resolve", **target, decision="approve", **{
                            field: body[field] for field in ("approval_id", "action_sha256", "permission_revision")})
                        assert receipt["status"] == "approved"
                        resolved = True
                    if event["kind"] == "turn.state" and body.get("turn_id") == turn["turn_id"] and body["state"] in {
                            "completed", "failed", "unknown", "interrupted"}:
                        terminal = body
            assert resolved and terminal is not None, seen
            assert [event["payload"]["status"] for event in seen if event["kind"] == "approval.resolved"].count("consumed") == 1
            if revoke_phase is not None:
                expected_phases = ["pre_connect"] if revoke_phase == "pre_connect" else ["pre_connect", "business_call"]
                assert phases == expected_phases and len(client.outcomes) == 2
                outcome = client.outcomes[-1]
                assert not outcome.call_started
                if revoke_phase == "pre_connect":
                    assert not outcome.receipt["transport"]["opened"]
                else:
                    assert_closed(outcome.receipt)
            else:
                assert terminal["state"] == "completed", seen
                assert phases == ["pre_connect", "business_call"], edges
                assert len(client.outcomes) == 2 and client.outcomes[-1].call_started
                assert client.outcomes[-1].result["structuredContent"]["value"] == 42
                assert_closed(client.outcomes[-1].receipt)
                assert len(list(owner.workspace_root.glob("mcpop_*/receipt.json"))) == 1
    finally:
        broker.close()


def test_original_mcp_receipt_settles_after_independent_owner_reopens(owned_runtime, tmp_path, monkeypatch):
    from core.shared.sequence_mcp_wire import MCP_HISTORY_FIELD

    owner, client, definition = _registered(owned_runtime, tmp_path)
    application = SimpleNamespace(managed_mcp_owner=owner, tool_package_author=owned_runtime.author,
                                  runtime_state=owned_runtime.state)
    beichen = BeichenGateway()
    broker = SharedMcpBroker(application, beichen)
    calls = []
    submitted = []
    requests = []

    def checkpoint(request):
        data = dict(request["payload"])
        for key in ("scope", "dispatch_id", "source"):
            data.pop(key)
        return check_supervised_mcp_lease(data)

    beichen.bind(_Loopback(beichen, checkpoint))

    def transport(request):
        data = dict(request["payload"])
        action = data.pop("kind")
        data["scope"] = {**data["scope"], "workbench_worker": "fixture:1"}
        calls.append(action)
        if action == "submit":
            submitted.append(data)
        result = broker.handle("mcp_" + action, data)
        return result

    def respond(request):
        payload = json.loads(request.content)
        requests.append(payload)
        if len(requests) == 1:
            selected = next(item["function"]["name"] for item in payload["tools"]
                            if "Call one exact Sequence MCP tool" in item["function"]["description"])
            message = {"content": "", "tool_calls": [{"id": "owner-reopen-call", "type": "function",
                "function": {"name": selected, "arguments": json.dumps({"package_id": definition.package_id,
                    "arguments": {"value": 17}})}}]}
            reason = "tool_calls"
        else:
            message, reason = {"content": "Done."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}]})

    snapshots = tmp_path / "snapshots"
    try:
        with current_kernel_fixture(tmp_path / "before", monkeypatch, respond, sidecar_facade=True) as current:
            gateway = current.sidecar._host_gateway
            gateway.bind(_Loopback(gateway, transport))
            row = _native(current, "conversation.framework.session.create", mutation_id=uuid4().hex,
                          project_id=None, title="Recovered MCP", permission_mode="full")["session"]
            target = scope(row)
            turn = _native(current, "llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Use MCP")
            seen, cursor, terminal = [], 0, None
            deadline = monotonic() + 30
            while terminal is None and monotonic() < deadline:
                page = _native(current, "llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
                cursor = page["next_sequence"]
                seen.extend(page["events"])
                for event in page["events"]:
                    body = event["payload"]
                    assert MCP_HISTORY_FIELD not in body
                    if event["kind"] == "approval.requested":
                        _native(current, "conversation.framework.approval.resolve", **target, decision="approve", **{
                            field: body[field] for field in ("approval_id", "action_sha256", "permission_revision")})
                    if event["kind"] == "turn.state" and body.get("turn_id") == turn["turn_id"] and body["state"] in {
                            "completed", "interrupted", "failed", "unknown"}:
                        terminal = body
            assert terminal is not None and terminal["state"] == "completed", seen
            [original] = submitted
            lookup = {key: value for key, value in original.items() if key not in {"package_id", "arguments"}}
            assert client.outcomes[-1].result["structuredContent"]["value"] == 18
        history = tmp_path / "before/data/conversation_framework"
        events = history / "history" / target["conversation_id"] / "events.jsonl"
        full = events.read_bytes().splitlines(keepends=True)
        [boundary] = [index for index, line in enumerate(full) if MCP_HISTORY_FIELD in json.loads(line)["payload"]]
        for label in ("before-admission", "after-admission", "wrong-scope", "wrong-binding", "after-receipt"):
            snapshot = snapshots / label / "data/conversation_framework"
            copytree(history, snapshot, ignore=lambda path, names: {name for name in names if name.endswith(".lock")})
            cut = full[:boundary + 1]
            if label == "wrong-binding":
                damaged = json.loads(cut[-1])
                damaged["payload"][MCP_HISTORY_FIELD]["dispatch_id"] = "0" * 32
                cut[-1] = (json.dumps(damaged) + "\n").encode()
            (snapshot / "history" / target["conversation_id"] / "events.jsonl").write_bytes(b"".join(cut))
        [marker] = owner.workspace_root.glob("mcpop_*/admission.json")
        receipt = marker.with_name("receipt.json")
        marker_bytes, receipt_bytes = marker.read_bytes(), receipt.read_bytes()
        broker.close()
        recovered_owner = type(owner)(workspace_root=owner.workspace_root, authorizer=owner.authorizer,
                                      server_runtime=owner.server_runtime)
        owned_runtime.author.binding_resolver.mcp_owner = recovered_owner
        beichen = BeichenGateway()  # New owner and gateway, no pending in-memory rows.
        broker = SharedMcpBroker(SimpleNamespace(**{**vars(application), "managed_mcp_owner": recovered_owner}), beichen)
        read = broker.handle("mcp_read", lookup)
        assert read["state"] == "completed" and read["output"]["structuredContent"]["value"] == 18
        assert broker.handle("mcp_read", {**lookup, "lease_id": "0" * 64}) == {"state": "outcome_unknown"}

        def recover_transport(request):
            assert request["operation"] == MCP_BORROW_OPERATION
            data = dict(request["payload"])
            assert data.pop("kind") == "recover"
            data["scope"] = {**data["scope"], "workbench_worker": "fixture:2"}
            calls.append("recover")
            return broker.handle("mcp_recover", data)

        for label in ("before-admission", "after-admission", "wrong-scope", "wrong-binding", "after-receipt"):
            if label == "before-admission":
                marker.write_bytes(b"")  # torn or never committed admission is not evidence.
            elif label == "after-admission":
                marker.write_bytes(marker_bytes)
                receipt.write_bytes(b'{"status":"succeeded"')
            else:
                receipt.write_bytes(receipt_bytes)
            with current_kernel_fixture(snapshots / label, monkeypatch, lambda *_: pytest.fail("recovery entered a model"),
                                        sidecar_facade=True) as current:
                gateway = current.sidecar._host_gateway
                gateway.bind(_Loopback(gateway, recover_transport))
                if label == "after-receipt":
                    _native(current, SET_SEQUENCE_PREFERENCE, epoch="new-epoch", expected_revision=0, enabled=False)
                subject = "fixture-other" if label == "wrong-scope" else "fixture-principal"
                page = _native(current, "llm.interactive.events.read", **target, subject=subject, epoch="new-epoch")
                resolved = [record["payload"] for record in page["events"] if record["kind"] == "effect.state"
                            and record["payload"].get("state") == "resolved"]
                if label == "after-receipt":
                    assert len(resolved) == 1 and resolved[0]["physical_outcome"] == "completed"
                    assert resolved[0]["result_delivery"] == "unconfirmed"
                    assert "_sequence_mcp_receipt_sha256" not in resolved[0]
                else:
                    assert not resolved
                assert not current.calls
        assert calls.count("submit") == 1 and len(client.outcomes) == 2
    finally:
        broker.close()


@pytest.mark.parametrize('admit', [True, False])
def test_exact_module_declaration_drives_real_task_and_original_mcp_receipt(owned_runtime, tmp_path, monkeypatch, admit):
    import subprocess
    import sys

    from core.yichen_llm_workbench.v2.task_runtime_admission import root_admission_identity
    from core.yichen_llm_workbench.v2.tools.generic_package_host import GenericPackageTransportRequest
    from tests.yichen_llm_workbench.current_runtime.test_current_task_flow import proposal_response, response, task_state
    from tests.yichen_llm_workbench.v2.test_module_task_authorization import native_registration, original_submit, submit_scope
    from tests.yichen_llm_workbench.v2.test_task_tool_prepare import declaration

    owner, client, definition = _registered(owned_runtime, tmp_path)
    beichen = BeichenGateway()
    broker = SharedMcpBroker(SimpleNamespace(managed_mcp_owner=owner, tool_package_author=owned_runtime.author,
                                             runtime_state=owned_runtime.state), beichen)
    original = broker._targets.resolve(definition.package_id, surface="discovery").offer()
    draft = declaration()
    draft["sequence_mcp"] = {"package_id": original["package_id"], "resource_sha256": original["resource_sha256"]}
    draft["packages"][0]["tools"][0].update(host_operation="sequence.mcp.execute", timeout_ms=12_000,
        argument_schema=original["input_schema"])
    draft["packages"][0]["reservations"][0]["reservation"].update(wall_time_ms=12_000, active_time_ms=12_000)
    phases, remote_calls, actions, settled, expected = [], [], [], [], {}

    def checkpoint(request):
        data = dict(request["payload"])
        challenge, step = data.pop("challenge_id"), data.pop("phase")
        assert data == expected
        assert step == ("pre_connect" if not phases else "business_call")
        phases.append(step)
        if not admit:
            return {"state": "denied"}
        return {"state": "admitted", "challenge_id": challenge, "binding_sha256": data["binding_sha256"]}

    beichen.bind(_Loopback(beichen, checkpoint))

    def native_peer(request):
        # The fixture stands in for Desktop's sealed module loan at this carrier only.
        assert request["operation"] == PRIVATE_TOOL_HOST_OPERATION
        data = request["payload"]
        assert data["loan_id"] == "fixture-sequence-loan"
        if data["kind"] == "release":
            return {"released": True, "loan_id": data["loan_id"]}
        tool = GenericPackageTransportRequest.model_validate_json(json.dumps(data["request"]))
        assert tool.host_operation == "sequence.mcp.execute"
        actions.append(tool.operation)
        if tool.operation == "query":
            return {"state": "absent"}
        assert tool.operation == "execute" and not remote_calls
        remote_calls.append(tool)
        registration = native_registration()
        expected.update(scope={"owner_person_id": registration["person_id"], "subject_id": registration["native_principal_id"],
            "workspace_id": registration["workspace_id"], "identity_epoch": registration["auth_epoch"],
            "workbench_worker": registration["native_runtime_instance_ref"], "module_id": registration["module_id"],
            "module_scope_ref": registration["scope_ref"]}, dispatch_id=uuid4().hex, lease_id="1" * 64,
            binding_sha256="2" * 64, resource_sha256=original["resource_sha256"],
            controller_request_sha256=tool.controller_request_sha256, arguments_sha256=tool.request_sha256, source="task")
        assert broker.handle("mcp_submit", {**expected, "package_id": original["package_id"], "arguments": {"value": 6},
            "task_measurement": {"attempt_ref": tool.attempt_ref, "generation": tool.generation}}) == {"state": "accepted"}
        deadline = monotonic() + 10
        while monotonic() < deadline:
            result = broker.handle("mcp_read", expected)
            if result["state"] == "task_completed":
                assert broker.handle("mcp_ack", expected) == {"state": "acknowledged"}
                settled.append(result["result"])
                return {"state": "completed", "response": result["result"], "attachments": []}
            from time import sleep

            sleep(0.025)
        raise AssertionError(result)

    def respond(request):
        state = task_state(request)
        if not state["history"]:
            assert selected in {item["descriptor_ref"] for item in state["tools"]}
            return proposal_response({"kind": "progress", "proposal": {"summary": "Call installed MCP",
                "tool_call": {"descriptor_ref": selected, "arguments": {"value": 6}}}})
        return response("Received the original MCP result.")

    try:
        with current_kernel_fixture(tmp_path / "task-host", monkeypatch, respond, sidecar_facade=True) as current:
            gateway = current.sidecar._host_gateway
            gateway.bind(_Loopback(gateway, native_peer))
            registered = _call(current.sidecar, "module.llm_workbench.grant.register", {"schema_version": "1.0",
                "scope": native_registration(private_tools=draft)})
            assert registered.failure is None, registered.failure
            caller_scope = submit_scope({key: registered.completed[key] for key in ("scope_ref", "grant_ref")})
            prepared = _call(current.sidecar, "module.llm_workbench.private_tools.prepare", {"caller_scope": caller_scope})
            assert prepared.failure is None, prepared.failure
            selected = prepared.completed["packages"][0]["profiles"][0]["descriptor_ref"]
            task = original_submit("installed-sequence-fixture")
            original_grant = current.sidecar._module_origin_authority.grant(caller_scope, feature_slice=task["operation"])
            result = _call(current.sidecar, "module.llm_workbench.task.submit", {"caller_scope": caller_scope, "task": task,
                "tool_loan": {"schema_version": "1.0", "loan_id": "fixture-sequence-loan", **{
                    key: prepared.completed[key] for key in ("declaration_sha256", "packages")}}})
            assert result.failure is None and result.completed["admitted"], (
                result.failure, current.sidecar._request_failure_diagnostics.recent(limit=4))
            execution = root_admission_identity(original_grant, task_port_ref=task["task_port_ref"],
                                                caller_idempotency_key=task["caller_idempotency_key"])
            root = current.kernel.coordinator.get(execution)
            assert root is not None and root.done.wait(20)
            root.future.result(timeout=5)
            assert actions == ["execute"] and phases == (["pre_connect", "business_call"] if admit else ["pre_connect"])
            [tool_result] = [event.payload for event in current.kernel.journal.read(root.execution_id).events
                             if event.location.kind == "tool_result"]
            if admit:
                assert tool_result["payload"]["structuredContent"]["value"] == 7
            else:
                assert tool_result['disposition'] == 'not_executed' and not tool_result['executed']
            proof = tool_result["measurement_provenance"][0]
            original = owner.read_operation_receipt(tool_result['receipt_ref'], expected_hash=proof['source_receipt_sha256'])
            assert tool_result['outcome_known'] and isinstance(original, dict)
            assert len(client.outcomes) == 2 and client.outcomes[-1].call_started is admit
            [result] = settled
            assert 'input_tokens' not in result['cumulative_usage']
            # Replay only the immutable original facts in an isolated Beichen
            # module composition. No Workbench or framework imports can help.
            probe = r'''
import json
import sys
from unittest.mock import patch

class ExcludedSidecarImports:
    def find_spec(self, fullname, *args):
        if any(fullname == name or fullname.startswith(name + '.') for name in (
                'core.yichen_llm_workbench', 'core.conversation_framework')):
            raise ModuleNotFoundError(fullname)

sys.meta_path.insert(0, ExcludedSidecarImports())
from core.beichen_hub.sequence_protocol.shared_mcp_broker import SharedMcpBroker
from core.beichen_hub.sequence_protocol.managed_mcp_owner import ManagedMcpExecution
from core.beichen_hub.sequence_protocol.dispatcher import ProtocolNodeDispatchStatus

data = json.load(sys.stdin)
outcome = ManagedMcpExecution(ProtocolNodeDispatchStatus(data['status']), 'exact-owner-receipt', data['original'],
    data['output'], result_ref=data['ref'], result_hash=data['digest'])
with patch('time.time_ns', return_value=data['now'] * 1_000_000):
    result = SharedMcpBroker._task_projection(data['tool'], outcome, SharedMcpBroker._project(outcome))
print(json.dumps(result, ensure_ascii=True, sort_keys=True))
'''
            isolated = subprocess.run([sys.executable, '-B', '-c', probe], input=json.dumps({
                'status': 'completed' if admit else 'failed', 'original': original, 'output': result['result'] if admit else None,
                'ref': result['receipt_ref'], 'digest': proof['source_receipt_sha256'], 'now': result['completed_at_unix_ms'],
                'tool': {key: proof[key] for key in ('attempt_ref', 'generation')},
            }), text=True, capture_output=True, timeout=30, check=False)
            assert isolated.returncode == 0, isolated.stderr
            assert json.loads(isolated.stdout) == {'state': 'task_completed', 'result': result}
    finally:
        broker.close()


def test_normal_module_route_has_no_published_grant_or_unrequested_tools(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.task_runtime_admission import root_admission_identity
    from tests.yichen_llm_workbench.current_runtime.test_current_task_flow import response, task_state
    from tests.yichen_llm_workbench.v2.test_module_task_authorization import native_registration, original_submit, submit_scope

    calls = []

    def respond(request):
        state = task_state(request)
        calls.append(state)
        assert not state["tools"]
        return response("Normal installed Task completed without tools.")

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as current:
        task = original_submit("ordinary-installed-module")
        public = _call(current.sidecar, "llm.task.submit", task)
        assert public.failure is not None or public.completed["admitted"] is False
        forged = _call(current.sidecar, "module.llm_workbench.task.submit", {"task": task,
            "caller_scope": {"scope_ref": "module-scope:nonexistent", "grant_ref": "module-grant:" + "0" * 64,
                             "task_type_id": "test.module.review.v1"}})
        assert forged.failure is not None and not calls
        registration = native_registration(private_tools=None)
        registered = _call(current.sidecar, "module.llm_workbench.grant.register", {"schema_version": "1.0",
            "scope": registration})
        assert registered.failure is None
        caller_scope = submit_scope({key: registered.completed[key] for key in ("scope_ref", "grant_ref")})
        assert _call(current.sidecar, "module.llm_workbench.private_tools.prepare",
                     {"caller_scope": caller_scope}).failure is not None
        grant = current.sidecar._module_origin_authority.grant(caller_scope, feature_slice=task["operation"])
        result = _call(current.sidecar, "module.llm_workbench.task.submit", {"caller_scope": caller_scope, "task": task})
        assert result.failure is None and result.completed["admitted"], result.failure
        execution = root_admission_identity(grant, task_port_ref=task["task_port_ref"],
                                            caller_idempotency_key=task["caller_idempotency_key"])
        root = current.kernel.coordinator.get(execution)
        assert root is not None and root.done.wait(20)
        root.future.result(timeout=5)
        assert len(calls) == 1
        replacement = _call(current.sidecar, "module.llm_workbench.grant.register", {"schema_version": "1.0",
            "scope": {**registration, "scope_ref": "module-scope:replacement", "auth_epoch": "another-epoch"}})
        assert replacement.failure is None
        assert _call(current.sidecar, "module.llm_workbench.task.submit", {"caller_scope": caller_scope,
            "task": original_submit("stale-module-grant")}).failure is not None
        assert len(calls) == 1
