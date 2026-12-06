from __future__ import annotations

import json
import hashlib
import queue
import threading
from pathlib import Path
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub.capabilities.backup_repair import (
    BackupRepairCapabilityProvider, REPAIR_CAPABILITY_ACTIONS, REPAIR_OWNER_OPERATION,
    RepairCapabilityPolicy,
)
from core.beichen_hub.contracts import (
    CapabilityDefinition, CapabilityPolicyOutcome, CapabilitySideEffect, HubRunStatus,
    TraceCategory, TraceRecord, canonical_json_hash, utc_now,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.recovery.repair_harness import RepairHarness
from core.beichen_hub.responsibility import ResponsibilityConfig
from core.llm_core import (
    ChatOutput, EventType, LLMEvent, TextOutputItem, TimingInfo, ToolCall,
    ToolCallOutputItem, UsageInfo,
)


class NativeContractBridge:
    def __init__(self):
        self.calls = []
        self.denied = set()

    def request(self, run_id, operation, payload):
        self.calls.append((run_id, operation, payload))
        if payload["action"] == "authorize":
            assert json.loads(payload["arguments_json"]) == payload["arguments"]
            assert hashlib.sha256(payload["arguments_json"].encode("utf-8")).hexdigest() == payload["arguments_sha256"]
            return {key: payload[key] for key in ("capability_id", "execution_id", "arguments_sha256")} | {
                "allowed": payload["capability_id"] not in self.denied, "scope_sha256": "a" * 64,
            }
        if operation == REPAIR_OWNER_OPERATION and payload["action"] == "catalog":
            return {"schema_version": 1, "tools": [
                {"capability_id": capability_id, "available": True}
                for capability_id in REPAIR_CAPABILITY_ACTIONS
            ], "scope": {"local": True, "identity_kind": "native_authenticated", "workspace_scope": "personal", "repair_mode": True}}
        return {"references": [], "native_reference_evidence": "original-reference-result"}


def test_python_producer_matches_shared_strict_native_request_fixture():
    fixture = json.loads((Path(__file__).resolve().parents[1] / "fixtures" / "backup_repair_native_contract_v1.json").read_text(encoding="utf-8"))
    bridge = NativeContractBridge()
    registrations = {item.definition.capability_id: item for item in BackupRepairCapabilityProvider(bridge).load()}
    for case in fixture["requests"]:
        registration = registrations[case["capability_id"]]
        Draft202012Validator(registration.definition.input_schema).validate(case["arguments"])
        registration.handler.execute(case["arguments"], SimpleNamespace(run_id="fixture-run"))
        assert bridge.calls[-1] == ("fixture-run", case["operation"], case["request"])
        bad = {**case["arguments"], "owner_id": "forged-owner"}
        assert list(Draft202012Validator(registration.definition.input_schema).iter_errors(bad))
        assert registration.definition.foundational is False
        if case["request"]["action"].endswith("_propose"):
            assert registration.definition.side_effect == CapabilitySideEffect.ADMINISTRATIVE
            assert registration.definition.canonical_action_ref == "system.maintenance"
    case = fixture["authorization"]
    assert canonical_json_hash(case["arguments"]) == case["arguments_sha256"]
    definition = registrations[case["capability_id"]].definition
    request = SimpleNamespace(capability_id=definition.capability_id, llm_name=definition.llm_name,
        execution_id=case["execution_id"], arguments=case["arguments"])
    assert RepairCapabilityPolicy(bridge).evaluate(request, definition, SimpleNamespace(run_id="fixture-run")).outcome == CapabilityPolicyOutcome.ALLOW
    assert bridge.calls[-1][2] == case
    vector = fixture["canonical_hash_vector"]
    assert canonical_json_hash(vector["arguments"]) == vector["arguments_sha256"]
    vector = fixture["canonical_float_vector"]
    assert json.loads(vector["arguments_json"]) == vector["arguments"]
    assert hashlib.sha256(vector["arguments_json"].encode("utf-8")).hexdigest() == vector["arguments_sha256"]


def test_authorize_producer_binds_exact_float_json_bytes_without_rust_reserialization():
    fixture = json.loads((Path(__file__).resolve().parents[1] / "fixtures" / "backup_repair_native_contract_v1.json").read_text(encoding="utf-8"))
    vector = fixture["canonical_float_vector"]
    bridge = NativeContractBridge()
    definition = next(item.definition for item in BackupRepairCapabilityProvider(bridge).load()
                      if item.definition.capability_id == "beichen.xingshi.repair.maintenance_propose")
    arguments = {**fixture["authorization"]["arguments"], "zones": vector["arguments"]}
    request = SimpleNamespace(capability_id=definition.capability_id, llm_name=definition.llm_name,
                              execution_id="float-admission-fixture", arguments=arguments)
    assert RepairCapabilityPolicy(bridge).evaluate(request, definition, SimpleNamespace(run_id="fixture-run")).outcome == CapabilityPolicyOutcome.ALLOW
    payload = bridge.calls[-1][2]
    expected_json = json.dumps(arguments, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    assert payload["arguments_json"] == expected_json
    assert '1e+20' in expected_json and '1e-07' in expected_json
    assert payload["arguments_sha256"] == hashlib.sha256(expected_json.encode("utf-8")).hexdigest()


def test_native_admission_uses_executor_identity_not_model_fields_and_denial_is_local():
    bridge = NativeContractBridge()
    registrations = {item.definition.capability_id: item for item in BackupRepairCapabilityProvider(bridge).load()}
    policy = RepairCapabilityPolicy(bridge)
    maintenance = registrations["beichen.xingshi.repair.maintenance_propose"].definition
    request = SimpleNamespace(capability_id=maintenance.capability_id, llm_name=maintenance.llm_name,
                              execution_id="executor-operation-1", arguments={"reason": "synthetic 修复", "expected_revision": 3})
    context = SimpleNamespace(run_id="incident-run")
    bridge.denied.add(maintenance.capability_id)
    assert policy.evaluate(request, maintenance, context).outcome == CapabilityPolicyOutcome.DENY
    assert bridge.calls[-1][2]["execution_id"] == "executor-operation-1"
    reference = registrations["beichen.xingshi.backup_reference.list"].definition
    reference_request = SimpleNamespace(capability_id=reference.capability_id, llm_name=reference.llm_name,
                                        execution_id="executor-operation-2", arguments={})
    assert policy.evaluate(reference_request, reference, context).outcome == CapabilityPolicyOutcome.ALLOW


@pytest.mark.parametrize("effect,outcome", (
    (CapabilitySideEffect.NONE, CapabilityPolicyOutcome.ALLOW),
    (CapabilitySideEffect.READ, CapabilityPolicyOutcome.ALLOW),
    (CapabilitySideEffect.WRITE, CapabilityPolicyOutcome.DENY),
    (CapabilitySideEffect.ADMINISTRATIVE, CapabilityPolicyOutcome.DENY),
    (CapabilitySideEffect.EXTERNAL, CapabilityPolicyOutcome.DENY),
))
def test_fixed_navigation_admits_original_none_or_read_but_never_writes(effect, outcome):
    bridge = NativeContractBridge()
    definition = CapabilityDefinition(capability_id="beichen.describe_capability", llm_name="beichen_describe_capability",
        description="Read one exact current definition.", input_schema={"type": "object"}, side_effect=effect)
    request = SimpleNamespace(capability_id=definition.capability_id, llm_name=definition.llm_name,
                              execution_id="navigation-operation", arguments={"name": "beichen.xingshi.backup_reference.list"})
    assert RepairCapabilityPolicy(bridge).evaluate(request, definition, SimpleNamespace(run_id="fixture-run")).outcome == outcome
    assert bridge.calls == []


class ScriptedCore:
    """Scripted provider transport; AgentRunner/Executor/state owners are real."""
    def __init__(self, *, undeclared_call=False):
        self.runtime_config = SimpleNamespace(output_queue_size=0)
        self.events = queue.Queue()
        self.requests = []
        self.undeclared_call = undeclared_call

    def start(self):
        pass

    def stop(self):
        pass

    def cancel(self, task_id):
        return False

    def get_event(self, timeout=None):
        return self.events.get(timeout=timeout)

    def submit(self, request):
        self.requests.append(request)
        index = len(self.requests)
        if index == 1 and not self.undeclared_call:
            item = ToolCallOutputItem(tool_call=ToolCall(call_id="describe-reference", name="beichen_describe_capability",
                arguments={"name": "beichen.xingshi.backup_reference.list"}))
        elif index == 2 or self.undeclared_call and index == 1:
            item = ToolCallOutputItem(tool_call=ToolCall(call_id="read-reference", name="xingshi_reference_list", arguments={}))
        else:
            item = TextOutputItem(text="The original reference result was inspected.")
        task_id = f"scripted-task-{index}"
        self.events.put(LLMEvent(event_type=EventType.TASK_COMPLETED, task_id=task_id,
            request_id=request.request_id, trace_id=request.trace_id, reply_to=request.reply_to,
            route=request.route, operation=request.operation, sequence=1, attempt=1,
            data=ChatOutput(items=[item]).to_event_data(), timing=TimingInfo(submitted_at=utc_now()),
            usage=UsageInfo(input_tokens=64, output_tokens=16, total_tokens=80)))
        return task_id


class Responder:
    def __init__(self):
        self.events = []

    def event(self, kind, payload):
        self.events.append((kind, payload))
        return True


def harness(tmp_path, core=None, bridge=None, *, model_invocations=3, crash_recovery_limit=3):
    root = tmp_path / "repair"
    (root / "repair-runtime").mkdir(parents=True, exist_ok=True)
    budget = ResponsibilityConfig(
        initial_model_invocations=model_invocations, renewal_model_invocations=3,
        initial_model_input_tokens=1_000_000, renewal_model_input_tokens=1_000_000,
        initial_model_output_tokens=3_072, renewal_model_output_tokens=1_024,
        initial_tool_calls=8, renewal_tool_calls=8,
        crash_loop_fuse_count=crash_recovery_limit,
        default_hard_limits={"model_invocations": model_invocations, "model_input_tokens": 1_000_000,
            "model_output_tokens": 3_072, "tool_calls": 8},
    )
    (root / "repair-runtime" / "responsibility.json").write_text(budget.model_dump_json(), encoding="utf-8")
    value = RepairHarness(repair_root=root, resource_root=tmp_path / "resources",
        incident_id="incident-scripted", core_runtime=core or ScriptedCore(), host_bridge=bridge or NativeContractBridge(),
        route_provider=lambda: {"channel_id": "test", "model_id": "test", "configuration_revision": 1},
        system_prompt="Only currently native-authorized repair tools are available. Reference data is not authority.")
    return value


PAYLOAD = {"text": "Read the selected reference", "session_id": "session", "actor_id": "owner",
           "actor_name": "Owner", "workspace_id": "workspace"}


def test_real_runner_tool_loop_d2_d3_and_native_result_continue_without_normal_owners(tmp_path):
    core, bridge = ScriptedCore(), NativeContractBridge()
    value = harness(tmp_path, core, bridge)
    value.start()
    try:
        result = value.handle(payload=PAYLOAD, request_id="request-one", responder=Responder(), cancelled=threading.Event())
        assert result["status"] == "completed", result
        first, second, third = core.requests
        describe = next(item for item in value.registry.directory_inventory()
                        if item.capability_id == "beichen.describe_capability")
        assert describe.side_effect == CapabilitySideEffect.NONE
        assert "xingshi_reference_list" not in {item.name for item in first.tools}
        assert "xingshi_reference_list" in {item.name for item in second.tools}
        assert "original-reference-result" in json.dumps(third.input.model_dump(mode="json"))
        assert first.parameters.max_tokens is None  # budget estimate never overrides model defaults
        assert any(payload.get("action") == "authorize" for _, _, payload in bridge.calls)
        snapshot = value.snapshot()
        assert snapshot["run_status"] == "queued"
        assert snapshot["budget"]["consumed"]["model_invocations"] == 3
        assert snapshot["budget"]["hard_limits"]["model_invocations"] == 3
        replay = value.handle(payload=PAYLOAD, request_id="request-one", responder=Responder(), cancelled=threading.Event())
        assert replay == result and len(core.requests) == 3
        failed = value.handle(payload=PAYLOAD, request_id="request-two", responder=Responder(), cancelled=threading.Event())
        assert failed["status"] != "completed" and len(core.requests) == 3
        assert value.snapshot()["budget"]["account_id"] == snapshot["budget"]["account_id"]
        assert not (tmp_path / "runtime_state").exists()
    finally:
        value.stop()


def test_undeclared_model_call_never_reaches_native_owner(tmp_path):
    core, bridge = ScriptedCore(undeclared_call=True), NativeContractBridge()
    value = harness(tmp_path, core, bridge)
    value.start()
    try:
        value.handle(payload=PAYLOAD, request_id="request-forged", responder=Responder(), cancelled=threading.Event())
        assert not any(payload.get("action") in {"authorize", "list"} for _, _, payload in bridge.calls)
    finally:
        value.stop()


def test_terminal_incident_owner_cannot_reset_budget_or_claim_active(tmp_path):
    value = harness(tmp_path)
    value.start()
    try:
        result = value.handle(payload=PAYLOAD, request_id="request-one", responder=Responder(), cancelled=threading.Event())
        assert result["status"] == "completed", result
        snapshot = value.snapshot()
        value.state.run_repository.cancel_if_active(snapshot["run_id"], "synthetic incident closed")
        with pytest.raises(HubRuntimeError, match="terminal or waiting"):
            value.handle(payload=PAYLOAD, request_id="request-next", responder=Responder(), cancelled=threading.Event())
        assert value.snapshot()["budget"]["account_id"] == snapshot["budget"]["account_id"]
    finally:
        value.stop()


def _abrupt_stop(value):
    # Close transport/files without the harness's graceful Run parking, as an
    # interrupted worker would leave the original durable RUNNING record.
    for component in (value.gateway, value.executor, value.registry, value.state, value.evidence):
        component.stop()
    value._started = False
    value._stop.set()


def test_new_instance_recovers_running_original_lease_and_budget_without_lending_scope(tmp_path):
    first = harness(tmp_path, model_invocations=6)
    resumed = None
    first.start()
    try:
        original = first.handle(payload=PAYLOAD, request_id="request-one", responder=Responder(), cancelled=threading.Event())
        assert original["status"] == "completed", original
        running = first._require_owner(first._event(PAYLOAD, "interrupted-turn"))
        assert running.state.status == HubRunStatus.RUNNING
        assert running.execution_lease_id == first._lease
        before = first.snapshot()
        original_lease = first._lease
        _abrupt_stop(first)
        first = None

        core, bridge = ScriptedCore(), NativeContractBridge()
        resumed = harness(tmp_path, core, bridge, model_invocations=6)
        resumed.start()
        recovered = resumed.state.run_repository.get(before["run_id"])
        assert recovered.state.status == HubRunStatus.QUEUED
        assert recovered.execution_lease_id is None and recovered.execution_generation is None
        assert recovered.crash_recovery_count == 1
        assert resumed._lease != original_lease
        assert resumed.snapshot()["budget"] == before["budget"]

        # A different authenticated scope cannot claim the old Run, allocate a
        # new account, or make even a catalog RPC before failing closed.
        for field in ("actor_id", "session_id", "workspace_id"):
            foreign = {**PAYLOAD, field: "foreign-" + PAYLOAD[field]}
            with pytest.raises(HubRuntimeError, match="conversation scope changed"):
                resumed.handle(payload=foreign, request_id=f"foreign-{field}", responder=Responder(), cancelled=threading.Event())
            unchanged = resumed.state.run_repository.get(before["run_id"])
            assert unchanged.state == recovered.state
            assert unchanged.execution_lease_id is None
            assert resumed.snapshot()["budget"] == before["budget"]
        assert core.requests == [] and bridge.calls == []

        replay = resumed.handle(payload=PAYLOAD, request_id="request-one", responder=Responder(), cancelled=threading.Event())
        assert replay == original and core.requests == [] and bridge.calls == []
        continued = resumed.handle(payload=PAYLOAD, request_id="request-two", responder=Responder(), cancelled=threading.Event())
        assert continued["status"] == "completed" and len(core.requests) == 3, continued
        after = resumed.snapshot()
        assert after["run_id"] == before["run_id"] and after["run_status"] == "queued"
        assert after["budget"]["account_id"] == before["budget"]["account_id"]
        assert after["budget"]["hard_limits"] == before["budget"]["hard_limits"]
        assert after["budget"]["consumed"]["model_invocations"] == 6
    finally:
        if first is not None:
            first.stop()
        if resumed is not None:
            resumed.stop()


def test_recovered_admitted_request_without_final_receipt_stays_uncertain_without_redispatch(tmp_path):
    first = harness(tmp_path, model_invocations=6)
    resumed = None
    first.start()
    try:
        result = first.handle(payload=PAYLOAD, request_id="request-one", responder=Responder(), cancelled=threading.Event())
        assert result["status"] == "completed", result
        request_id = "request-admitted-before-crash"
        event = first._event(PAYLOAD, request_id)
        owner = first._require_owner(event)
        marker = "trc_" + hashlib.sha256(("admitted:" + request_id).encode()).hexdigest()[:32]
        first.evidence.trace_repository.save(TraceRecord(
            trace_record_id=marker, category=TraceCategory.RUNTIME_EVENT,
            name="repair.turn.admitted", source_component="beichen.repair_harness",
            run_id=owner.state.run_id, event_id=event.event_id,
            payload={"input_sha256": canonical_json_hash({"request_id": request_id, "payload": PAYLOAD})},
        ))
        before = first.snapshot()
        _abrupt_stop(first)
        first = None

        core, bridge = ScriptedCore(), NativeContractBridge()
        resumed = harness(tmp_path, core, bridge, model_invocations=6)
        resumed.start()
        assert resumed.snapshot()["run_status"] == "queued"
        for _ in range(2):
            with pytest.raises(HubRuntimeError) as captured:
                resumed.handle(payload=PAYLOAD, request_id=request_id, responder=Responder(), cancelled=threading.Event())
            assert captured.value.code == "beichen.repair_request_uncertain"
        assert core.requests == [] and bridge.calls == []
        assert resumed.snapshot()["run_id"] == before["run_id"]
        assert resumed.snapshot()["budget"] == before["budget"]
    finally:
        if first is not None:
            first.stop()
        if resumed is not None:
            resumed.stop()


def test_original_crash_fuse_terminates_owner_without_fresh_account_or_model(tmp_path):
    current = harness(tmp_path, crash_recovery_limit=1)
    current.start()
    try:
        owner = current._require_owner(current._event(PAYLOAD, "crash-one"))
        before = current.snapshot()
        for recovery in (1, 2):
            _abrupt_stop(current)
            current = harness(tmp_path, crash_recovery_limit=1)
            current.start()
            record = current.state.run_repository.get(owner.state.run_id)
            assert record.crash_recovery_count == recovery
            if recovery == 1:
                assert record.state.status == HubRunStatus.QUEUED
                current._require_owner(current._event(PAYLOAD, "crash-two"))
            else:
                assert record.state.status == HubRunStatus.CANCELLED
                assert record.state.cancellation_reason == "run.crash_recovery_budget_exhausted"
        with pytest.raises(HubRuntimeError, match="terminal or waiting"):
            current.handle(payload=PAYLOAD, request_id="after-fuse", responder=Responder(), cancelled=threading.Event())
        assert current.snapshot()["run_id"] == before["run_id"]
        assert current.snapshot()["budget"] == before["budget"]
        assert current.gateway._core.requests == [] and current._bridge.calls == []
    finally:
        current.stop()


def test_live_foreign_lease_is_never_accepted_or_parked_as_this_instance(tmp_path):
    value = harness(tmp_path)
    value.start()
    try:
        owner = value._require_owner(value._event(PAYLOAD, "first-turn"))
        value._park_owner()
        foreign = value.state.run_repository.claim_for_execution(owner.state.run_id, generation=9, lease_id="foreign-runtime")
        with pytest.raises(HubRuntimeError) as captured:
            value.handle(payload=PAYLOAD, request_id="borrow-foreign-run", responder=Responder(), cancelled=threading.Event())
        assert captured.value.code == "beichen.repair_incident_in_use"
        value._park_owner()
        unchanged = value.state.run_repository.get(owner.state.run_id)
        assert unchanged.state == foreign.state
        assert unchanged.execution_lease_id == "foreign-runtime" and unchanged.execution_generation == 9
        assert value.gateway._core.requests == [] and value._bridge.calls == []
    finally:
        value.stop()
