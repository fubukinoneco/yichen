"""Opt-in synthetic native worker, retaining the original application/host owners."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from tests.fixtures.beichen_bounded_provider_runtime import FixtureError, build_runtime
from tests.fixtures.beichen_provider_closure_packet import (
    ClosureScopePolicy, DeterministicClosureModel, LIMITS, load_packet,
    producer_prompt, consumer_prompt, specimens,
)


def original_results(application, request_id):
    from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
    record = application.runtime_state.run_repository.find_by_deduplication_key(
        f"{application.native_connector.connector_id}:{request_id}")
    if record is None:
        return None, []
    run_id = str(record.state.run_id)
    trace = application.xingshi_graph.trace_for_run(run_id, limit=257)
    if len(trace) > 256:
        raise FixtureError("fixture.closure_trace_bound_exceeded")
    results, seen = [], set()
    for item in trace:
        if item.name != "tool.execution.requested" or not item.tool_call_id or item.tool_call_id in seen:
            continue
        seen.add(item.tool_call_id)
        result = application.runtime_state.tool_executions.lookup_by_identity(run_id, item.tool_call_id)
        if result is not None:
            evidence = application.runtime_state.tool_executions.project_evidence(result.execution_id, ToolEvidenceTier.T0)
            results.append(evidence.content)
    return record, results


def _one(results, name, *, action=None):
    matches = [item for item in results if item["result"]["llm_name"] == name
               and (action is None or item["request"]["arguments"].get("action") == action)]
    if len(matches) != 1:
        raise FixtureError("fixture.closure_exact_tool_count_failed")
    return matches[0]


def audit(application, packet, guard):
    from core.beichen_hub.contracts import AbilityProtocol
    from core.beichen_hub.sequence_protocol.package_archive import read_archive
    from core.beichen_hub.sequence_protocol.package_portable import directory_files
    from core.beichen_hub.sequence_protocol.package import _load_candidate
    report = {"checkpoint": packet["checkpoint"], "mode": packet["mode"],
              "ready": True, "completed": False, "budget": guard.snapshot(), "runs": {},
              "scope": packet["scope"], "native_authority": "original_host_bridge_not_fixture_grant"}
    gathered = {}
    for phase, request_id in packet["requests"].items():
        record, results = original_results(application, request_id)
        if record is None:
            continue
        gathered[phase] = results
        report["runs"][phase] = {"request_id": request_id, "run_id": str(record.state.run_id),
                                 "status": record.state.status.value,
                                 "tool_count": len(results), "root_event_id": str(record.root_event.event_id)}
        for item in results:
            result = item["result"]
            if result["status"] != "succeeded":
                expected = (phase == "consumer" and result["llm_name"] == "xingshi_mutate_business"
                            and result.get("output") == {"dependency_code": "xingshi.business.state_changed"})
                if not expected:
                    raise FixtureError("fixture.closure_unexpected_tool_failure")
        (Path(packet["owned_root"]) / f"original-{phase}-tool-evidence.json").write_text(
            json.dumps(results, ensure_ascii=True, indent=2), encoding="utf-8")
    producer = gathered.get("producer")
    if producer is None or report["runs"]["producer"]["status"] != "completed":
        return report
    created = _one(producer, "beichen_sequence_create_protocol")
    checked = _one(producer, "beichen_sequence_validate_protocol")
    registered = _one(producer, "beichen_sequence_register_protocol")
    used = _one(producer, "beichen_sequence_run_protocol")
    if (not checked["result"]["output"].get("valid")
            or not registered["result"]["output"].get("catalog_loaded")
            or registered["request"]["arguments"]["candidate_id"] != created["result"]["output"]["candidate_id"]
            or used["result"]["output"].get("status") != "completed"
            or not used["result"]["output"].get("node_receipts")
            or not registered["effect"].get("receipt") or not used["effect"].get("receipt")):
        raise FixtureError("fixture.closure_author_receipt_failed")
    receipts = used["result"]["output"]["node_receipts"]
    if (len(receipts) != 1 or receipts[0]["capability_id"] != "beichen.sequence.list_protocols"
            or receipts[0]["status"] != "succeeded" or receipts[0]["protocol_node_id"] != "list"
            or receipts[0]["parent_operation_id"] != used["result"]["execution_id"]):
        raise FixtureError("fixture.closure_original_tool_owner_failed")
    child = next((item for item in producer if item["result"]["execution_id"] == receipts[0]["execution_id"]), None)
    if (child is None or child["caller_binding"]["origin_kind"] != "ability_protocol"
            or child["caller_binding"]["protocol_invocation_id"] != receipts[0]["protocol_invocation_id"]):
        raise FixtureError("fixture.closure_original_child_binding_failed")
    material = _one(producer, "beichen_sequence_create_package")["result"]["output"]
    exported = _one(producer, "beichen_sequence_export_package")
    output = exported["result"]["output"]
    if (material["candidate_id"] != output["candidate_id"]
            or not output["carried_materials_complete"] or output["execution_allowed"]
            or output["runtime_dependencies_verified"] or output["nested_protocol_mapping_count"] != 2
            or len(exported["result"]["response_attachments"]) != 1 or not exported["effect"].get("receipt")):
        raise FixtureError("fixture.closure_passive_export_failed")
    artifact = application.sequence_packages.artifact_path(output["artifact_id"])
    contents = artifact.read_bytes()
    files = read_archive(contents)
    _, _, expected = specimens(packet["marker"])
    if any(files.get(name) != content for name, content in expected.items()):
        raise FixtureError("fixture.closure_material_bytes_changed")
    candidate = application.sequence_protocol_author.store.root / output["candidate_id"]
    expected_definition = AbilityProtocol.model_validate(packet["package"]["definition"]).model_dump(mode="json")
    if directory_files(candidate) != files or _load_candidate(candidate)[0].model_dump(mode="json") != expected_definition:
        raise FixtureError("fixture.closure_original_candidate_changed")
    report["producer"] = {"candidate_id": output["candidate_id"], "manifest_hash": output["manifest_hash"],
                          "artifact_id": output["artifact_id"], "archive_sha256": hashlib.sha256(contents).hexdigest(),
                          "material_file_count": len(expected), "all_material_bytes_match": True,
                          "ordinary_registered_and_used": True, "execution_allowed": False}
    consumer = gathered.get("consumer")
    if consumer is None or report["runs"]["consumer"]["status"] != "completed":
        return report
    imported = _one(consumer, "beichen_sequence_import_package")
    inspected = _one(consumer, "beichen_sequence_inspect_package")
    reexport = _one(consumer, "beichen_sequence_export_package")
    for item in (imported, inspected, reexport):
        observed = item["result"]["output"]
        if (observed["manifest_hash"] != output["manifest_hash"]
                or not observed["carried_materials_complete"] or observed["execution_allowed"]
                or observed["registered"]):
            raise FixtureError("fixture.closure_import_authority_changed")
    repeated = application.sequence_packages.artifact_path(reexport["result"]["output"]["artifact_id"]).read_bytes()
    if repeated != contents or not imported["effect"].get("receipt") or not reexport["effect"].get("receipt"):
        raise FixtureError("fixture.closure_reexport_bytes_changed")
    mutations = [item for item in consumer if item["result"]["llm_name"] == "xingshi_mutate_business"]
    if len(mutations) != 3:
        raise FixtureError("fixture.closure_mutation_count_failed")
    create = next(item for item in mutations if item["request"]["arguments"]["action"] == "create")
    updates = [item for item in mutations if item["request"]["arguments"]["action"] == "update"]
    successful = next(item for item in updates if item["result"]["status"] == "succeeded")
    conflict = next(item for item in updates if item["result"]["status"] == "failed")
    record_id = create["result"]["output"]["record_id"]
    if (successful["request"]["arguments"]["expected_modified_at"] != conflict["request"]["arguments"]["expected_modified_at"]
            or successful["result"]["output"]["modified_at"] == successful["request"]["arguments"]["expected_modified_at"]
            or conflict["result"].get("output") != {"dependency_code": "xingshi.business.state_changed"}
            or any(item["request"]["arguments"].get("record_id", record_id) != record_id for item in mutations)):
        raise FixtureError("fixture.closure_stale_cas_failed")
    readbacks = [item["result"]["output"] for item in consumer if item["result"]["llm_name"] == "xingshi_query"
                 and item["request"]["arguments"].get("dataset") == "temporary_knowledge"]
    final = next((row for row in readbacks[-1]["records"] if row["record_id"] == record_id), None)
    if (final is None or final["content"] != f"{packet['marker']} revision two"
            or final["modified_at"] != successful["result"]["output"]["modified_at"]):
        raise FixtureError("fixture.closure_business_readback_failed")
    report.update(completed=True, consumer={"record_id": record_id,
        "mutation_ids": [create["result"]["output"]["mutation_id"], successful["result"]["output"]["mutation_id"]],
        "modified_at": final["modified_at"], "content": final["content"], "stale_cas_rejected": True,
        "manifest_hash": imported["result"]["output"]["manifest_hash"], "archive_bytes_identical": True})
    return report


def _prepare_resources(resources):
    from core.llm_core.contracts import RuntimeConfig, DebugConfig
    config = resources / "core" / "llm_core" / "config"
    config.mkdir(parents=True, exist_ok=True)
    for name, data in {"channels.json": {"channels": []}, "runtime.json": RuntimeConfig().model_dump(mode="json"),
                       "debug.json": DebugConfig(console=False, jsonl_path=None, include_prompt_content=False).model_dump(mode="json")}.items():
        (config / name).write_text(json.dumps(data, ensure_ascii=True), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-root", type=Path, required=True)
    parser.add_argument("--resource-root", type=Path, required=True)
    args, _ = parser.parse_known_args()
    packet = load_packet(Path(os.environ["YICHEN_BEICHEN_CLOSURE_PACKET"]))
    root = Path(packet["owned_root"]).resolve()
    data, resources = root / "native-data", root / "sidecar-runtime" / "_internal"
    if not args.data_root.samefile(data) or not args.resource_root.samefile(resources):
        raise FixtureError("fixture.closure_native_roots_refused")
    if packet["mode"] == "live" and os.environ.get("YICHEN_BEICHEN_CLOSURE_LIVE_APPROVED") != packet["marker"]:
        raise FixtureError("fixture.closure_live_gate_missing")
    _prepare_resources(resources)
    source = Path(packet["source_config"])
    channel, model = packet["channel_id"], packet["model_id"]
    substitute = DeterministicClosureModel(packet)
    if packet["mode"] == "fake":
        source = resources / "synthetic-provider-source"
        source.mkdir()
        channel, model = "closure_volc", "closure_model"
        (source / "channels.json").write_text(json.dumps({"channels": [{
            "channel_id": channel, "provider_id": "volcengine", "adapter": "volcengine", "channel_role": "chat", "enabled": True,
            "auth_kind": "bearer", "api_key": "sk-synthetic-closure-only-123456", "base_url": "https://closure.invalid/v1",
            "options": {"api_variant": "openai_chat_completions"},
            "models": [{"model_id": model, "provider_model": model, "operations": ["chat"], "capabilities": ["tool_calling"]}]}]}), encoding="utf-8")
    from core.beichen_hub import sidecar_application as module
    from core.beichen_hub.bootstrap import DataRootMarkerVerifier, WorkerRuntimeController
    from core.beichen_hub.sidecar import SidecarRoots, _supervised_reserved_operations
    from core.beichen_hub.sidecar_protocol import SIDECAR_SESSION_TOKEN_ENV, SidecarProtocolServer
    from core.beichen_hub.personality_model import PersonalityModelBinding
    original_application = module.BeichenApplication
    runtime_holder = {}

    def factory(**kwargs):
        from core.beichen_hub import LLMCoreMaintenanceConfig
        from core.llm_core.remote_call.http_transport import HttpTransport
        from core.llm_core.remote_call.providers.openai import adapter as adapter_module
        if packet["mode"] == "fake":
            import httpx
            with patch.object(adapter_module, "HttpTransport", lambda **options: HttpTransport(**options, transport=httpx.MockTransport(lambda request: substitute.response(json.loads(request.content))))):
                runtime, guard = build_runtime(source, data, channel, model, LIMITS)
        else:
            runtime, guard = build_runtime(source, data, channel, model, LIMITS)
        runtime_holder.update(runtime=runtime, guard=guard)
        kwargs.update(core_runtime=runtime, maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
        application = original_application(**kwargs)
        application.capability_executor._policy = ClosureScopePolicy(application.capability_executor._policy, packet)
        revision = application.personality_model.snapshot().revision or 0
        changed = application.personality_model.switch_model(PersonalityModelBinding(channel_id=channel, model_id=model), expected_revision=revision)
        if changed.kind.value not in {"activated", "unchanged"}:
            raise FixtureError("fixture.closure_route_unavailable")
        return application

    class NativeClosureRuntime(module.SidecarApplicationRuntime):
        def start(self, gateway):
            with patch.object(module, "BeichenApplication", factory):
                super().start(gateway)

        def handle(self, request, responder, cancelled):
            if request.operation == "fixture.migration.probe":
                try:
                    if self._bootstrap_effects_gate is None:
                        raise FixtureError("fixture.closure_bootstrap_gate_missing")
                    self._bootstrap_effects_gate.require_open()
                    if request.payload != {"action": "read"}:
                        raise FixtureError("fixture.closure_probe_refused")
                    value = audit(self.application, packet, runtime_holder["guard"])
                    (root / "closure-original-report.json").write_text(json.dumps(value, ensure_ascii=True, indent=2), encoding="utf-8")
                    responder.complete(value)
                except BaseException:
                    responder.fail("fixture.closure_original_evidence_failed")
                return
            super().handle(request, responder, cancelled)

        def stop(self):
            application_stopped, manager_closed = False, False
            try:
                super().stop()
                application_stopped = True
            finally:
                if runtime_holder.get("runtime") is not None:
                    try:
                        runtime_holder["runtime"].manager.close()
                        manager_closed = True
                    finally:
                        (root / "closure-worker-exit.json").write_text(json.dumps({
                            "mode": packet["mode"], "scope": packet["scope"],
                            "original_application_stop_returned": application_stopped,
                            "original_manager_close_returned": manager_closed,
                            "budget": runtime_holder["guard"].snapshot(),
                        }, ensure_ascii=True, indent=2), encoding="utf-8")

    token = os.environ.pop(SIDECAR_SESSION_TOKEN_ENV)
    controller = WorkerRuntimeController(worker_mode="normal", runtime_factory=lambda: NativeClosureRuntime(SidecarRoots(data, resources)),
        marker_verifier=DataRootMarkerVerifier(data, marker_name=".yichen-generation.v1", generation_field="generation_id"))
    reserved, background = _supervised_reserved_operations(controller, worker_mode="normal", repair_control_operation=None)
    server = SidecarProtocolServer(controller.handle, reserved_operations=reserved, background_reserved_operations=background,
                                   on_authenticated=lambda: controller.mark_core_ready(server.host_gateway))
    try:
        server.serve(sys.stdin.buffer, sys.stdout.buffer, token)
    finally:
        controller.stop()


if __name__ == "__main__":
    if len(sys.argv) == 6 and sys.argv[1] == "--render-prompt":
        packet = load_packet(Path(sys.argv[2]))
        if sys.argv[3] not in {"producer", "consumer"}:
            raise SystemExit("fixture.closure_prompt_phase_refused")
        rendered = producer_prompt(packet, sys.argv[4]) if sys.argv[3] == "producer" else consumer_prompt(packet, sys.argv[4])
        target = Path(sys.argv[5]).resolve()
        if (target.name != f"{sys.argv[3]}-prompt.txt" or target.exists()
                or not target.parent.samefile(Path(packet["owned_root"]))):
            raise SystemExit("fixture.closure_prompt_root_refused")
        target.write_text(rendered, encoding="utf-8")
    else:
        try:
            main()
        except BaseException:
            print('{"error":"fixture.closure_worker_failed","details_suppressed":true}', file=sys.stderr)
            raise SystemExit(2) from None
