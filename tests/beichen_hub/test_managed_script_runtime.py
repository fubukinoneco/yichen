from __future__ import annotations

import hashlib
import sys
import threading
from dataclasses import replace
from pathlib import Path

import pytest

from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.process import ControlledProcessRunner
from core.beichen_hub.capabilities.provider import CapabilityRegistration, GovernanceCallerBinding
from core.beichen_hub.capabilities.tool_package_contracts import (
    OwnerBindingResolution, ToolPackageDefinition,
)
from core.beichen_hub.capabilities.tool_package_storage import (
    load_tool_candidate, save_tool_candidate,
)
from core.beichen_hub.contracts import (
    AbilityProtocol, CapabilityDefinition, ProtocolInterfaceKind, ProtocolInterfaceRef,
    ProtocolNode, ProtocolNodeType, ToolCallItem, ToolExecutionStatus,
    canonical_json_hash,
)
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from core.beichen_hub.governance import (
    STRANGER_GROUP_ID, EffectAuthorizationRequest, GovernanceService, HardPermission,
    InMemoryGovernanceRepository, PermissionGroup, PrincipalRef,
)
from core.beichen_hub.sequence_protocol.dispatcher import (
    ProtocolNodeDispatchRequest, ProtocolNodeDispatchStatus,
)
from core.beichen_hub.sequence_protocol.invocation_journal import (
    InMemoryProtocolInvocationJournal, ProtocolInvocationPin,
)
from core.beichen_hub.sequence_protocol.managed_script_owner import (
    ManagedScriptNodePort, ManagedScriptOwner, _operation_id,
)
from core.beichen_hub.sequence_protocol.managed_script_worker import (
    RUNTIME_PROFILE, WINDOWS_OPERATION_SWITCH, WORKER_PROTOCOL, execute_packet, script_execution_pin,
)
from core.beichen_hub.sequence_protocol.package import ProtocolPackageStore
from core.beichen_hub.sequence_protocol.package_manifest import PackageRequirement
from .test_capability_executor import setup_executor


WORKER = Path(__file__).resolve().parents[2] / "core/beichen_hub/sequence_protocol/managed_script_worker.py"
VALUE_SCHEMA = {"type": "object", "properties": {"value": {"type": "integer"}},
                "required": ["value"], "additionalProperties": False}
SOURCE = "def run(arguments):\n    return {'value': arguments['value'] + 1}\n"


class RecordingProcessRunner(ControlledProcessRunner):
    def __init__(self, output_limit=512 * 1024):
        super().__init__(EngineeringConfig(process_poll_seconds=0.005))
        self.execution_output_limit = output_limit
        self.commands = []

    def run(self, command, **kwargs):
        if "--inventory" not in command:
            kwargs.setdefault("output_limit_bytes", self.execution_output_limit)
        self.commands.append((command, kwargs))
        return super().run(command, **kwargs)

    def execution_count(self):
        return sum("--inventory" not in command for command, _ in self.commands)


def make_owner(tmp_path, timeout=3, output_limit=512 * 1024):
    process = RecordingProcessRunner(output_limit)
    owner = ManagedScriptOwner(runner=process, workspace_root=tmp_path / "source-free-runtime",
        command=(sys.executable, "-I", str(WORKER)), timeout_seconds=timeout)
    return owner, process


def package(tmp_path, source=SOURCE, *, output_schema=None, dependencies=(), requirements=()):
    definition = ToolPackageDefinition.model_validate({
        "package_id": "user.tools.synthetic_script", "version": "1", "llm_name": "user_tool_synthetic_script",
        "display_name": "Synthetic managed SCRIPT", "description": "Source-free runtime mechanism fixture.",
        "input_schema": VALUE_SCHEMA, "output_schema": output_schema or VALUE_SCHEMA,
        "binding": {"kind": "script", "ref_id": "synthetic_script", "version": "1",
                    "material_path": "materials/entry.py", "runtime_profile": RUNTIME_PROFILE,
                    "entrypoint": "run", "dependencies": list(dependencies)},
    })
    store = ProtocolPackageStore(tmp_path / "packages")
    manifest, _ = save_tool_candidate(store, definition, materials={"materials/entry.py": source.encode()},
        requirements=list(requirements))
    return load_tool_candidate(store, "tool_" + manifest.manifest_hash)


def context(tmp_path):
    registry, executor, _, _, ctx = setup_executor(tmp_path, ())
    executor.stop()
    registry.stop()
    return replace(ctx, current_execution_id="exec_synthetic_script_parent")


def resolve(owner, triple, ctx=None):
    definition, manifest, files = triple
    return owner.resolve(definition=definition, manifest=manifest, materials=files, context=ctx)


def node_request(ctx, invocation_id="protocol_synthetic_script"):
    node = ProtocolNode(node_id="code", node_type=ProtocolNodeType.SCRIPT, title="Managed code",
        interface_ref=ProtocolInterfaceRef(kind=ProtocolInterfaceKind.SCRIPT, ref_id="synthetic_script"))
    protocol = AbilityProtocol(protocol_id="synthetic.dynamic_script", protocol_name="Synthetic managed code",
        version="1", description="Isolated fixture", entry_node="code", nodes=[node])
    return ProtocolNodeDispatchRequest(protocol=protocol, node=node, context={"value": 41},
        protocol_invocation_id=invocation_id, owner_context=ctx)


def journal_for(request):
    journal = InMemoryProtocolInvocationJournal()
    journal.begin(ProtocolInvocationPin(invocation_id=request.protocol_invocation_id,
        protocol_id=request.protocol.protocol_id, protocol_version="1", caller_binding={}))
    return journal


def test_source_free_managed_script_is_actual_process_not_model_success(tmp_path, monkeypatch):
    source = "import os\ndef run(arguments):\n    print('business diagnostic')\n    return {'value': arguments['value'] + (1 if 'YICHEN_SIDECAR_SESSION_TOKEN' not in os.environ else 999)}\n"
    monkeypatch.setenv("YICHEN_SIDECAR_SESSION_TOKEN", "synthetic-not-a-real-secret")
    monkeypatch.setenv("PGPASSWORD", "synthetic-not-a-real-password")
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path, source))
    assert resolution.execution_admissible, resolution.issues
    assert resolution.effect_profile.canonical_action_ref == "process.control"
    ctx = context(tmp_path)
    request = node_request(ctx)
    journal = journal_for(request)
    authorizations = []
    port = ManagedScriptNodePort(owner=owner, binding_resolver=lambda _: resolution,
        authorizer=lambda ctx, action: authorizations.append((ctx.current_execution_id, action)),
        invocation_journal=journal)
    result = port.dispatch(request)
    assert result.status == ProtocolNodeDispatchStatus.COMPLETED
    assert result.output == {"value": 42}
    assert result.child_receipt["exit_code"] == 0
    assert result.child_receipt["deployment"] == "source_test_only"
    assert result.child_receipt["pin"]["version"] == "1"
    assert result.child_receipt["parent_operation_id"] == ctx.current_execution_id
    assert authorizations == [(ctx.current_execution_id, "process.control")]
    assert process.execution_count() == 1
    command, settings = process.commands[-1]
    assert "-c" not in command
    assert settings["environment_mode"] == "replace"
    assert "PGPASSWORD" not in settings["environment"]
    assert not (owner.workspace_root / "core").exists()
    assert [item["status"] for item in journal._records[request.protocol_invocation_id]["nodes"]] == [
        "child_started", "child_completed"]


@pytest.mark.skipif(sys.platform != "win32", reason="Windows process startup contract")
def test_windows_script_worker_enters_long_owner_directory_before_import(tmp_path):
    source = """import os
from pathlib import Path
proof = Path('relative proof.txt').read_text(encoding='utf-8')
in_owner_directory = Path.cwd() == Path(os.environ['TEMP']) == Path(os.environ['TMP'])
def run(arguments):
    return {'value': arguments['value'] + (1 if proof == 'owned' and in_owner_directory else 0)}
"""
    prefix = tmp_path / ("x" * 74)
    label = "owner \U0001f680 "
    padding = 248 - len(str(prefix / label).encode("utf-16-le")) // 2
    workspace = prefix / (label + "z" * max(1, padding))
    owner, process = make_owner(workspace)
    resolution = resolve(owner, package(tmp_path, source))
    ctx = context(tmp_path)
    operation = owner.workspace_root / _operation_id(
        str(ctx.current_execution_id), resolution.handler.material.definition_hash,
    )
    assert len(str(operation).encode("utf-16-le")) // 2 > 260
    try:
        operation.mkdir(parents=True)
        (operation / "relative proof.txt").write_text("owned", encoding="utf-8")
    except OSError as exc:
        if exc.winerror != 206:
            raise
        pytest.skip("this Windows runner cannot create the ordinary extended-path fixture")

    result = resolution.handler.execute({"value": 41}, ctx)

    assert result.output == {"value": 42}
    effect = result.effect_receipt
    assert owner.read_operation_receipt(effect.result_ref, expected_hash=effect.result_hash)["status"] == "succeeded"
    assert effect.effect_identity == operation.name
    command, settings = process.commands[-1]
    assert command[-2] == WINDOWS_OPERATION_SWITCH
    assert settings["cwd"] == Path(sys.executable).resolve().parent
    assert settings["environment"]["TEMP"] == settings["environment"]["TMP"] == str(operation)
    assert process.execution_count() == 1


@pytest.mark.skipif(sys.platform != "win32", reason="Windows process startup contract")
def test_windows_script_worker_refuses_replaced_operation_directory(tmp_path, monkeypatch):
    owner, process = make_owner(tmp_path)
    source = "raise AssertionError('must not import before validating cwd')\ndef run(arguments): return {}\n"
    resolution = resolve(owner, package(tmp_path, source))
    run = process.run

    def replace_before_start(command, **kwargs):
        operation = Path(kwargs["environment"]["TEMP"])
        operation.rename(operation.with_name("replaced"))
        operation.mkdir()
        return run(command, **kwargs)

    monkeypatch.setattr(process, "run", replace_before_start)
    with pytest.raises(HubRuntimeError) as captured:
        resolution.handler.execute({"value": 41}, context(tmp_path))

    assert captured.value.details["reason_code"] == "script_worker_not_started"
    receipt = captured.value.details["script_receipt"]
    assert receipt["effect_status"] == "not_started"
    assert receipt["worker_request_error"] == "SCRIPT operation directory identity changed"
    assert process.execution_count() == 1


def test_nonfrozen_production_has_no_development_interpreter_fallback(tmp_path):
    owner = ManagedScriptOwner(runner=RecordingProcessRunner(), workspace_root=tmp_path / "data")
    resolution = resolve(owner, package(tmp_path))
    assert not resolution.execution_admissible
    assert resolution.issues[0].reason_code == "script_packaged_runtime_unavailable"
    assert owner.runner.commands == []


def test_worker_cannot_fill_missing_dependencies_from_repository_or_site_packages(tmp_path):
    source = (
        "import importlib.util\n"
        "def run(arguments):\n"
        "    missing = importlib.util.find_spec('pytest') is None\n"
        "    return {'value': arguments['value'] + (1 if missing else 999)}\n"
    )
    owner, process = make_owner(tmp_path)
    definition, manifest, files = package(tmp_path, source)
    resolution = owner.resolve(definition=definition, manifest=manifest, materials=files, context=None)
    result = resolution.handler.execute({"value": 41}, context(tmp_path))
    assert result.output == {"value": 42}
    assert process.execution_count() == 1


@pytest.mark.parametrize("dependency", ["source_import", "declared_module", "external_requirement"])
def test_missing_dependencies_are_honest_inert_diagnostics(tmp_path, dependency):
    owner, process = make_owner(tmp_path)
    source = SOURCE
    dependencies, requirements = (), ()
    if dependency == "source_import":
        source = "import synthetic_missing_dependency\n" + SOURCE
    elif dependency == "declared_module":
        dependencies = ({"kind": "python_module", "ref_id": "synthetic_missing_dependency"},)
    else:
        requirements = (PackageRequirement(requirement_id="synthetic.external-service", kind="external_service",
                                           reason="No service is configured in this fixture."),)
    resolution = resolve(owner, package(tmp_path, source, dependencies=dependencies, requirements=requirements))
    assert not resolution.execution_admissible
    assert any("unavailable" in issue.reason_code or "unverified" in issue.reason_code for issue in resolution.issues)
    assert process.execution_count() == 0


def test_manifest_material_drift_and_bad_run_contract_cannot_dispatch(tmp_path):
    owner, process = make_owner(tmp_path)
    definition, manifest, files = package(tmp_path)
    files = {**files, "materials/entry.py": b"def run(value): return {'value': 999}\n"}
    result = owner.resolve(definition=definition, manifest=manifest, materials=files, context=None)
    assert result.issues[0].reason_code == "script_material_invalid"
    invalid = resolve(owner, package(tmp_path / "other", "def run(**kwargs): return {}\n"))
    assert invalid.issues[0].reason_code == "script_material_invalid"
    assert process.commands == []


def test_input_schema_failure_happens_before_actual_code(tmp_path):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path))
    with pytest.raises(HubRuntimeError) as captured:
        resolution.handler.execute({"value": "wrong"}, context(tmp_path))
    assert captured.value.details["script_receipt"]["effect_status"] == "not_started"
    assert process.execution_count() == 0


def test_effect_receipt_ref_points_to_exact_actual_process_evidence(tmp_path):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path))
    result = resolution.handler.execute({"value": 41}, context(tmp_path))
    effect = result.effect_receipt
    receipt = owner.read_operation_receipt(effect.result_ref, expected_hash=effect.result_hash)
    assert canonical_json_hash(receipt) == effect.result_hash
    assert receipt["exit_code"] == 0
    assert receipt["status"] == "succeeded"
    assert receipt["operation_id"] == effect.effect_identity
    assert result.output == {"value": 42}
    assert process.execution_count() == 1


def test_business_success_false_is_a_completed_structured_output(tmp_path):
    owner, process = make_owner(tmp_path)
    schema = {"type": "object", "properties": {"success": {"type": "boolean"}},
              "required": ["success"], "additionalProperties": False}
    resolution = resolve(owner, package(tmp_path, "def run(arguments):\n    return {'success': False}\n",
                                        output_schema=schema))
    result = resolution.handler.execute({"value": 41}, context(tmp_path))
    assert result.output == {"success": False}
    receipt = owner.read_operation_receipt(result.effect_receipt.result_ref,
                                          expected_hash=result.effect_receipt.result_hash)
    assert receipt["status"] == "succeeded" and receipt["exit_code"] == 0
    assert process.execution_count() == 1


def test_process_receipt_write_failure_is_unknown_even_after_exit_zero(tmp_path, monkeypatch):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path))
    def fail(receipt):
        raise OSError("synthetic receipt write failure")
    monkeypatch.setattr(owner, "_persist_operation_receipt", fail)
    with pytest.raises(HubRuntimeError) as captured:
        resolution.handler.execute({"value": 41}, context(tmp_path))
    assert captured.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
    assert captured.value.details["script_receipt"]["exit_code"] == 0
    assert process.execution_count() == 1


@pytest.mark.parametrize("source", [
    "import os\ndef run(arguments):\n    os._exit(17)\n",
    "def run(arguments):\n    raise RuntimeError('synthetic execution failure')\n",
    "def run(arguments):\n    return {'value': 'wrong schema'}\n",
    "def run(arguments):\n    return {'value': float('nan')}\n",
])
def test_actual_bad_exit_or_result_is_effect_unknown_not_replayable_success(tmp_path, source):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path, source))
    with pytest.raises(HubRuntimeError) as captured:
        resolution.handler.execute({"value": 41}, context(tmp_path))
    assert captured.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
    receipt = captured.value.details["script_receipt"]
    assert receipt["effect_status"] == "unknown"
    assert receipt["process_outcome"] == "completed"
    assert receipt["exit_code"] in {0, 4, 17}
    assert process.execution_count() == 1


@pytest.mark.parametrize("outcome", ["timeout", "cancel", "output"])
def test_actual_worker_limits_return_observed_unknown_receipt(tmp_path, outcome):
    source = "import time\ndef run(arguments):\n    time.sleep(10)\n    return {'value': 42}\n"
    timeout, output_limit = 0.15, 512 * 1024
    if outcome == "output":
        source = "import time\ndef run(arguments):\n    print('x'*131072)\n    time.sleep(10)\n    return {'value': 42}\n"
        timeout, output_limit = 5, 1024
    elif outcome == "cancel":
        timeout = 5
    owner, process = make_owner(tmp_path, timeout, output_limit)
    resolution = resolve(owner, package(tmp_path, source))
    cancelled = threading.Event()
    ctx = replace(context(tmp_path), cancellation_check=cancelled.is_set)
    timer = threading.Timer(0.3, cancelled.set) if outcome == "cancel" else None
    if timer is not None:
        timer.start()
    try:
        with pytest.raises(HubRuntimeError) as captured:
            resolution.handler.execute({"value": 41}, ctx)
        assert captured.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
        receipt = captured.value.details["script_receipt"]
        assert receipt["process_outcome"] == {"timeout": "timed_out", "cancel": "cancelled", "output": "output_limit_exceeded"}[outcome]
        assert "exit_code" in receipt
    finally:
        if timer is not None:
            timer.cancel()
    assert process.execution_count() == 1


def test_original_current_m4_denial_and_non_native_authorized_person(tmp_path):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path))
    repository = InMemoryGovernanceRepository()
    principal = PrincipalRef.person("PID_" + "1" * 26)
    group_id = "PGR_" + "2" * 26
    repository.upsert_group(PermissionGroup(group_id=group_id, name="Synthetic process group",
        soft_prompt_description="Synthetic no-channel fixture.", hard_permissions=frozenset({HardPermission.PROCESS_CONTROL})))
    repository.assign_person_group(principal.principal_id, group_id)
    service = GovernanceService(repository)
    ctx = context(tmp_path)
    ctx = replace(ctx, source=ctx.source.model_copy(update={"adapter": "qq"}),
        governance_caller_binding=GovernanceCallerBinding(run_id=ctx.run_id,
            principal_id=principal.principal_id, permission_group_id=group_id, governance_revision=1))
    decisions = []
    def authorize(context, action):
        decision = service.authorize_effect(EffectAuthorizationRequest(
            principal=PrincipalRef.person(context.governance_caller_binding.principal_id), permission=HardPermission(action)))
        decisions.append(decision)
        return None if decision.allowed else decision.code
    first = node_request(ctx)
    port = ManagedScriptNodePort(owner, lambda _: resolution, authorize, journal_for(first))
    assert port.dispatch(first).status == ProtocolNodeDispatchStatus.COMPLETED
    repository.assign_person_group(principal.principal_id, STRANGER_GROUP_ID)
    second = node_request(ctx, "protocol_synthetic_denied")
    port = replace(port, invocation_journal=journal_for(second))
    result = port.dispatch(second)
    assert result.status == ProtocolNodeDispatchStatus.BLOCKED
    assert result.reason_code == "hard_permission_missing"
    assert decisions[-1].governance_revision > decisions[0].governance_revision
    assert process.execution_count() == 1


def test_withdrawn_or_changed_exact_resolver_pin_never_starts_new_code(tmp_path):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path))
    ctx = context(tmp_path)
    request = node_request(ctx)
    current = [resolution]
    port = ManagedScriptNodePort(owner, lambda _: current[0], lambda *_: None, journal_for(request))
    current[0] = OwnerBindingResolution(False, True, False)
    result = port.dispatch(request)
    assert result.status == ProtocolNodeDispatchStatus.BLOCKED
    assert process.execution_count() == 0


def test_node_journal_failure_after_actual_exit_preserves_uncertain(tmp_path):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path))
    request = node_request(context(tmp_path))
    class FailingFinalJournal:
        def record_node(self, invocation_id, *, node_id, status, receipt):
            if status != "child_started":
                raise OSError("synthetic journal failure")
    port = ManagedScriptNodePort(owner, lambda _: resolution, lambda *_: None, FailingFinalJournal())
    result = port.dispatch(request)
    assert result.status == ProtocolNodeDispatchStatus.UNCERTAIN
    assert result.reason_code == "script_child_result_not_recorded"
    assert result.child_receipt["exit_code"] == 0
    assert process.execution_count() == 1


def test_journal_admission_failure_never_starts_the_actual_process(tmp_path):
    owner, process = make_owner(tmp_path)
    resolution = resolve(owner, package(tmp_path))
    request = node_request(context(tmp_path))
    class FailingAdmissionJournal:
        def record_node(self, invocation_id, *, node_id, status, receipt):
            raise OSError("synthetic child admission failure")
    port = ManagedScriptNodePort(owner, lambda _: resolution, lambda *_: None, FailingAdmissionJournal())
    result = port.dispatch(request)
    assert result.status == ProtocolNodeDispatchStatus.FAILED
    assert result.reason_code == "script_child_admission_not_recorded"
    assert result.child_receipt["effect_status"] == "not_started"
    assert process.execution_count() == 0


def test_ordinary_tool_uses_original_executor_and_real_owner_effect_receipt(tmp_path):
    owner, process = make_owner(tmp_path)
    definition, manifest, files = package(tmp_path)
    resolution = owner.resolve(definition=definition, manifest=manifest, materials=files, context=None)
    profile = resolution.effect_profile
    registration = CapabilityRegistration(definition=CapabilityDefinition(
        capability_id=definition.package_id, llm_name=definition.llm_name, description=definition.description,
        input_schema=VALUE_SCHEMA, output_schema=VALUE_SCHEMA, side_effect=profile.side_effect,
        canonical_action_ref=profile.canonical_action_ref, access_profile=profile.access_profile,
        timeout_seconds=profile.timeout_seconds,
    ), handler=resolution.handler)
    registry, executor, recorder, catalog, ctx = setup_executor(tmp_path, [registration])
    try:
        outcome = executor.execute_ordered([ToolCallItem(tool_name=definition.llm_name, arguments={"value": 41})],
            catalog=catalog, context=ctx).results[0]
        assert outcome.status == ToolExecutionStatus.SUCCEEDED, outcome
        assert outcome.output == {"value": 42}
        assert len(recorder.results) == 1
        assert process.execution_count() == 1
    finally:
        executor.stop()
        registry.stop()


def test_worker_rejects_bad_packet_and_pin_before_user_code():
    source = "raise AssertionError('must not run')\ndef run(arguments): return {}\n"
    sources = {"materials/entry.py": source.encode()}
    pin = script_execution_pin(sources, "materials/entry.py", "run")
    packet = {"protocol": WORKER_PROTOCOL, "runtime_profile": RUNTIME_PROFILE,
              "ref_id": "synthetic", "version": "1", "sources": [
                  {"path": "materials/entry.py", "source": source, "sha256": "0" * 64}],
              "material_path": "materials/entry.py", "entrypoint": "run",
              "definition_hash": pin["definition_hash"], "source_tree_sha256": pin["source_tree_sha256"],
              "arguments": {}, "imports": []}
    result, exit_code = execute_packet(packet)
    assert exit_code == 2
    assert result["user_code_started"] is False
    packet["sources"][0]["sha256"] = hashlib.sha256(source.encode()).hexdigest()
    packet["unexpected_authority"] = "owner"
    result, exit_code = execute_packet(packet)
    assert exit_code == 2
    assert result["reason_code"] == "script_request_invalid"
