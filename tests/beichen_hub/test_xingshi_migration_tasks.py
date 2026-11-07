from __future__ import annotations

import threading
import time
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CapabilityPolicyOutcome,
    HubRunStatus,
    HubRuntimeConfig,
    InMemoryRunRepository,
    RunDirective,
    RunDirectiveKind,
    ToolCallItem,
    ToolExecutionStatus,
)
from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.coordinator import RunCoordinator
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    _SidecarYichenHostBridge,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.xingshi_migration.capabilities import MIGRATION_NATIVE_OPERATIONS, XingshiMigrationCapabilityProvider
from core.beichen_hub.xingshi_migration.request import (
    MigrationTaskRequest,
    build_migration_request_event,
    trusted_migration_request,
)
from core.beichen_hub.xingshi_migration.service import MigrationTaskService

from .runtime_factories import message_event
from .test_capability_executor import setup_executor


def _request(kind: str = "export") -> MigrationTaskRequest:
    now = time.time_ns() // 1_000_000
    return MigrationTaskRequest.model_validate({
        "schema_version": 1, "operation_id": "a" * 64, "request_id": "b" * 32,
        "kind": kind, "actor_id": "person-1", "workspace_id": "workspace-1",
        "captured_scope_sha256": "c" * 64,
        "created_at_unix_ms": now, "expires_at_unix_ms": now + 60_000,
        "budget": {
            "archive_bytes": 8_388_608, "material_bytes": 4_194_304,
            "materials": 64, "inventory_bytes": 65_536, "guide_bytes": 65_536,
        },
    })


class _RegisteredNativeGateway:
    def __init__(self, request: MigrationTaskRequest) -> None:
        self.request_value = request
        self.run: str | None = None
        self.event = None
        self.current = True
        self.calls: list[str] = []
        self.scope = {
            "owner_id": request.actor_id, "principal_id": "native-principal-1",
            "workspace_id": request.workspace_id,
            "desktop_session_id": f"xingshi-migration:{request.operation_id}",
            "desktop_worker_generation": 1,
        }

    def request(self, *, parent_request_id, operation, payload):
        assert parent_request_id == "native-migration-ingress"
        self.calls.append(operation)
        if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
            expected = build_migration_request_event(self.request_value)
            assert payload == {
                "event_id": expected.event_id, "source_adapter": expected.source.adapter,
                "source_instance_id": expected.source.instance_id,
                "actor_external_id": expected.actor.external_id,
                "session_id": expected.session.session_id,
            }
            return {"authority_token": "native-issued-token", "expires_in_seconds": 600, "host_scope": self.scope}
        if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
            if not self.current:
                raise SidecarHostGatewayError("xingshi.migration.scope_changed")
            assert payload["authority_token"] == "native-issued-token"
            assert payload["event_id"] == f"evt_{self.request_value.request_id}"
            if self.run is not None and self.run != payload["run_id"]:
                raise SidecarHostGatewayError("xingshi.migration.run_conflict")
            self.run = payload["run_id"]
            return {"bound": True}
        if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
            if not self.current:
                raise SidecarHostGatewayError("xingshi.migration.scope_changed")
            if payload["authority_token"] != "native-issued-token" or payload["run_id"] != self.run:
                raise SidecarHostGatewayError("xingshi.migration.run_unbound")
            if payload["payload"].get("operation_id") != self.request_value.operation_id:
                raise SidecarHostGatewayError("xingshi.migration.request_unbound")
            if payload["operation"] == "xingshi.migration.authorize":
                body = payload["payload"]
                if set(body) == {"operation_id", "requested_operations"}:
                    requested_names = body["requested_operations"]
                    if (not isinstance(requested_names, list) or not 1 <= len(requested_names) <= 8
                        or any(not isinstance(name, str) or name not in MIGRATION_NATIVE_OPERATIONS.values() for name in requested_names)
                        or len(set(requested_names)) != len(requested_names)):
                        raise SidecarHostGatewayError("xingshi.migration.request_invalid")
                    return {"allowed_operations": [name for name in requested_names if not (
                        name == "xingshi.migration.prepare_memory" and self.request_value.kind != "import"
                        or self.request_value.kind == "import" and name in {"xingshi.migration.capture_source", "xingshi.migration.write_guide", "xingshi.migration.seal_export"}
                    )]}
                if set(body) != {"operation_id", "requested_operation"}:
                    raise SidecarHostGatewayError("xingshi.migration.request_invalid")
                requested = body["requested_operation"]
                if requested not in MIGRATION_NATIVE_OPERATIONS.values():
                    raise SidecarHostGatewayError("xingshi.migration.operation_unknown")
                if (requested == "xingshi.migration.prepare_memory" and self.request_value.kind != "import"
                    or self.request_value.kind == "import" and requested in {"xingshi.migration.capture_source", "xingshi.migration.write_guide", "xingshi.migration.seal_export"}):
                    raise SidecarHostGatewayError("xingshi.migration.operation_unknown")
            return {"allowed": True} if payload["operation"] == "xingshi.migration.authorize" else {
                "operation_id": self.request_value.operation_id, "state": "drafting", "completed": False,
            }
        if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
            return {"released": True}
        raise AssertionError(operation)


class _RuntimeAdmission:
    def __init__(self, coordinator: RunCoordinator) -> None:
        self.coordinator = coordinator
        self.event = None

    def submit_event_with_acceptance(self, event, on_accepted=None):
        self.event = event
        return self.coordinator.submit(event, on_accepted=on_accepted)


def _coordinator(native: _RegisteredNativeGateway):
    repository = InMemoryRunRepository()
    processed = threading.Event()
    ordinary = threading.Event()

    class Processor:
        def process(self, context):
            if trusted_migration_request(context.root_event) is not None:
                assert str(context.run_state.run_id) == native.run
                assert CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION in native.calls
                processed.set()
            else:
                ordinary.set()
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    router = CommandRoutingProcessor(delegate=Processor(), prompt_manager=None, prompt_inspection=None)
    coordinator = RunCoordinator(
        generation=1,
        config=HubRuntimeConfig(worker_threads=1, input_queue_size=8, coordinator_interval_seconds=0.005),
        repository=repository, processor=router,
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
    )
    return coordinator, repository, processed, ordinary


def test_export_real_bridge_acceptance_binds_before_activation_and_retry_reuses_one_run() -> None:
    request = _request("export")
    native = _RegisteredNativeGateway(request)
    bridge = _SidecarYichenHostBridge(native)
    bridge.install_connector_ingress("native-migration-ingress")
    coordinator, _, processed, ordinary = _coordinator(native)
    admission = _RuntimeAdmission(coordinator)
    service = MigrationTaskService(bridge, admission)
    coordinator.start()
    try:
        result = service.submit(request.model_dump(mode="json"))
        retry = service.submit(request.model_dump(mode="json"))
        assert processed.wait(timeout=2)
        assert result["state"] == "accepted" and result["completed"] is False
        assert retry["run_id"] == result["run_id"] and retry["duplicate"] is True
        assert native.calls.count(CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION) == 1
        assert native.calls.count(CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION) == 1
        assert trusted_migration_request(admission.event) == request
        coordinator.submit(message_event("ordinary-source-write-during-export"))
        assert ordinary.wait(timeout=2)
        assert not any("pause" in value or "stop" in value or "backup" in value for value in native.calls)
    finally:
        coordinator.stop(graceful_timeout_seconds=2)


def test_automatic_import_is_retired_before_any_bridge_or_runtime_admission() -> None:
    request = _request("import")
    with pytest.raises(SidecarHostGatewayError, match="automatic_import_retired"):
        MigrationTaskService(object(), object()).submit(request.model_dump(mode="json"))
    with pytest.raises(ValueError, match="automatic_import_retired"):
        build_migration_request_event(request)


def test_failed_native_bind_cancels_only_migration_and_does_not_activate_tools() -> None:
    request = _request()
    native = _RegisteredNativeGateway(request)
    native.current = False
    bridge = _SidecarYichenHostBridge(native)
    bridge.install_connector_ingress("native-migration-ingress")
    coordinator, repository, processed, ordinary = _coordinator(native)
    admission = _RuntimeAdmission(coordinator)
    coordinator.start()
    try:
        with pytest.raises(SidecarHostGatewayError, match="scope_changed"):
            MigrationTaskService(bridge, admission).submit(request.model_dump(mode="json"))
        assert not processed.is_set()
        assert CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION in native.calls
        assert repository.find_by_deduplication_key(admission.event.deduplication_key).state.status == HubRunStatus.CANCELLED
        coordinator.submit(message_event("ordinary-after-export-failure"))
        assert ordinary.wait(timeout=2)
    finally:
        coordinator.stop(graceful_timeout_seconds=2)


def test_canonical_request_is_distinct_from_messages_and_unbound_system_metadata() -> None:
    request = _request()
    event = build_migration_request_event(request)
    assert trusted_migration_request(event) is None
    copied = message_event("copied-migration-metadata").model_copy(update={
        "source": event.source, "actor": event.actor, "session": event.session,
        "metadata": event.metadata,
    })
    assert trusted_migration_request(copied) is None
    assert CommandRoutingProcessor._is_silent_event(SimpleNamespace(trigger_event=event)) is True
    assert CommandRoutingProcessor._is_silent_event(SimpleNamespace(trigger_event=copied)) is False


def test_export_scoped_provider_real_executor_rejects_forged_context_and_old_native_scope(tmp_path) -> None:
    request = _request("export")
    native = _RegisteredNativeGateway(request)
    bridge = _SidecarYichenHostBridge(native)
    bridge.install_connector_ingress("native-migration-ingress")
    coordinator, _, processed, _ = _coordinator(native)
    admission = _RuntimeAdmission(coordinator)
    coordinator.start()
    registry = executor = None
    try:
        submitted = MigrationTaskService(bridge, admission).submit(request.model_dump(mode="json"))
        assert processed.wait(timeout=2)
        provider = XingshiMigrationCapabilityProvider(bridge)
        registry, executor, _, _, base = setup_executor(tmp_path, provider.load())
        event = admission.event
        mode = base.work_mode
        catalog = registry.snapshot(mode, event.execution.control_mode)
        context = replace(base,
            run_id=submitted["run_id"], event_id=event.event_id,
            source=event.source, actor=event.actor, session=event.session,
            root_event=event, control_mode=event.execution.control_mode, catalog_snapshot=catalog,
        )
        result = executor.execute_ordered([ToolCallItem(tool_name="xingshi_migration_status", arguments={})],
            catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.output["completed"] is False
        assert not any(value.definition.llm_name == "xingshi_migration_prepare_memory" for value in provider.load())
        forged = replace(context, root_event=message_event("forged-migration-run"))
        status = next(value for value in provider.load() if value.definition.llm_name == "xingshi_migration_status")
        assert status.guard.evaluate(None, status.definition, forged).outcome == CapabilityPolicyOutcome.DENY
        wrong_run = replace(context, run_id="run_" + "9" * 32)
        assert status.guard.evaluate(None, status.definition, wrong_run).outcome == CapabilityPolicyOutcome.DENY
        native.current = False
        assert status.guard.evaluate(None, status.definition, context).outcome == CapabilityPolicyOutcome.DENY
        assert all(value.definition.side_effect.value == "write" for value in provider.load()
                   if value.definition.llm_name in {"xingshi_migration_guide", "xingshi_migration_seal"})
    finally:
        if executor is not None:
            executor.stop()
        if registry is not None:
            registry.stop()
        coordinator.stop(graceful_timeout_seconds=2)
