"""Synthetic authority transport only; no native/accepted-run acceptance claim."""
from __future__ import annotations

from types import SimpleNamespace

from core.beichen_hub import (
    CapabilityExecutor, CapabilityRegistry, HubRunStatus, JsonPersonaStateStore,
    RuntimeStateConfig, RuntimeStateService,
)
from core.beichen_hub.capabilities.builtins import FoundationCapabilityProvider
from core.beichen_hub.contracts import LogicalWorkThreadRef, SubmissionResult, new_run_id
from core.beichen_hub.prompting import PromptManager, PromptingConfig
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION, _SidecarYichenHostBridge,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.xingshi_migration.capabilities import XingshiMigrationCapabilityProvider
from core.beichen_hub.xingshi_migration.disclosure import MigrationScopedDisclosure
from core.beichen_hub.xingshi_migration.request import build_migration_request_event

from .test_capability_executor import RecordingRecorder
from .test_xingshi_migration_tasks import _RegisteredNativeGateway, _request


class SyntheticAuthorityContract(_RegisteredNativeGateway):
    def __init__(self, kind):
        super().__init__(_request(kind))
        self.phase = "drafting"
        self.failure_code = None
        self.timeout = False
        self.authorize_requests = []
        self.operation_snapshots = 0

    def request(self, *, parent_request_id, operation, payload):
        if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
            if self.timeout:
                raise TimeoutError("synthetic contract timeout")
            if self.failure_code is not None:
                raise SidecarHostGatewayError(self.failure_code)
            self.authorize_requests.append(payload["payload"])
        result = super().request(parent_request_id=parent_request_id, operation=operation, payload=payload)
        if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
            if payload["operation"] != "xingshi.migration.authorize":
                raise AssertionError("disclosure tests must not execute effects")
            body = payload["payload"]
            if "requested_operations" in body:
                self.operation_snapshots += 1
                if self.phase not in {"registered", "drafting", "sealing", "exported", "awaiting_confirmation", "importing", "completed", "failed", "uncertain"}:
                    raise SidecarHostGatewayError("xingshi.migration.stage_changed")
                return {"allowed_operations": [name for name in result["allowed_operations"] if name == "xingshi.migration.status"
                    or self.phase == "drafting" or self.phase not in {"registered", "failed", "uncertain"}
                    and name in {"xingshi.migration.source_catalog", "xingshi.migration.read_material"}]}
            requested = body["requested_operation"]
            if requested != "xingshi.migration.status":
                read_only = requested in {"xingshi.migration.source_catalog", "xingshi.migration.read_material"}
                if self.phase in {"registered", "failed", "uncertain"} or (not read_only and self.phase != "drafting"):
                    raise SidecarHostGatewayError("xingshi.migration.stage_changed")
        return result


def make_owners(root, processor_class, *, kind="export", disclosure_enabled=True):
    native = SyntheticAuthorityContract(kind)
    bridge = _SidecarYichenHostBridge(native)
    bridge.install_connector_ingress("native-migration-ingress")
    run = SimpleNamespace(
        root_event=None, run_state=SimpleNamespace(run_id=new_run_id()),
        logical_work_thread=LogicalWorkThreadRef(), generation=1,
        is_cancelled=lambda: False, begin_effect=lambda: None,
    )

    def accept(event, bind):
        run.root_event = event
        submission = SubmissionResult(event_id=event.event_id, run_id=run.run_state.run_id,
                                      accepted=True, scheduled=True, current_status=HubRunStatus.RUNNING)
        bind(submission)
        return submission

    bridge.submit_connector_event(build_migration_request_event(native.request_value), accept)
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(root / "state")))
    state.start()
    persona = JsonPersonaStateStore(root / "persona.json")
    disclosure = MigrationScopedDisclosure(bridge) if disclosure_enabled else None
    registry = CapabilityRegistry(providers=(
        FoundationCapabilityProvider(persona, disclosure_repository=state.capability_disclosures,
                                     scoped_disclosure=disclosure),
        XingshiMigrationCapabilityProvider(bridge),
    ), persona_store=persona)
    registry.start()
    manager = PromptManager(config=PromptingConfig(), persona_store=persona, tool_navigation_provider=registry,
                            disclosure_repository=state.capability_disclosures, scoped_disclosure=disclosure)
    executor = CapabilityExecutor(registry=registry, recorder=RecordingRecorder(), repository=state.tool_executions)
    executor.start()
    runtime = SimpleNamespace(state=state, persona=persona, registry=registry, prompt_manager=manager,
                              executor=executor, native=native, bridge=bridge)
    return runtime, processor_class(runtime), run
