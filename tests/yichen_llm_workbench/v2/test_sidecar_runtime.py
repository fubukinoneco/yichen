from __future__ import annotations

import hashlib
import io
import json
from dataclasses import dataclass
from pathlib import Path
import shutil
import threading
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import (
    SIDECAR_PROTOCOL_VERSION,
    SidecarHostGateway,
    SidecarProtocolServer,
    SidecarRequest,
)
from core.yichen_llm_workbench.ocr import (
    OCR_CATALOG_OPERATION,
    OCR_TASK_STATUS_OPERATION,
)
from core.yichen_llm_workbench.v2.production_host import ProductionHostPhase
from core.yichen_llm_workbench.v2.remote_component_task_scope import REMOTE_COMPONENT_TASK_PORT_REF
from core.yichen_llm_workbench.v2.config import atomic_write_json
from core.yichen_llm_workbench.v2.provider_management import (
    ProviderCatalogAuthority,
    ProviderCatalogUnavailable,
)
from core.yichen_llm_workbench.v2.contracts import (
    TaskLifecycleState,
    TaskLookupDisposition,
    TerminalDisposition,
)
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from core.yichen_llm_workbench.v2.lifecycle import LifecycleConflictError
from core.yichen_llm_workbench.v2.sidecar_runtime import (
    SIDECAR_BEICHEN_TASK_PORT_NAME,
    SIDECAR_BEICHEN_TASK_PORT_REF,
    SIDECAR_COMPONENT_TASK_PORT_NAME,
    SIDECAR_COMPONENT_TASK_PORT_REF,
    SIDECAR_CONTROL_PORT_NAME,
    SIDECAR_OBSERVATION_CONTROL_PORT_NAME,
    SIDECAR_RUNTIME_PROTOCOL,
    SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_NAME,
    SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF,
    SIDECAR_TASK_PORT_NAME,
    SIDECAR_TASK_PORT_REF,
    _SIDECAR_OPERATION_ALIASES,
    WorkbenchV2SidecarRuntime,
)
from core.yichen_llm_workbench.v2.request_failure_diagnostics import (
    REQUEST_FAILURES_OPERATION,
    REQUEST_FAILURES_RESULT_OPERATION,
    REQUEST_FAILURE_DIAGNOSTIC_TTL_MS,
    RecentRequestFailureDiagnostics,
)
from core.yichen_llm_workbench.v2.standard_task_port import (
    parse_standard_task_request,
)
from core.yichen_llm_workbench.v2.standard_control_port import (
    parse_standard_control_request,
)
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    CONTROL_DIAGNOSTICS_AUTHORITY,
    CONTROL_TASK_OBSERVATION_READ_AUTHORITY,
    ControlTaskScope,
    StandardTaskDisplaySnapshot,
    StandardTaskGetResponse,
    StandardTaskSummary,
    StandardTaskTerminalReportAckResponse,
    StandardPortError,
    TerminalReportAckDisposition,
)


@dataclass
class _Response:
    payload: dict[str, object]

    def model_dump(self, *, mode: str) -> dict[str, object]:
        assert mode == "json"
        return dict(self.payload)


class _Port:
    def __init__(
        self,
        calls: list[dict[str, object]],
        *,
        validate_task: bool = False,
        validate_control: bool = False,
    ):
        self._calls = calls
        self._validate_task = validate_task
        self._validate_control = validate_control

    def call(self, payload):
        copied = dict(payload)
        if self._validate_task:
            parse_standard_task_request(copied)
        if self._validate_control:
            parse_standard_control_request(copied)
        self._calls.append(copied)
        return _Response(
            {
                "schema_version": "2.0",
                "operation": f"{copied['operation']}.result",
            }
        )


class _Published:
    def __init__(self, task, control):
        self._task = task
        self._control = control

    def task_port(self, name: str):
        assert name == SIDECAR_TASK_PORT_NAME
        return self._task

    def control_port(self, name: str):
        assert name in {
            SIDECAR_CONTROL_PORT_NAME,
            SIDECAR_OBSERVATION_CONTROL_PORT_NAME,
        }
        return self._control


class _Host:
    def __init__(self, task, control):
        self.phase = ProductionHostPhase.PREPARED
        self.terminal_zero_active = False
        self._published = _Published(task, control)
        self._task = task
        self.trusted_task_calls = []
        self.managed_input_resolver = None
        self.released_managed_inputs = []
        self.release_probes = []
        self.ocr_registry = object()
        self.ocr_snapshot_pins = {("pp-ocrv5-mobile-cpu", "a" * 64)}
        self.live_task_count = 0
        self.rebuild_preflight_error = None
        self.provider_catalog_identity: tuple[int, str] | None = None
        self.managed_catalog_identity: tuple[int, str] | None = None
        self.tool_catalog = None

    def resolve_ocr_chat_route(self, payload):
        del payload
        return {}

    def execute_ocr_chat_forward(self, payload, cancellation):
        del payload, cancellation
        return {}

    def complete_ocr_chat_forward(self, task_id):
        del task_id

    def bind_managed_input_resolver(self, resolver):
        assert self.phase is ProductionHostPhase.PREPARED
        self.managed_input_resolver = resolver

    def release_managed_inputs(self, execution_id):
        assert self.phase is ProductionHostPhase.RUNNING
        self.released_managed_inputs.append(execution_id)

    def record_task_release_probe(self, execution_id, **probe):
        self.release_probes.append((execution_id, probe))

    def start(self):
        self.phase = ProductionHostPhase.RUNNING
        return self._published

    def reconfiguration_live_task_count(self):
        assert self.phase is ProductionHostPhase.RUNNING
        return self.live_task_count

    def preflight_persisted_rebuild(self):
        assert self.phase is ProductionHostPhase.RUNNING
        if self.rebuild_preflight_error is not None:
            raise self.rebuild_preflight_error
        return 1

    def runtime_provider_catalog_identity(self):
        assert self.phase is ProductionHostPhase.RUNNING
        if self.provider_catalog_identity is None:
            raise RuntimeError("provider identity is not configured")
        return self.provider_catalog_identity

    def publish_provider_catalog(self, snapshot):
        assert self.phase is ProductionHostPhase.RUNNING
        self.provider_catalog_identity = (snapshot.catalog_revision, snapshot.catalog_sha256)

    def runtime_publication_identity(self):
        assert self.phase is ProductionHostPhase.RUNNING
        assert self.managed_catalog_identity is not None
        return (*self.managed_catalog_identity, self.tool_catalog.registry_sha256)

    def runtime_tool_catalog_snapshot(self):
        assert self.phase is ProductionHostPhase.RUNNING
        assert self.tool_catalog is not None
        return self.tool_catalog

    def dispatch_trusted_host_task(self, *, caller, payload):
        self.trusted_task_calls.append((caller, dict(payload)))
        return self._task.call(payload)

    def stop(self):
        self.phase = ProductionHostPhase.STOPPED

    def retire(self):
        assert self.phase is ProductionHostPhase.STOPPED
        self.phase = ProductionHostPhase.RETIRED
        self.terminal_zero_active = True


class _Responder:
    def __init__(self) -> None:
        self.completed: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> None:
        assert self.completed is None and self.failure is None
        self.completed = payload

    def fail(
        self,
        code: str,
        *,
        retryable: bool = False,
        retry_after_ms: int | None = None,
    ) -> None:
        assert retry_after_ms is None
        assert self.completed is None and self.failure is None
        self.failure = (code, retryable)


class _BrowserReleaseProbe:
    def __init__(self) -> None:
        self.refs: list[str] = []

    def release_public_execution(self, execution_ref: str) -> bool:
        self.refs.append(execution_ref)
        return True


def test_terminal_ack_probes_managed_input_release_after_ack(tmp_path: Path) -> None:
    runtime, host, _task_calls, _control_calls, _assembly = _runtime(tmp_path)
    report_ref = "terminal-report:" + "a" * 64
    response = StandardTaskTerminalReportAckResponse(
        caller_idempotency_key="ack-managed-inputs",
        report_ref=report_ref,
        disposition=TerminalReportAckDisposition.ACCEPTED,
        acknowledged=True,
        acknowledged_at_unix_ms=1,
        error=None,
    )

    class _AckPort:
        def call(self, _payload):
            return response

    released_reports: list[str] = []
    runtime._managed_input_resolver = SimpleNamespace(
        execution_for_report=lambda observed: (
            "execution-managed" if observed == report_ref else None
        ),
        released_report=released_reports.append,
    )
    host._task = _AckPort()
    host.phase = ProductionHostPhase.RUNNING

    observed = runtime._dispatch_task_with_managed_inputs(
        host,
        object(),
        {"operation": "llm.task.terminal-report.ack"},
    )

    assert observed is response
    assert host.released_managed_inputs == ["execution-managed"]
    assert released_reports == [report_ref]
    assert host.release_probes == [
        (
            "execution-managed",
            {
                "resource": "managed-inputs",
                "phase": "after-terminal-report-ack",
                "outcome": "started",
            },
        ),
        (
            "execution-managed",
            {
                "resource": "managed-inputs",
                "phase": "after-terminal-report-ack",
                "outcome": "released",
            },
        ),
    ]

    response = StandardTaskTerminalReportAckResponse(
        caller_idempotency_key="ack-managed-inputs-rejected",
        report_ref=report_ref,
        disposition=TerminalReportAckDisposition.ACCEPTED,
        acknowledged=False,
        acknowledged_at_unix_ms=None,
        error=StandardPortError(
            code="terminal_report_ack_conflict",
            message="The acknowledgement was not accepted.",
            retryable=False,
        ),
    )
    runtime._dispatch_task_with_managed_inputs(
        host,
        object(),
        {"operation": "llm.task.terminal-report.ack"},
    )
    assert host.released_managed_inputs == ["execution-managed"]
    assert len(host.release_probes) == 2


class _OcrTasks:
    def __init__(self, _state_root, registry, **kwargs):
        self.registry = registry
        self.kwargs = kwargs
        self.started = False
        self.stopped = False
        self.calls: list[tuple[str, dict[str, object]]] = []
        self.active_tasks = 0

    def start(self):
        self.started = True

    def stop(self):
        self.stopped = True

    def health(self):
        return {
            "status": "healthy" if self.started and not self.stopped else "stopped",
            "active_tasks": self.active_tasks,
        }

    def _call(self, name, payload=None):
        copied = dict(payload or {})
        self.calls.append((name, copied))
        return {"operation": name, "ok": True}

    def catalog(self, payload=None): return self._call("catalog", payload)
    def start_task(self, payload): return self._call("start", payload)
    def status(self, payload): return self._call("status", payload)
    def list_recent(self, payload=None): return self._call("list", payload)
    def cancel(self, payload): return self._call("cancel", payload)
    def result(self, payload): return self._call("result", payload)
    def update_policy(self, payload): return self._call("policy", payload)
    def settings_snapshot(self): return self._call("settings")
    def update_settings(self, payload): return self._call("settings.update", payload)


def _request(operation: str, payload: dict[str, object]) -> SidecarRequest:
    return SidecarRequest(
        request_id="sidecar-runtime-test",
        operation=operation,
        trace={"trace_id": "1" * 32, "span_id": "2" * 16},
        payload=payload,
        max_output_bytes=1_048_576,
    )


def _runtime(
    tmp_path: Path,
    *,
    validate_task: bool = False,
    validate_control: bool = False,
    configured: bool = True,
):
    task_calls: list[dict[str, object]] = []
    control_calls: list[dict[str, object]] = []
    host = _Host(
        _Port(task_calls, validate_task=validate_task),
        _Port(control_calls, validate_control=validate_control),
    )
    assembly: dict[str, object] = {}
    ocr_managers: list[_OcrTasks] = []

    def factory(**kwargs):
        assembly.update(kwargs)
        catalog = kwargs["expected_managed_catalog_snapshot"]
        bundle = kwargs["managed_non_web_tools"]
        host.managed_catalog_identity = (
            catalog.catalog_revision,
            catalog.catalog_sha256,
        )
        host.tool_catalog = SimpleNamespace(
            descriptors=bundle.descriptors,
            registry_sha256="f" * 64,
        )
        return host

    def ocr_factory(*args, **kwargs):
        manager = _OcrTasks(*args, **kwargs)
        ocr_managers.append(manager)
        return manager

    resource_root = tmp_path / "resources"
    shutil.copytree(
        Path(__file__).resolve().parents[3] / "core" / "yichen_llm_workbench" / "config",
        resource_root / "core" / "yichen_llm_workbench" / "config",
    )
    shutil.copytree(
        Path(__file__).resolve().parents[3] / "tool_packages" / "browser.service",
        resource_root / "tool_packages" / "browser.service",
    )
    shutil.copytree(
        Path(__file__).resolve().parents[3] / "tool_packages" / "beichen.target",
        resource_root / "tool_packages" / "beichen.target",
    )
    shutil.copytree(
        (
            Path(__file__).resolve().parents[3]
            / "tool_packages"
            / "resource_index.structure"
        ),
        resource_root / "tool_packages" / "resource_index.structure",
    )
    runtime = WorkbenchV2SidecarRuntime(
        WorkbenchRoots(
            data_root=tmp_path / "data",
            resource_root=resource_root,
        ),
        session_token="s" * 64,
        host_gateway=SidecarHostGateway(),
        _host_factory=factory,
        _ocr_task_manager_factory=ocr_factory,
    )
    runtime._web_management_authority.bootstrap_from_legacy(
        channels_payload=json.loads((resource_root / "core" / "yichen_llm_workbench"
            / "config" / "channels.json").read_text(encoding="utf-8")),
        search_payload={
            "schema_version": "1.0",
            "backend": "local_no_api",
            "api_key": "",
            "default_limit": 8,
            "default_region": "cn-zh",
            "default_safesearch": "moderate",
            "default_time_range": None,
            "request_timeout_seconds": 15,
        },
    )
    if configured:
        from core.yichen_llm_workbench.v2.config import WorkbenchV2Settings
        from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
        _seed_provider_catalog(runtime)
        WorkbenchV2SettingsStore(runtime._roots.data_root / "v2_control").initialize(
            WorkbenchV2Settings(default_main_model_ref="model:local.local_chat"))
    assembly["ocr_managers"] = ocr_managers
    return runtime, host, task_calls, control_calls, assembly


def _call(runtime: WorkbenchV2SidecarRuntime, operation: str, payload):
    responder = _Responder()
    runtime.handle(_request(operation, payload), responder, None)
    return responder


def _seed_provider_catalog(runtime: WorkbenchV2SidecarRuntime) -> None:
    control_root = runtime._roots.data_root / "v2_control"
    atomic_write_json(
        control_root / "channels.json",
        {
            "schema_version": "2.0",
            "channels": [
                {
                    "channel_id": "yichen_local",
                    "provider_id": "yichen_local",
                    "adapter": "llama_cpp",
                    "channel_role": "chat",
                    "system_managed": True,
                    "enabled": True,
                    "native_web_search_enabled": False,
                    "base_url": "local://llama.cpp",
                    "auth_kind": "none",
                    "max_concurrent": 1,
                    "headers": {},
                    "models": [
                        {
                            "model_id": "local_chat",
                            "provider_model": "local-chat",
                            "operations": ["chat"],
                            "capabilities": ["local", "structured_output"],
                            "default_parameters": {},
                        }
                    ],
                    "options": {"context_size": 16384, "threads": 1},
                    "credential_present": False,
                    "credential_generation": 0,
                }
            ],
        },
    )
    assert ProviderCatalogAuthority(control_root).initialize().catalog_revision == 1


def _put_provider_payload(*, key: str = "put-provider-1") -> dict[str, object]:
    return {
        "schema_version": "2.0",
        "operation": "llm.management.providers.apply",
        "caller_idempotency_key": key,
        "expected_revision": 1,
        "mutation": {
            "mutation_kind": "put_channel",
            "channel": {
                "channel_id": "backup_chat",
                "provider_id": "backup",
                "adapter": "ollama",
                "channel_role": "chat",
                "system_managed": False,
                "enabled": True,
                "native_web_search_enabled": False,
                "base_url": "http://localhost:11434/api",
                "auth_kind": "none",
                "max_concurrent": 1,
                "headers": {},
                "models": [
                    {
                        "model_id": "backup_model",
                        "provider_model": "backup-model",
                        "operations": ["chat"],
                        "capabilities": ["structured_output", "tool_calling"],
                        "default_parameters": {},
                    }
                ],
                "options": {"api_variant": "native"},
            },
        },
    }


def test_provider_management_snapshot_exposes_only_secret_free_desired_state(
    tmp_path: Path,
) -> None:
    runtime, _host, _task_calls, _control_calls, _assembly = _runtime(tmp_path)
    _seed_provider_catalog(runtime)

    response = _call(
        runtime,
        "llm.management.providers.snapshot",
        {
            "schema_version": "2.0",
            "operation": "llm.management.providers.snapshot",
        },
    )

    assert response.failure is None
    assert response.completed is not None
    assert response.completed["catalog_revision"] == 1
    assert "credential_value" not in json.dumps(response.completed)
    assert response.completed["channels"][0]["routable"] is True
    assert response.completed["channels"][0]["channel"]["enabled"] is True


def test_provider_connection_test_stays_out_of_task_and_control_information_flows(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2 import provider_connection_test
    runtime, _host, task_calls, control_calls, _assembly = _runtime(tmp_path)
    calls = []
    monkeypatch.setattr(provider_connection_test, "prepare_provider_connection_test",
        lambda authority, channel, model: ("chat", lambda: calls.append((channel, model))))
    task_before, control_before = list(task_calls), list(control_calls)
    response = _call(runtime, "llm.management.providers.test", {
        "schema_version": "2.0", "operation": "llm.management.providers.test",
        "channel_id": "saved", "model_id": "model",
    })
    assert response.failure is None
    assert response.completed["status"] == "success"
    assert calls == [("saved", "model")]
    assert task_calls == task_before and control_calls == control_before
    rejected = _call(runtime, "llm.management.providers.test", {
        "schema_version": "2.0", "operation": "llm.management.providers.test",
        "channel_id": "saved", "model_id": "model", "credential_value": "injected-secret",
    })
    assert rejected.completed["code"] == "request_invalid"
    assert calls == [("saved", "model")]
    assert "injected-secret" not in json.dumps(rejected.completed)


def test_provider_management_projects_durable_authority_unavailability(
    tmp_path: Path,
) -> None:
    runtime, _host, _task_calls, _control_calls, _assembly = _runtime(tmp_path)

    class _UnavailableCatalog:
        def snapshot(self):
            raise ProviderCatalogUnavailable("test durable authority unavailable")

    runtime._provider_catalog_authority = _UnavailableCatalog()
    response = _call(
        runtime,
        "llm.management.providers.snapshot",
        {
            "schema_version": "2.0",
            "operation": "llm.management.providers.snapshot",
        },
    )

    assert response.failure == ("llm.workbench.providers.unavailable", True)


def test_provider_management_publishes_during_v2_and_ocr_activity(
    tmp_path: Path,
) -> None:
    runtime, host, _task_calls, _control_calls, assembly = _runtime(tmp_path)
    _seed_provider_catalog(runtime)
    runtime.start()
    host.live_task_count = 1

    active = _call(
        runtime,
        "llm.management.providers.apply",
        _put_provider_payload(),
    )

    assert active.failure is None
    assert host.phase is ProductionHostPhase.RUNNING
    assert ProviderCatalogAuthority(
        runtime._roots.data_root / "v2_control"
    ).snapshot().catalog_revision == 2

    host.live_task_count = 0
    assembly["ocr_managers"][0].active_tasks = 1
    ocr_active = _call(
        runtime,
        "llm.management.providers.apply",
        _put_provider_payload(),
    )

    assert ocr_active.failure is None
    assert ocr_active.completed["catalog"]["disposition"] == "replayed"
    assert host.phase is ProductionHostPhase.RUNNING
    runtime.stop()


def test_provider_management_does_not_depend_on_ocr_health(
    tmp_path: Path,
) -> None:
    runtime, host, _task_calls, _control_calls, assembly = _runtime(tmp_path)
    _seed_provider_catalog(runtime)
    runtime.start()
    assembly["ocr_managers"][0].stopped = True

    response = _call(
        runtime,
        "llm.management.providers.apply",
        _put_provider_payload(),
    )

    assert response.failure is None
    assert host.phase is ProductionHostPhase.RUNNING
    assert ProviderCatalogAuthority(
        runtime._roots.data_root / "v2_control"
    ).snapshot().catalog_revision == 2
    runtime.stop()


def test_provider_management_publishes_exact_catalog_without_rebuilding(
    tmp_path: Path,
) -> None:
    runtime, initial_host, task_calls, control_calls, assembly = _runtime(tmp_path)
    _seed_provider_catalog(runtime)
    runtime.start()
    replacements: list[_Host] = []

    def replacement_factory(**kwargs):
        replacement = _Host(_Port(task_calls), _Port(control_calls))
        snapshot = ProviderCatalogAuthority(
            runtime._roots.data_root / "v2_control"
        ).snapshot()
        replacement.provider_catalog_identity = (
            snapshot.catalog_revision,
            snapshot.catalog_sha256,
        )
        managed = kwargs["expected_managed_catalog_snapshot"]
        replacement.managed_catalog_identity = (
            managed.catalog_revision,
            managed.catalog_sha256,
        )
        replacement.tool_catalog = SimpleNamespace(
            descriptors=kwargs["managed_non_web_tools"].descriptors,
            registry_sha256="f" * 64,
        )
        replacements.append(replacement)
        return replacement

    runtime._host_factory = replacement_factory
    response = _call(
        runtime,
        "llm.management.providers.apply",
        _put_provider_payload(),
    )

    assert response.failure is None
    assert response.completed is not None
    assert response.completed["catalog"]["disposition"] == "applied"
    assert response.completed["catalog"]["snapshot"]["catalog_revision"] == 2
    assert response.completed["runtime"] == {
        "state": "applied",
        "catalog_revision": 2,
        "catalog_sha256": response.completed["catalog"]["snapshot"]["catalog_sha256"],
    }
    assert initial_host.phase is ProductionHostPhase.RUNNING
    assert replacements == []
    assert runtime._host is initial_host
    assert len(assembly["ocr_managers"]) == 1
    runtime.stop()


@pytest.mark.parametrize(
    ("operation", "payload"),
    (
        (
            "llm.control.apply",
            {
                "schema_version": "2.0",
                "operation": "llm.control.apply",
                "caller_idempotency_key": "settings-under-fence",
                "expected_settings_revision": 1,
                "patch": {"compression_target_tokens": 128_000},
            },
        ),
        (
            "llm.control.managed-catalog.reconfigure",
            {
                "schema_version": "2.0",
                "operation": "llm.control.managed-catalog.reconfigure",
                "caller_idempotency_key": "catalog-under-fence",
                "expected_catalog_revision": 1,
                "mutation": {
                    "mutation_kind": "set_desired_enabled",
                    "entry_ref": "tool:browser-service",
                    "desired_enabled": True,
                },
            },
        ),
    ),
)
def test_configuration_writes_share_provider_reconfiguration_fence(
    tmp_path: Path,
    operation: str,
    payload: dict[str, object],
) -> None:
    runtime, _host, _task_calls, control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    entered = threading.Event()
    completed = threading.Event()
    responses: list[_Responder] = []

    def invoke() -> None:
        entered.set()
        try:
            responses.append(_call(runtime, operation, payload))
        finally:
            completed.set()

    worker = threading.Thread(target=invoke)
    with runtime._task_admission_lock:
        worker.start()
        assert entered.wait(timeout=1)
        assert not completed.wait(timeout=0.2)
        assert control_calls == []
    worker.join(timeout=1)

    assert not worker.is_alive()
    assert len(responses) == 1
    assert responses[0].failure is None
    assert control_calls == [payload]
    runtime.stop()


def test_desktop_settings_reads_use_running_catalog_and_web_authorities(
    tmp_path: Path,
) -> None:
    runtime, _host, _task_calls, _control_calls, _assembly = _runtime(tmp_path)
    runtime.start()

    catalog = _call(
        runtime,
        "llm.management.catalog.snapshot",
        {
            "schema_version": "2.0",
            "operation": "llm.management.catalog.snapshot",
        },
    )
    web = _call(
        runtime,
        "llm.management.web.snapshot",
        {
            "schema_version": "1.0",
            "operation": "llm.management.web.snapshot",
        },
    )

    assert catalog.failure is None
    assert catalog.completed is not None
    assert catalog.completed["catalog"]["catalog_revision"] >= 1
    assert (
        catalog.completed["effective_runtime"]["catalog_revision"]
        == catalog.completed["catalog"]["catalog_revision"]
    )
    assert catalog.completed["descriptors"]
    assert web.failure is None
    assert web.completed is not None
    assert web.completed["revision"] == 1
    assert web.completed["backend"] == "local_no_api"
    assert web.completed["credential_present"] is False
    runtime.stop()


def test_web_policy_apply_rebuilds_the_zero_active_runtime(tmp_path: Path) -> None:
    runtime, initial_host, task_calls, control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    replacement_hosts: list[_Host] = []

    def replacement_factory(**kwargs):
        replacement = _Host(_Port(task_calls), _Port(control_calls))
        catalog = kwargs["expected_managed_catalog_snapshot"]
        bundle = kwargs["managed_non_web_tools"]
        replacement.managed_catalog_identity = (
            catalog.catalog_revision,
            catalog.catalog_sha256,
        )
        replacement.tool_catalog = SimpleNamespace(
            descriptors=bundle.descriptors,
            registry_sha256="f" * 64,
        )
        replacement_hosts.append(replacement)
        return replacement

    runtime._host_factory = replacement_factory
    response = _call(
        runtime,
        "llm.management.web.apply",
        {
            "schema_version": "1.0",
            "operation": "llm.management.web.apply",
            "expected_revision": 1,
            "mutation": {
                "mutation_kind": "replace_policy",
                "backend": "local_no_api",
                "default_limit": 9,
                "default_region": "cn-zh",
                "default_safesearch": "moderate",
                "default_time_range": None,
                "request_timeout_seconds": 15,
            },
        },
    )

    assert response.failure is None
    assert response.completed is not None
    assert response.completed["disposition"] == "applied"
    assert response.completed["snapshot"]["revision"] == 2
    assert response.completed["snapshot"]["default_limit"] == 9
    assert response.completed["effect_boundary"] == "zero-active-rebuild"
    assert initial_host.phase is ProductionHostPhase.RETIRED
    assert replacement_hosts[-1].phase is ProductionHostPhase.RUNNING
    runtime.stop()


def test_web_policy_apply_keeps_running_host_when_rebuild_preflight_fails(
    tmp_path: Path,
) -> None:
    runtime, initial_host, _task_calls, _control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    initial_host.rebuild_preflight_error = RuntimeError("persisted settings invalid")
    initial_web = runtime._web_management_authority.freeze_snapshot()
    replacement_calls = 0

    def replacement_factory(**_kwargs):
        nonlocal replacement_calls
        replacement_calls += 1
        raise AssertionError("failed preflight must not construct a replacement host")

    runtime._host_factory = replacement_factory
    response = _call(
        runtime,
        "llm.management.web.apply",
        {
            "schema_version": "1.0",
            "operation": "llm.management.web.apply",
            "expected_revision": initial_web.revision,
            "mutation": {
                "mutation_kind": "replace_policy",
                "backend": "local_no_api",
                "default_limit": 9,
                "default_region": "cn-zh",
                "default_safesearch": "strict",
                "default_time_range": None,
                "request_timeout_seconds": 15,
            },
        },
    )

    assert response.completed is None
    assert response.failure == ("llm.workbench.web.rebuild_failed", True)
    assert replacement_calls == 0
    assert initial_host.phase is ProductionHostPhase.RUNNING
    assert runtime._web_management_authority.freeze_snapshot() == initial_web
    runtime.stop()


def test_read_control_remains_available_while_provider_fence_is_held(
    tmp_path: Path,
) -> None:
    runtime, _host, _task_calls, control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    completed = threading.Event()
    responses: list[_Responder] = []
    payload = {"schema_version": "2.0", "operation": "llm.control.snapshot"}

    def invoke() -> None:
        try:
            responses.append(_call(runtime, "llm.control.snapshot", payload))
        finally:
            completed.set()

    worker = threading.Thread(target=invoke)
    with runtime._task_admission_lock:
        worker.start()
        assert completed.wait(timeout=1)
    worker.join(timeout=1)

    assert not worker.is_alive()
    assert len(responses) == 1
    assert responses[0].failure is None
    assert control_calls == [payload]
    runtime.stop()


@pytest.mark.parametrize(
    ("alias", "canonical"),
    sorted(_SIDECAR_OPERATION_ALIASES.items()),
)
def test_sidecar_normalizes_only_registered_terminal_report_aliases(
    tmp_path: Path,
    alias: str,
    canonical: str,
) -> None:
    runtime, _host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    task_payload: dict[str, object] = {
        "schema_version": "2.0",
        "operation": "llm.task.terminal-report.pull"
        if canonical.endswith(".pull")
        else "llm.task.terminal-report.ack",
    }
    if canonical.endswith(".pull"):
        task_payload.update({"limit": 1})
    else:
        task_payload.update(
            {
                "caller_idempotency_key": "alias-ack-1",
                "report_ref": "terminal-report:" + "a" * 64,
                "disposition": "accepted",
            }
        )
    request_payload: dict[str, object] = task_payload
    if alias.startswith("component."):
        request_payload = {
            "caller_scope": {
                "person_id": "person-1",
                "component_id": "yichen.notes",
                "instance_id": "instance-a",
            },
            "task": task_payload,
        }
    elif alias.startswith("beichen."):
        request_payload = {
            "caller_scope": {
                "person_id": "person-1",
                "workspace_id": "personal",
                "instance_id": "beichen-primary",
            },
            "task": task_payload,
        }
    elif alias.startswith("resource."):
        request_payload = {
            "caller_scope": {
                "person_id": "person-1",
                "workspace_id": "personal",
                "instance_id": "resource-primary",
            },
            "task": task_payload,
        }
    elif alias.startswith("module."):
        from tests.yichen_llm_workbench.v2.test_module_task_authorization import register
        request_payload = {
            "caller_scope": register(runtime._module_origin_authority),
            "task": task_payload,
        }

    response = _call(runtime, alias, request_payload)

    assert response.failure is None
    assert task_calls[-1] == task_payload
    runtime.stop()


def test_sidecar_rejects_unknown_terminal_report_alias_without_dispatch(
    tmp_path: Path,
) -> None:
    runtime, host, task_calls, _control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    unknown = "component.llm_workbench.task.terminal_report.preview"

    response = _call(runtime, unknown, {"operation": unknown})

    assert response.completed is None
    assert response.failure == ("sidecar.operation_unsupported", False)
    assert host.trusted_task_calls == []
    assert task_calls == []
    runtime.stop()


def test_stdio_parser_and_runtime_dispatch_registered_alias_without_rewriting_payload(
    tmp_path: Path,
) -> None:
    runtime, _host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    token = "a" * 64
    payload = {
        "schema_version": "2.0",
        "operation": "llm.task.terminal-report.pull",
        "limit": 1,
    }
    frames = [
        {
            "type": "hello",
            "protocol_version": SIDECAR_PROTOCOL_VERSION,
            "session_token": token,
        },
        {
            "type": "request",
            "protocol_version": SIDECAR_PROTOCOL_VERSION,
            "request_id": "stdio-terminal-report-1",
            "operation": "llm.task.terminal_report.pull",
            "trace": {"trace_id": "1" * 32, "span_id": "2" * 16},
            "payload": payload,
            "max_output_bytes": 4096,
        },
        {"type": "shutdown", "protocol_version": SIDECAR_PROTOCOL_VERSION},
    ]
    input_stream = io.BytesIO(
        b"".join(
            json.dumps(frame, separators=(",", ":")).encode() + b"\n"
            for frame in frames
        )
    )
    output = io.BytesIO()

    def handler(request, responder, cancelled) -> None:
        runtime.handle(request, responder, cancelled)

    assert (
        SidecarProtocolServer(handler).serve(input_stream, output, token)
        == "shutdown"
    )
    result_frames = [json.loads(line) for line in output.getvalue().splitlines()]

    assert result_frames[0]["type"] == "hello_accepted"
    assert result_frames[1]["type"] == "result"
    assert result_frames[1]["payload"]["operation"] == (
        "llm.task.terminal-report.pull.result"
    )
    assert task_calls == [payload]
    runtime.stop()


def test_sidecar_registers_fixed_session_grants_and_reports_v2_health(
    tmp_path: Path,
) -> None:
    runtime, host, _task_calls, _control_calls, assembly = _runtime(tmp_path)
    runtime.start()
    assert host.managed_input_resolver is not None

    task_grant = assembly["task_callers"][SIDECAR_TASK_PORT_NAME]
    component_grant = assembly["task_callers"][SIDECAR_COMPONENT_TASK_PORT_NAME]
    beichen_grant = assembly["task_callers"][SIDECAR_BEICHEN_TASK_PORT_NAME]
    resource_grant = assembly["task_callers"][
        SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_NAME
    ]
    control_grant = assembly["control_callers"][SIDECAR_CONTROL_PORT_NAME]
    observer_grant = assembly["control_callers"][
        SIDECAR_OBSERVATION_CONTROL_PORT_NAME
    ]
    assert task_grant.allowed_task_port_refs == (SIDECAR_TASK_PORT_REF,)
    assert component_grant.allowed_task_port_refs == (
        SIDECAR_COMPONENT_TASK_PORT_REF,
    )
    assert beichen_grant.allowed_task_port_refs == (SIDECAR_BEICHEN_TASK_PORT_REF,)
    assert resource_grant.allowed_task_port_refs == (
        SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF,
    )
    assert task_grant.origin.owner == control_grant.owner
    assert task_grant.origin.authentication_context_ref == (
        control_grant.authentication_context_ref
    )
    assert observer_grant.authentication_context_ref == (
        control_grant.authentication_context_ref
    )
    assert observer_grant.task_scope is ControlTaskScope.WORKBENCH_MANAGEMENT
    assert observer_grant.authority_refs == (
        CONTROL_DIAGNOSTICS_AUTHORITY,
        CONTROL_TASK_OBSERVATION_READ_AUTHORITY,
    )
    assert CONTROL_TASK_OBSERVATION_READ_AUTHORITY not in control_grant.authority_refs
    managed_bundle = assembly["managed_non_web_tools"]
    assert len(managed_bundle.descriptors) == 21
    browser_refs = tuple(
        item.descriptor_ref
        for item in managed_bundle.descriptors
        if item.origin.package_id == "browser.service"
    )
    target_refs = tuple(
        item.descriptor_ref
        for item in managed_bundle.descriptors
        if item.origin.package_id == "beichen.target"
    )
    assert len(browser_refs) == 16
    assert len(target_refs) == 2
    structure_refs = tuple(
        item.descriptor_ref
        for item in managed_bundle.descriptors
        if item.origin.package_id == "resource_index.structure"
    )
    assert len(structure_refs) == 3
    from core.yichen_llm_workbench.v2.tools.bundled_tool_labels import BUNDLED_TOOL_LABELS

    localized = [item for item in managed_bundle.descriptors
                 if item.origin.package_id in {"browser.service", "resource_index.structure"}]
    assert len(localized) == len(BUNDLED_TOOL_LABELS) == 19
    for item in localized:
        assert (item.display_name, item.description) == BUNDLED_TOOL_LABELS[
            (item.origin.package_id, item.origin.package_handler_ref)
        ]
        assert item.descriptor_version == 1
        assert item.origin.package_digest is not None
        assert item.origin.package_version is not None
    beichen_task_refs = tuple(sorted({*browser_refs, *target_refs}))
    assert assembly["task_port_non_web_tool_refs"] == {
        SIDECAR_TASK_PORT_REF: browser_refs,
        SIDECAR_COMPONENT_TASK_PORT_REF: (),
        REMOTE_COMPONENT_TASK_PORT_REF: (),
        SIDECAR_BEICHEN_TASK_PORT_REF: beichen_task_refs,
        SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF: structure_refs,
    }
    for descriptor_refs in assembly["task_port_non_web_tool_refs"].values():
        assert descriptor_refs == tuple(sorted(set(descriptor_refs)))
    assert assembly["task_port_web_enabled"] == {
        REMOTE_COMPONENT_TASK_PORT_REF: False,
        SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF: False,
    }
    assert assembly["trusted_host_origin_authenticator"].authenticate(
        component_grant.origin
    ) == component_grant.origin
    assert assembly["trusted_host_origin_authenticator"].authenticate(
        beichen_grant.origin
    ) == beichen_grant.origin
    assert assembly["trusted_host_origin_authenticator"].authenticate(
        resource_grant.origin
    ) == resource_grant.origin
    assert "s" * 64 not in task_grant.model_dump_json()
    assert control_grant.authenticated

    response = _call(runtime, "system.health", {})
    assert response.failure is None
    assert response.completed == {
        "protocol": SIDECAR_RUNTIME_PROTOCOL,
        "status": "ready",
        "standard_ports": {
            "task": "llm.task.*",
            "control": "llm.control.*",
            "ocr": "llm.ocr.*",
        },
        "ocr": {"status": "healthy", "active_tasks": 0},
    }

    manager = assembly["ocr_managers"][0]
    assert manager.registry is host.ocr_registry
    assert manager.kwargs["owns_registry"] is False
    assert manager.kwargs["frozen_registry"] is True
    assert manager.kwargs["preserved_snapshot_pins"] == host.ocr_snapshot_pins
    assert manager.kwargs["chat_forward_completer"] == (
        host.complete_ocr_chat_forward
    )

    runtime.stop()


def test_desktop_observation_transport_uses_only_its_read_control_port(
    tmp_path: Path,
) -> None:
    runtime, host, task_calls, control_calls, _assembly = _runtime(
        tmp_path,
        validate_control=True,
    )
    runtime.start()

    listed = _call(
        runtime,
        "llm.observation.task.list",
        {
            "schema_version": "2.0",
            "operation": "llm.observation.task.list",
            "lifecycle_states": ["queued"],
            "limit": 10,
        },
    )
    assert listed.failure is None
    assert listed.completed == {
        "schema_version": "2.0",
        "operation": "llm.control.observation.task.list.result",
    }
    observed_ref = "task:" + "a" * 64
    fetched = _call(
        runtime,
        "llm.observation.task.get",
        {
            "schema_version": "2.0",
            "operation": "llm.observation.task.get",
            "execution_ref": observed_ref,
        },
    )
    assert fetched.failure is None
    assert fetched.completed == {
        "schema_version": "2.0",
        "operation": "llm.control.observation.task.get.result",
    }
    assert task_calls == []
    assert host.trusted_task_calls == []
    assert control_calls == [
        {
            "schema_version": "2.0",
            "operation": "llm.control.observation.task.list",
            "lifecycle_states": ["queued"],
            "limit": 10,
        },
        {
            "schema_version": "2.0",
            "operation": "llm.control.observation.task.get",
            "execution_ref": observed_ref,
        },
    ]

    forged_operation = _call(
        runtime,
        "llm.observation.task.list",
        {
            "schema_version": "2.0",
            "operation": "llm.control.apply",
            "caller_idempotency_key": "forged-write",
            "expected_settings_revision": 1,
            "patch": {},
        },
    )
    assert forged_operation.failure == ("llm.workbench.request_invalid", False)
    forged_field = _call(
        runtime,
        "llm.observation.task.list",
        {
            "schema_version": "2.0",
            "operation": "llm.observation.task.list",
            "patch": {"compression_target_tokens": 128_000},
        },
    )
    assert forged_field.failure == ("llm.workbench.request_invalid", False)
    assert len(control_calls) == 2
    runtime.stop()
    assert host.phase is ProductionHostPhase.RETIRED
    assert runtime.terminal_zero_active


def test_desktop_timing_routes_use_management_port_without_widening_owner(
    tmp_path: Path,
) -> None:
    runtime, _host, task_calls, owner_calls, assembly = _runtime(
        tmp_path, validate_control=True,
    )
    runtime.start()
    management_calls: list[dict[str, object]] = []
    runtime._observer_control_port = _Port(management_calls, validate_control=True)
    capture = {
        "schema_version": "2.0",
        "operation": "llm.observation.task.timing.capture",
        "action": "arm-next-task",
        "window_ms": 120_000,
    }
    assert _call(runtime, capture["operation"], capture).failure is None
    read = {
        "schema_version": "2.0",
        "operation": "llm.observation.task.timing.get",
        "view": "task-state",
        "execution_ref": "task:" + "a" * 64,
        "limit": 50,
    }
    assert _call(runtime, read["operation"], read).failure is None
    failure_read = {**read, "operation": "llm.observation.task.failures.get"}
    assert _call(runtime, failure_read["operation"], failure_read).failure is None
    assert [call["operation"] for call in management_calls] == [
        "llm.control.diagnostics.capture", "llm.control.diagnostics", "llm.control.diagnostics",
    ]
    assert owner_calls == task_calls == []
    grants = assembly["control_callers"]
    assert grants[SIDECAR_CONTROL_PORT_NAME].task_scope is ControlTaskScope.OWNER
    manager = grants[SIDECAR_OBSERVATION_CONTROL_PORT_NAME]
    assert manager.task_scope is ControlTaskScope.WORKBENCH_MANAGEMENT
    assert manager.authority_refs == (
        CONTROL_DIAGNOSTICS_AUTHORITY, CONTROL_TASK_OBSERVATION_READ_AUTHORITY,
    )
    for payload in (
        {**read, "view": "health"},
        {**capture, "caller_scope": {"owner_id": "foreign"}},
        {**capture, "operation": "llm.control.apply"},
    ):
        operation = read["operation"] if payload.get("view") else capture["operation"]
        rejected = _call(runtime, operation, payload)
        assert rejected.failure == ("llm.workbench.request_invalid", False)
    assert _call(
        runtime, failure_read["operation"], {**failure_read, "view": "health"},
    ).failure == ("llm.workbench.request_invalid", False)
    assert len(management_calls) == 3
    runtime.stop()


@pytest.mark.parametrize(
    "terminal_disposition",
    [
        TerminalDisposition.COMPLETED,
        TerminalDisposition.FAILED,
        TerminalDisposition.CANCELLED,
    ],
)
def test_terminal_task_releases_browser_owner(
    terminal_disposition: TerminalDisposition,
) -> None:
    execution_ref = "task:" + "a" * 64
    result = StandardTaskGetResponse(
        execution_ref=execution_ref,
        disposition=TaskLookupDisposition.FINAL,
        task=StandardTaskSummary(
            execution_ref=execution_ref,
            task_port_ref=SIDECAR_TASK_PORT_REF,
            lifecycle_state=TaskLifecycleState.TERMINAL,
            phase=None,
            terminal_disposition=terminal_disposition,
            display=StandardTaskDisplaySnapshot(
                display_locale=DisplayLanguage.ZH_CN,
                display_name="测试智能体",
                display_title="浏览器任务",
            ),
            created_at_unix_ms=1,
            updated_at_unix_ms=2,
            finalized_at_unix_ms=2,
        ),
        error=None,
    )
    runtime = object.__new__(WorkbenchV2SidecarRuntime)
    probe = _BrowserReleaseProbe()
    runtime._browser_transport = probe

    runtime._release_terminal_browser_owners(result)

    assert probe.refs == [execution_ref]


def test_sidecar_restores_existing_ocr_standard_port(tmp_path: Path) -> None:
    runtime, _host, task_calls, control_calls, assembly = _runtime(tmp_path)
    runtime.start()

    response = _call(runtime, OCR_CATALOG_OPERATION, {})
    assert response.failure is None
    assert response.completed == {"operation": "catalog", "ok": True}
    assert assembly["ocr_managers"][0].calls == [("catalog", {})]
    assert task_calls == []
    assert control_calls == []
    runtime.stop()


def test_sidecar_preserves_existing_ocr_task_not_found_code(tmp_path: Path) -> None:
    runtime, _host, task_calls, control_calls, assembly = _runtime(tmp_path)
    runtime.start()
    manager = assembly["ocr_managers"][0]

    def missing_task(_payload):
        raise KeyError("llm.workbench.ocr.task_not_found")

    manager.status = missing_task
    response = _call(
        runtime,
        OCR_TASK_STATUS_OPERATION,
        {"task_id": "ocr-missing"},
    )

    assert response.completed is None
    assert response.failure == ("llm.workbench.ocr.task_not_found", False)
    assert task_calls == []
    assert control_calls == []
    runtime.stop()


def test_sidecar_forwards_only_standard_task_and_control_payloads(
    tmp_path: Path,
) -> None:
    runtime, _host, task_calls, control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    task_ref = "task:" + "1" * 64
    report_ref = "terminal-report:" + "2" * 64
    task_payloads = (
        {
            "schema_version": "2.0",
            "operation": "llm.task.submit",
            "caller_idempotency_key": "submit-1",
            "task_port_ref": SIDECAR_TASK_PORT_REF,
            "goal": "Complete the bounded task.",
            "acceptance_contract": {
                "summary": "The requested result is complete.",
                "criteria": ["A final result is available."],
            },
        },
        {
            "schema_version": "2.0",
            "operation": "llm.task.get",
            "execution_ref": task_ref,
        },
        {"schema_version": "2.0", "operation": "llm.task.list"},
        {
            "schema_version": "2.0",
            "operation": "llm.task.cancel",
            "caller_idempotency_key": "cancel-1",
            "execution_ref": task_ref,
            "reason": "The caller no longer needs the task.",
        },
        {
            "schema_version": "2.0",
            "operation": "llm.task.terminal-report.pull",
            "limit": 10,
        },
        {
            "schema_version": "2.0",
            "operation": "llm.task.terminal-report.ack",
            "caller_idempotency_key": "ack-1",
            "report_ref": report_ref,
            "disposition": "accepted",
        },
    )
    control_payloads = (
        {"schema_version": "2.0", "operation": "llm.control.snapshot"},
        {
            "schema_version": "2.0",
            "operation": "llm.control.apply",
            "caller_idempotency_key": "settings-1",
            "expected_settings_revision": 1,
            "patch": {"compression_target_tokens": 128_000},
        },
    )

    for payload in (*task_payloads, *control_payloads):
        operation = str(payload["operation"])
        response = _call(runtime, operation, payload)
        assert response.failure is None
        assert response.completed == {
            "schema_version": "2.0",
            "operation": f"{operation}.result",
        }

    assert task_calls == list(task_payloads)
    assert control_calls == list(control_payloads)
    runtime.stop()


def test_component_task_transport_binds_distinct_trusted_instance_scopes(
    tmp_path: Path,
) -> None:
    runtime, host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    standard_task = {
        "schema_version": "2.0",
        "operation": "llm.task.list",
        "limit": 10,
    }

    for instance_id in ("instance-a", "instance-b"):
        response = _call(
            runtime,
            "component.llm_workbench.task.list",
            {
                "caller_scope": {
                    "person_id": "person-1",
                    "component_id": "yichen.notes",
                    "instance_id": instance_id,
                },
                "task": standard_task,
            },
        )
        assert response.failure is None

    first, second = host.trusted_task_calls
    assert first[0].origin.owner == second[0].origin.owner
    assert first[0].origin.caller_ref != second[0].origin.caller_ref
    assert first[0].origin.origin_kind.value == "component"
    assert first[0].allowed_task_port_refs == (SIDECAR_COMPONENT_TASK_PORT_REF,)
    assert task_calls == [standard_task, standard_task]

    focused_pull = {
        "schema_version": "2.0",
        "operation": "llm.task.terminal-report.pull",
        "execution_ref": "task:" + "a" * 64,
        "limit": 1,
    }
    response = _call(
        runtime,
        "component.llm_workbench.task.terminal-report.pull",
        {
            "caller_scope": {
                "person_id": "person-1",
                "component_id": "yichen.notes",
                "instance_id": "instance-a",
            },
            "task": focused_pull,
        },
    )
    assert response.failure is None
    assert host.trusted_task_calls[-1][1] == focused_pull
    assert task_calls[-1] == focused_pull
    runtime.stop()


def test_component_task_transport_rejects_identity_inside_standard_payload(
    tmp_path: Path,
) -> None:
    runtime, host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    response = _call(
        runtime,
        "component.llm_workbench.task.list",
        {
            "caller_scope": {
                "person_id": "person-1",
                "component_id": "yichen.notes",
                "instance_id": "instance-a",
            },
            "task": {
                "schema_version": "2.0",
                "operation": "llm.task.list",
                "component_id": "forged",
            },
        },
    )

    assert response.completed is None
    assert response.failure == ("llm.workbench.request_invalid", False)
    assert len(host.trusted_task_calls) == 1
    assert task_calls == []
    runtime.stop()


def test_beichen_task_transport_binds_person_workspace_and_instance(tmp_path: Path) -> None:
    runtime, host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    standard_task = {
        "schema_version": "2.0",
        "operation": "llm.task.list",
        "limit": 10,
    }

    for workspace_id in ("personal", "project-a"):
        response = _call(
            runtime,
            "beichen.llm_workbench.task.list",
            {
                "caller_scope": {
                    "person_id": "person-1",
                    "workspace_id": workspace_id,
                    "instance_id": "beichen-primary",
                },
                "task": standard_task,
            },
        )
        assert response.failure is None

    first, second = host.trusted_task_calls
    assert first[0].origin.owner != second[0].origin.owner
    assert first[0].origin.caller_ref == second[0].origin.caller_ref
    assert first[0].origin.origin_kind.value == "beichen"
    assert not first[0].origin.beichen_consultation_allowed
    assert first[0].allowed_task_port_refs == (SIDECAR_BEICHEN_TASK_PORT_REF,)
    assert task_calls == [standard_task, standard_task]
    runtime.stop()


def test_beichen_submit_rejects_a_forged_or_unapproved_task_port(tmp_path: Path) -> None:
    runtime, host, task_calls, _control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    response = _call(
        runtime,
        "beichen.llm_workbench.task.submit",
        {
            "caller_scope": {
                "person_id": "person-1",
                "workspace_id": "personal",
                "instance_id": "beichen-primary",
            },
            "task": {
                "schema_version": "2.0",
                "operation": "llm.task.submit",
                "task_port_ref": "port:forged",
            },
        },
    )

    assert response.completed is None
    assert response.failure == ("llm.workbench.request_invalid", False)
    assert host.trusted_task_calls == []
    assert task_calls == []
    runtime.stop()


def test_resource_structure_transport_binds_module_workspace_and_instance(
    tmp_path: Path,
) -> None:
    runtime, host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    standard_task = {
        "schema_version": "2.0",
        "operation": "llm.task.list",
        "limit": 10,
    }

    for workspace_id, instance_id in (
        ("personal", "resource-primary"),
        ("project-a", "resource-primary"),
        ("project-a", "resource-secondary"),
    ):
        response = _call(
            runtime,
            "resource.llm_workbench.task.list",
            {
                "caller_scope": {
                    "person_id": "person-1",
                    "workspace_id": workspace_id,
                    "instance_id": instance_id,
                },
                "task": standard_task,
            },
        )
        assert response.failure is None

    first, second, third = host.trusted_task_calls
    assert first[0].origin.owner != second[0].origin.owner
    assert second[0].origin.owner == third[0].origin.owner
    assert first[0].origin.caller_ref == second[0].origin.caller_ref
    assert second[0].origin.caller_ref != third[0].origin.caller_ref
    assert first[0].origin.origin_kind.value == "module"
    assert first[0].allowed_task_port_refs == (
        SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF,
    )
    assert task_calls == [standard_task, standard_task, standard_task]
    runtime.stop()


def test_resource_structure_submit_rejects_forged_port_and_nonstandard_fields(
    tmp_path: Path,
) -> None:
    runtime, host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    scope = {
        "person_id": "person-1",
        "workspace_id": "personal",
        "instance_id": "resource-primary",
    }
    forged = _call(
        runtime,
        "resource.llm_workbench.task.submit",
        {
            "caller_scope": scope,
            "task": {
                "schema_version": "2.0",
                "operation": "llm.task.submit",
                "task_port_ref": "port:forged",
            },
        },
    )
    assert forged.failure == ("llm.workbench.request_invalid", False)
    assert host.trusted_task_calls == []

    submit = {
        "schema_version": "2.0",
        "operation": "llm.task.submit",
        "caller_idempotency_key": "structure-1",
        "external_task_ref": "resource-structure:1",
        "task_port_ref": SIDECAR_RESOURCE_STRUCTURE_TASK_PORT_REF,
        "goal": "Classify the bound resource structure.",
        "acceptance_contract": {
            "summary": "A structure candidate is sealed.",
            "criteria": ["All relevant directories were inspected."],
        },
        "context": {},
        "business_input": {"resource_ref": "resource:1"},
    }
    missing_external = _call(
        runtime,
        "resource.llm_workbench.task.submit",
        {
            "caller_scope": scope,
            "task": {
                key: value
                for key, value in submit.items()
                if key != "external_task_ref"
            },
        },
    )
    assert missing_external.failure == ("llm.workbench.request_invalid", False)

    model_override = _call(
        runtime,
        "resource.llm_workbench.task.submit",
        {
            "caller_scope": scope,
            "task": {**submit, "model": "forged-model"},
        },
    )
    assert model_override.failure == ("llm.workbench.request_invalid", False)
    assert host.trusted_task_calls == []
    assert task_calls == []

    accepted = _call(
        runtime,
        "resource.llm_workbench.task.submit",
        {"caller_scope": scope, "task": submit},
    )
    assert accepted.failure is None
    assert len(host.trusted_task_calls) == 1
    assert task_calls == [submit]
    runtime.stop()


def test_sidecar_rejects_injected_authority_and_operation_mismatch(
    tmp_path: Path,
) -> None:
    runtime, _host, task_calls, _control_calls, _assembly = _runtime(
        tmp_path,
        validate_task=True,
    )
    runtime.start()
    injected = {
        "schema_version": "2.0",
        "operation": "llm.task.list",
        "caller_grant": {"authenticated": True},
    }
    response = _call(runtime, "llm.task.list", injected)
    assert response.completed is None
    assert response.failure == ("llm.workbench.request_invalid", False)
    assert task_calls == []

    mismatched = _call(
        runtime,
        "llm.task.list",
        {"schema_version": "2.0", "operation": "llm.control.snapshot"},
    )
    assert mismatched.failure == ("llm.workbench.request_invalid", False)
    runtime.stop()


def test_sidecar_closes_ports_before_terminal_zero_active_retirement(
    tmp_path: Path,
) -> None:
    runtime, _host, _task_calls, _control_calls, _assembly = _runtime(tmp_path)
    runtime.start()
    runtime.stop()

    response = _call(
        runtime,
        "llm.task.list",
        {"schema_version": "2.0", "operation": "llm.task.list"},
    )
    assert response.failure == ("llm.workbench.runtime_not_started", True)
    assert runtime.terminal_zero_active


def test_sidecar_releases_host_when_ocr_shutdown_first_attempt_fails(
    tmp_path: Path,
) -> None:
    runtime, host, _task_calls, _control_calls, assembly = _runtime(tmp_path)
    runtime.start()
    manager = assembly["ocr_managers"][0]
    original_stop = manager.stop
    stop_attempts = 0

    def fail_once() -> None:
        nonlocal stop_attempts
        stop_attempts += 1
        if stop_attempts == 1:
            raise RuntimeError("fixture OCR shutdown failure")
        original_stop()

    manager.stop = fail_once
    with pytest.raises(RuntimeError, match="fixture OCR shutdown failure"):
        runtime.stop()

    assert host.phase is ProductionHostPhase.RETIRED
    assert not runtime.terminal_zero_active
    response = _call(
        runtime,
        "llm.task.list",
        {"schema_version": "2.0", "operation": "llm.task.list"},
    )
    assert response.failure == ("llm.workbench.runtime_not_started", True)

    runtime.stop()
    assert stop_attempts == 2
    assert manager.stopped
    assert runtime.terminal_zero_active


class _RequestFailureRejectingHost:
    def dispatch_trusted_host_task(self, *, caller: object, payload: object) -> object:
        del caller
        return parse_standard_task_request(payload)  # type: ignore[arg-type]


def _request_failure_request(
    operation: str,
    payload: dict[str, object],
    *,
    trace_id: str = "1" * 32,
) -> SidecarRequest:
    return SidecarRequest(
        request_id="request-failure-diagnostic-test",
        operation=operation,
        trace={"trace_id": trace_id, "span_id": "2" * 16},
        payload=payload,
        max_output_bytes=1_048_576,
    )


def _request_failure_submit(
    *,
    goal: str = "private first line\u0000private second line",
) -> dict[str, object]:
    return {
        "schema_version": "2.0",
        "operation": "llm.task.submit",
        "caller_idempotency_key": "submit-test",
        "task_port_ref": SIDECAR_BEICHEN_TASK_PORT_REF,
        "goal": goal,
        "acceptance_contract": {
            "summary": "bounded acceptance",
            "criteria": ["one criterion"],
        },
    }


def _request_failure_runtime(diagnostics: object) -> WorkbenchV2SidecarRuntime:
    runtime = object.__new__(WorkbenchV2SidecarRuntime)
    runtime._request_failure_diagnostics = diagnostics
    runtime._lock = threading.RLock()
    runtime._task_admission_lock = threading.RLock()
    runtime._host = _RequestFailureRejectingHost()
    runtime._configuration_only = False
    runtime._managed_input_resolver = None
    runtime._component_origin_authority = SimpleNamespace(
        beichen_grant=lambda _scope: object()
    )
    return runtime


def _request_failure_query(
    runtime: WorkbenchV2SidecarRuntime,
    *,
    limit: object = 8,
) -> _Responder:
    responder = _Responder()
    runtime.handle(
        _request_failure_request(
            REQUEST_FAILURES_OPERATION,
            {
                "schema_version": "2.0",
                "operation": REQUEST_FAILURES_OPERATION,
                "limit": limit,
            },
            trace_id="3" * 32,
        ),
        responder,
        None,
    )
    return responder


def _request_failure_validation_error() -> BaseException:
    try:
        parse_standard_task_request(_request_failure_submit())
    except BaseException as error:
        return error
    raise AssertionError("invalid fixture unexpectedly passed")


def test_beichen_submit_rejection_keeps_error_and_exposes_safe_diagnostic() -> None:
    now = [1_000]
    diagnostics = RecentRequestFailureDiagnostics(
        wall_clock=lambda: now[0],
        monotonic_clock=lambda: now[0],
    )
    runtime = _request_failure_runtime(diagnostics)
    trace_id = "a" * 32
    response = _Responder()
    runtime.handle(
        _request_failure_request(
            "beichen.llm_workbench.task.submit",
            {
                "caller_scope": {
                    "person_id": "private-person",
                    "workspace_id": "private-workspace",
                    "instance_id": "private-instance",
                },
                "task": _request_failure_submit(),
            },
            trace_id=trace_id,
        ),
        response,
        None,
    )
    assert response.completed is None
    assert response.failure == ("llm.workbench.request_invalid", False)

    query = _request_failure_query(runtime)
    assert query.failure is None
    assert query.completed is not None
    assert query.completed["schema_version"] == "2.0"
    assert query.completed["operation"] == REQUEST_FAILURES_RESULT_OPERATION
    assert query.completed["truncated"] is False
    failures = query.completed["failures"]
    assert isinstance(failures, list) and len(failures) == 1
    failure = failures[0]
    assert failure == {
        "occurred_at_unix_ms": 1_000,
        "operation": "llm.task.submit",
        "trace_ref": hashlib.sha256(trace_id.encode("ascii")).hexdigest()[:20],
        "error_code": "llm.workbench.request_invalid",
        "exception_type": "ValidationError",
        "validation_model": "StandardTaskSubmitRequest",
        "frame_owner": "pydantic.main",
        "frame_function": "model_validate_json",
        "frame_line": failure["frame_line"],
        "issues": [{"location": ["goal"], "type": "value_error"}],
    }
    assert type(failure["frame_line"]) is int and failure["frame_line"] > 0
    encoded = json.dumps(query.completed, sort_keys=True)
    for private in (
        trace_id,
        "private first line",
        "private-person",
        "private-workspace",
        "private-instance",
    ):
        assert private not in encoded


def test_request_failure_unknown_locations_are_redacted_and_bounded() -> None:
    diagnostics = RecentRequestFailureDiagnostics(
        wall_clock=lambda: 2_000,
        monotonic_clock=lambda: 2_000,
    )
    payload = _request_failure_submit(goal="single line")
    acceptance = dict(payload["acceptance_contract"])  # type: ignore[arg-type]
    for index in range(10):
        acceptance[f"private_key_{index}"] = "private-value"
    payload["acceptance_contract"] = acceptance
    try:
        parse_standard_task_request(payload)
    except BaseException as error:
        diagnostics.record_submit_rejection(
            trace={"trace_id": "b" * 32, "span_id": "2" * 16},
            error=error,
        )
    failures, truncated = diagnostics.recent(limit=8)
    assert truncated is False
    assert len(failures) == 1
    assert failures[0]["issues"] == [
        {"location": ["acceptance_contract", "field"], "type": "extra_forbidden"}
        for _ in range(8)
    ]
    encoded = json.dumps(failures)
    assert "private_key" not in encoded
    assert "private-value" not in encoded


def test_cancel_operation_failure_exposes_only_safe_correlated_coordinates() -> None:
    diagnostics = RecentRequestFailureDiagnostics(
        wall_clock=lambda: 1_500,
        monotonic_clock=lambda: 2_500,
    )
    runtime = _request_failure_runtime(diagnostics)
    execution_ref = "task:" + "a" * 64
    request = _request_failure_request(
        "llm.task.cancel",
        {
            "schema_version": "2.0",
            "operation": "llm.task.cancel",
            "caller_idempotency_key": "private-idempotency-key",
            "execution_ref": execution_ref,
            "reason": "private cancellation reason with credential material",
        },
        trace_id="e" * 32,
    )
    responder = _Responder()

    def fail_cancel() -> object:
        raise LifecycleConflictError("private raw cancellation exception")

    runtime._complete_standard_call(
        responder,
        fail_cancel,
        diagnostic_request=request,
    )

    assert responder.completed is None
    assert responder.failure == ("llm.workbench.operation_failed", True)
    query = _request_failure_query(runtime)
    assert query.failure is None
    assert query.completed is not None
    failures = query.completed["failures"]
    assert isinstance(failures, list) and len(failures) == 1
    failure = failures[0]
    assert failure == {
        "occurred_at_unix_ms": 1_500,
        "operation": "llm.task.cancel",
        "request_id": "request-failure-diagnostic-test",
        "execution_ref": execution_ref,
        "error_code": "llm.workbench.operation_failed",
        "exception_type": "LifecycleConflictError",
        "frame_owner": "core.yichen_llm_workbench.v2.sidecar_runtime",
        "frame_function": "_complete_standard_call",
        "frame_line": failure["frame_line"],
    }
    assert type(failure["frame_line"]) is int and failure["frame_line"] > 0
    encoded = json.dumps(query.completed, sort_keys=True)
    for private in (
        "private-idempotency-key",
        "private cancellation reason",
        "credential material",
        "private raw cancellation exception",
        "e" * 32,
    ):
        assert private not in encoded


def test_cancel_request_error_is_not_mislabeled_as_submit_rejection() -> None:
    diagnostics = RecentRequestFailureDiagnostics(
        wall_clock=lambda: 1_600,
        monotonic_clock=lambda: 2_600,
    )
    runtime = _request_failure_runtime(diagnostics)
    request = _request_failure_request(
        "llm.task.cancel",
        {
            "schema_version": "2.0",
            "operation": "llm.task.cancel",
            "caller_idempotency_key": "cancel-request-error",
            "execution_ref": "task:" + "b" * 64,
            "reason": "Exercise diagnostic classification.",
        },
    )
    responder = _Responder()

    def reject_cancel_request() -> object:
        raise ValueError("private cancel request error")

    runtime._complete_standard_call(
        responder,
        reject_cancel_request,
        diagnostic_request=request,
    )

    assert responder.failure == ("llm.workbench.request_invalid", False)
    assert diagnostics.recent(limit=8) == ([], False)


def test_request_failures_are_bounded_and_expire_despite_wall_clock_rollback() -> None:
    wall_now = [10_000]
    monotonic_now = [20_000]
    diagnostics = RecentRequestFailureDiagnostics(
        wall_clock=lambda: wall_now[0],
        monotonic_clock=lambda: monotonic_now[0],
    )
    error = _request_failure_validation_error()
    for index in range(9):
        wall_now[0] += 1
        monotonic_now[0] += 1
        diagnostics.record_submit_rejection(
            trace={"trace_id": f"{index + 1:032x}", "span_id": "2" * 16},
            error=error,
        )
    failures, truncated = diagnostics.recent(limit=3)
    assert len(failures) == 3
    assert truncated is True
    assert failures[0]["occurred_at_unix_ms"] == 10_009
    wall_now[0] = 1
    assert len(diagnostics.recent(limit=8)[0]) == 8
    monotonic_now[0] = 20_009 + REQUEST_FAILURE_DIAGNOSTIC_TTL_MS
    assert diagnostics.recent(limit=8) == ([], False)


def test_request_failure_capture_is_fail_open_for_clock_and_serialization() -> None:
    class _BrokenDiagnostics:
        def record_submit_rejection(self, **_kwargs: object) -> None:
            raise RuntimeError("private diagnostic failure")

    runtime = _request_failure_runtime(_BrokenDiagnostics())
    responder = _Responder()
    runtime._complete_standard_call(
        responder,
        lambda: parse_standard_task_request(_request_failure_submit()),
        diagnostic_request=_request_failure_request(
            "llm.task.submit", _request_failure_submit()
        ),
    )
    assert responder.failure == ("llm.workbench.request_invalid", False)

    def fail_clock() -> int:
        raise RuntimeError("private clock failure")

    for clock_failure in (
        RecentRequestFailureDiagnostics(
            wall_clock=fail_clock,
            monotonic_clock=lambda: 3_000,
        ),
        RecentRequestFailureDiagnostics(
            wall_clock=lambda: 3_000,
            monotonic_clock=fail_clock,
        ),
    ):
        clock_failure.record_submit_rejection(
            trace={"trace_id": "c" * 32, "span_id": "2" * 16},
            error=_request_failure_validation_error(),
        )
        assert clock_failure.recent(limit=8) == ([], False)

    def fail_serialization(_value: object) -> bytes:
        raise TypeError("private serialization failure")

    serialization_failure = RecentRequestFailureDiagnostics(
        wall_clock=lambda: 3_000,
        monotonic_clock=lambda: 3_000,
        serializer=fail_serialization,
    )
    serialization_failure.record_submit_rejection(
        trace={"trace_id": "d" * 32, "span_id": "2" * 16},
        error=_request_failure_validation_error(),
    )
    assert serialization_failure.recent(limit=8) == ([], False)


def test_request_failure_query_rejects_identity_fields_and_invalid_limits() -> None:
    runtime = _request_failure_runtime(
        RecentRequestFailureDiagnostics(
            wall_clock=lambda: 4_000,
            monotonic_clock=lambda: 4_000,
        )
    )
    invalid_payloads = (
        {
            "schema_version": "2.0",
            "operation": REQUEST_FAILURES_OPERATION,
            "limit": True,
        },
        {
            "schema_version": "2.0",
            "operation": REQUEST_FAILURES_OPERATION,
            "limit": 0,
        },
        {
            "schema_version": "2.0",
            "operation": REQUEST_FAILURES_OPERATION,
            "limit": 9,
        },
        {
            "schema_version": "2.0",
            "operation": REQUEST_FAILURES_OPERATION,
            "limit": 8,
            "owner_id": "forged-owner",
        },
        {
            "schema_version": "2.0",
            "operation": "llm.control.apply",
            "limit": 8,
        },
    )
    for payload in invalid_payloads:
        responder = _Responder()
        runtime.handle(
            _request_failure_request(REQUEST_FAILURES_OPERATION, payload),
            responder,
            None,
        )
        assert responder.completed is None
        assert responder.failure == ("llm.workbench.request_invalid", False)
