"""Actual supervised sidecar owners; only model generation is deterministic."""
from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from core.beichen_hub import (
    CapabilityExecutor, CapabilityRegistry, HubRuntimeConfig, JsonPersonaStateStore,
    RuntimeStateConfig, RuntimeStateService,
)
from core.beichen_hub.bootstrap import DataRootMarkerVerifier, WorkerRuntimeController
from core.beichen_hub.capabilities.builtins import FoundationCapabilityProvider
from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.contracts import utc_now
from core.beichen_hub.coordinator import RunCoordinator
from core.beichen_hub.information_control import InformationDirection, RuntimeCorrelation, build_final_inbound
from core.beichen_hub.information_control.service import InformationControlService
from core.beichen_hub.prompting import PromptManager, PromptingConfig
from core.beichen_hub.sidecar import _supervised_reserved_operations
from core.beichen_hub.sidecar_application import CONNECTOR_INGRESS_HOST_INSTALL_OPERATION, _SidecarYichenHostBridge
from core.beichen_hub.sidecar_protocol import SIDECAR_SESSION_TOKEN_ENV, SidecarHostGatewayError, SidecarProtocolServer
from core.beichen_hub.xingshi_graph.notebook_v3 import SQLiteNotebookV3Repository
from core.beichen_hub.xingshi_graph.thread_ledger_adapter import NotebookThreadLedgerAdapter
from core.beichen_hub.xingshi_migration.capabilities import XingshiMigrationCapabilityProvider
from core.beichen_hub.xingshi_migration.disclosure import MigrationScopedDisclosure
from core.beichen_hub.xingshi_migration.native_target import NativeMigrationTarget, TARGET_OPERATION
from core.beichen_hub.xingshi_migration.request import MIGRATION_REQUEST_OPERATION
from core.beichen_hub.xingshi_migration.service import MigrationTaskService
from core.beichen_hub.xingshi_migration.source import LIBRARY_CAPTURE_OPERATION, LIBRARY_STATUS_OPERATION, NativeLibraryCaptures
from tests.beichen_hub.test_capability_executor import RecordingRecorder
from tests.beichen_hub.test_experience_journal_lifecycle import _request, _service
from tests.beichen_hub.test_information_control_repository import _information, _projections
from tests.beichen_hub.test_xingshi_migration_target_owner import _history
from xingshi_migration_app_diagnostics import FixtureAdmissionDiagnostics, fixture_failure_code
from xingshi_migration_app_processor import MigrationProcessor, preflight_arguments
from xingshi_migration_app_progress import FixtureMigrationProgress


class RuntimeAdmission:
    def __init__(self, coordinator) -> None:
        self.coordinator = coordinator

    def submit_event_with_acceptance(self, event, on_accepted=None):
        return self.coordinator.submit(event, on_accepted=on_accepted)


class MigrationRuntime:
    def __init__(self, root: Path, diagnostics: FixtureAdmissionDiagnostics) -> None:
        self.root = root
        self.diagnostics = diagnostics
        self.gate = None
        self.progress = None
        self.state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(root / "runtime_state")))
        self.notebook = SQLiteNotebookV3Repository(root / "notebook_v3.sqlite3")
        self.source = _service(root / "synthetic-source")
        self.target = _service(root / "experience_journal")
        self.source_application = SimpleNamespace(experience_journal=self.source)
        self.target_application = SimpleNamespace(experience_journal=self.target)
        self.target_port = NativeMigrationTarget()
        self.captures = NativeLibraryCaptures()
        self.accepted: dict[str, dict] = {}
        self.target_probes = 0
        self.source_probes = 0
        self.coordinator = None
        self.executor = None
        self.registry = None
        self.started = False

    def bind_bootstrap_contracts(self, gate, progress) -> None:
        gate.require_closed()
        self.gate, self.progress = gate, progress

    def start(self, gateway) -> None:
        self.gate.require_closed()
        self.gateway = gateway
        self.bridge = _SidecarYichenHostBridge(gateway)
        self.state.start()
        self.notebook.start()
        self.state.logical_work_threads.bind_ledger_port(NotebookThreadLedgerAdapter(self.notebook))
        self.source.start()
        self.target.start()
        if self.source.repository.high_watermark() == 0:
            _history(self.source)
        if self.target.repository.high_watermark() == 0:
            self.append_target("old-target", "old target memory, synthetic")
        self.persona = JsonPersonaStateStore(self.root / "fixture-persona.json")
        self.tool_progress = FixtureMigrationProgress(self.root / "fixture-tool-progress.json")
        scoped_disclosure = self.tool_progress.observe_disclosure(MigrationScopedDisclosure(self.bridge))
        self.registry = CapabilityRegistry(providers=(
            FoundationCapabilityProvider(self.persona, disclosure_repository=self.state.capability_disclosures,
                                         scoped_disclosure=scoped_disclosure),
            XingshiMigrationCapabilityProvider(self.bridge),
        ), persona_store=self.persona)
        self.registry.start()
        self.prompt_manager = PromptManager(
            config=PromptingConfig(), persona_store=self.persona, tool_navigation_provider=self.registry,
            disclosure_repository=self.state.capability_disclosures,
            scoped_disclosure=scoped_disclosure,
        )
        self.executor = CapabilityExecutor(registry=self.registry, recorder=RecordingRecorder(), repository=self.state.tool_executions)
        self.executor.start()
        self.processor = MigrationProcessor(self)
        self.coordinator = RunCoordinator(
            generation=self.gate.snapshot().worker_generation,
            config=HubRuntimeConfig(worker_threads=1, input_queue_size=8, coordinator_interval_seconds=0.005),
            repository=self.state.run_repository,
            processor=CommandRoutingProcessor(delegate=self.processor, prompt_manager=None, prompt_inspection=None),
            confirmation_policy=SameActorConfirmationPolicy(), publish_response=lambda *_args, **_kwargs: None,
            logical_work_threads=self.state.logical_work_threads, effects_gate=self.gate,
            bootstrap_progress=self.progress, formal_task_scheduling=self.state.formal_task_scheduling,
        )
        self.coordinator.start()
        self.tasks = MigrationTaskService(self.bridge, RuntimeAdmission(self.coordinator))
        self.started = True

    def grant_bootstrap_effects(self, receipt: str) -> None:
        self.gate.grant(receipt)
        self.coordinator.activate_effects()
        self.coordinator.enable_ingress()

    def append_target(self, key: str, text: str):
        identity, governance = _projections()
        info = _information(information_id=f"fixture-target-{key}", idempotency_key=f"fixture-target-{key}",
                            direction=InformationDirection.INBOUND, text=text)
        now = utc_now()
        final = build_final_inbound(info, received_at=now, standardized_at=now,
                                   experience_order=self.target.repository.high_watermark() + 1,
                                   identity=identity, governance=governance, source_revision="synthetic-v1",
                                   runtime=RuntimeCorrelation(run_id=f"target-run-{key}"))
        return self.target.append(InformationControlService._append_request(final))

    def handle(self, request, responder, cancelled) -> None:
        migration = request.operation == MIGRATION_REQUEST_OPERATION
        try:
            if migration:
                self.diagnostics.enter("runtime_gate")
            self.gate.require_open()
            if request.operation == CONNECTOR_INGRESS_HOST_INSTALL_OPERATION:
                if set(request.payload) != {"parent_request_id"}:
                    raise ValueError("invalid connector host install")
                self.bridge.install_connector_ingress(request.payload["parent_request_id"])
                value = {"installed": True}
            elif request.operation == MIGRATION_REQUEST_OPERATION:
                if cancelled.is_set():
                    raise SidecarHostGatewayError("xingshi.migration.cancelled")
                self.diagnostics.enter("migration_task_submit")
                value = self.tasks.submit(request.payload)
                self.diagnostics.enter("migration_receipt_store")
                self.accepted[request.payload["operation_id"]] = value
            elif request.operation == TARGET_OPERATION:
                value = self.target_port.handle(application=self.target_application, gateway=self.gateway,
                                                request_id=request.request_id, payload=request.payload,
                                                max_output_bytes=request.max_output_bytes)
            elif request.operation == LIBRARY_CAPTURE_OPERATION:
                value = self.captures.begin(application=self.source_application, gateway=self.gateway,
                                            request_id=request.request_id, payload=request.payload)
            elif request.operation == LIBRARY_STATUS_OPERATION:
                value = self.captures.status(request.payload)
            elif request.operation == "fixture.migration.probe":
                action = request.payload.get("action", "read")
                if action == "source_append":
                    self.source_probes += 1
                    self.source.append(_request(f"source-live-{self.source_probes}", "ordinary source write during migration"))
                elif action == "target_append":
                    self.target_probes += 1
                    self.append_target(f"normal-{self.target_probes}", "ordinary target memory after cutover")
                elif action == "forget_preparation":
                    self.target_port.close()
                    self.target_port = NativeMigrationTarget()
                elif action != "read":
                    raise ValueError("invalid fixture probe")
                value = {
                    "source_high_watermark": self.source.repository.high_watermark(),
                    "target_high_watermark": self.target.repository.high_watermark(),
                    "source_running": self.source._database.started, "target_running": self.target._database.started,
                    "accepted": self.accepted, "processed": self.processor.results,
                    "qualification":self.tool_progress.qualification_snapshot(),
                    "source_page": self.source.page(cursor=0, limit=50).model_dump(mode="json"),
                    "target_page": self.target.page(cursor=0, limit=50).model_dump(mode="json"), "provider_calls": 0,
                }
            else:
                responder.fail("fixture.operation_unknown")
                return
            if migration:
                self.diagnostics.enter("runtime_response")
            responder.complete(value)
        except SidecarHostGatewayError as error:
            if migration:
                self.diagnostics.record(error, boundary="runtime")
                self.diagnostics.enter("runtime_failure_response")
            responder.fail(fixture_failure_code(error))
        except Exception as error:
            if migration:
                self.diagnostics.record(error, boundary="runtime")
                self.diagnostics.enter("runtime_failure_response")
            responder.fail(fixture_failure_code(error))

    def stop(self) -> None:
        if self.coordinator:
            self.coordinator.stop(graceful_timeout_seconds=5)
        if self.executor:
            self.executor.stop()
        if self.registry:
            self.registry.stop()
        self.captures.close()
        self.target_port.close()
        self.source.stop()
        self.target.stop()
        self.notebook.stop()
        self.state.stop()
        self.started = False


def main() -> None:
    if sys.argv[1:] == ["--fixture-preflight"]:
        preflight_arguments()
        print("original capability schemas: seven actual fixture payload shapes accepted; no host, PG or provider")
        return
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-root", required=True)
    arguments, _ = parser.parse_known_args()
    root = Path(arguments.data_root)
    token = os.environ.pop(SIDECAR_SESSION_TOKEN_ENV)
    diagnostics = FixtureAdmissionDiagnostics(root / "fixture-admission-diagnostics.json")
    controller = WorkerRuntimeController(
        worker_mode="normal", runtime_factory=lambda: MigrationRuntime(root, diagnostics),
        marker_verifier=DataRootMarkerVerifier(root, marker_name=".yichen-generation.v1", generation_field="generation_id"),
    )
    reserved, background = _supervised_reserved_operations(controller, worker_mode="normal", repair_control_operation=None)
    server = SidecarProtocolServer(diagnostics.wrap_controller(controller.handle, operation=MIGRATION_REQUEST_OPERATION),
                                  reserved_operations=reserved, background_reserved_operations=background,
                                  on_authenticated=lambda: controller.mark_core_ready(server.host_gateway))
    try:
        server.serve(sys.stdin.buffer, sys.stdout.buffer, token)
    finally:
        controller.stop()


if __name__ == "__main__":
    main()
