"""Real production assembly and issuer with only physical HTTP replaced."""
from contextlib import contextmanager
import json
from pathlib import Path
from shutil import copytree, copy2
from types import SimpleNamespace

import httpx

from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.v2.config import atomic_write_json
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.v2 import standard_port_contracts as ports
from core.yichen_llm_workbench.v2.contracts import OwnerRef, TaskOriginEnvelope, TaskOriginKind
from core.yichen_llm_workbench.v2.credential_store import CredentialStore
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_runtime_host import ProviderRuntimeHost
from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel


@contextmanager
def current_kernel_fixture(tmp_path, monkeypatch, respond, *, configure=None, managed_non_web_tools=None,
                           capabilities=("structured_output", "tool_calling"), task_grant=None,
                           runtime_concurrency=None,sidecar_facade=False):
    """respond receives each real httpx.Request and returns an httpx.Response.

    configure receives the prepared host before start, for explicit managed
    settings changes. No ownership predicate, runtime operation, or issuer is
    mocked. The yielded kernel is observed after normal issuer activation.
    runtime_concurrency optionally constrains real workers and channel capacity;
    its default preserves the packaged runtime configuration.
    """
    repository = Path(__file__).resolve().parents[3]
    resources, data = tmp_path / "resources", tmp_path / "data"
    packaged = resources / "core/yichen_llm_workbench/config"
    copytree(repository / "core/yichen_llm_workbench/config", packaged)
    config = data / "config"
    config.mkdir(parents=True)
    for name in ("runtime.json", "search.json"):
        copy2(packaged / name, config / name)
    if runtime_concurrency is not None:
        runtime = json.loads((config / "runtime.json").read_text(encoding="utf-8"))
        runtime.update(worker_threads=runtime_concurrency, max_active_jobs=runtime_concurrency)
        atomic_write_json(config / "runtime.json", runtime)
    atomic_write_json(config / "channels.json", {
        "schema_version": "1.0", "channels": [{
            "channel_id": "external_chat", "provider_id": "external_chat", "adapter": "openai",
            "channel_role": "chat", "system_managed": False, "enabled": True,
            "native_web_search_enabled": False, "base_url": "https://example.invalid/v1",
            "auth_kind": "bearer", "max_concurrent": runtime_concurrency or 4, "headers": {},
            "models": [{"model_id": "external_model", "provider_model": "external-model",
                        "operations": ["chat"], "capabilities": list(capabilities),
                        "default_parameters": {}}],
            "options": {"api_variant": "openai_chat_completions"},
        }],
    })
    atomic_write_json(config / "settings.json", {
        "schema_version": "1.0", "default_chat_route": {"channel_id": "external_chat", "model_id": "external_model"},
        "default_tool_call_limit": 64, "execution_policy": {}, "base_prompt": "Complete the supplied task.",
    })
    CredentialStore(data / "v2_control").set_channel_secret("external_chat", "unit-only-secret")
    owner = task_grant.origin.owner if task_grant is not None else OwnerRef(
        owner_namespace="person/workbench", owner_id="current-kernel-fixture")
    task_grant = task_grant or ports.StandardTaskCallerGrant(origin=TaskOriginEnvelope(
        envelope_kind="trusted_task_origin", origin_kind=TaskOriginKind.WORKBENCH_USER,
        owner=owner, caller_ref="caller:current-kernel-fixture", authenticated=True,
        authentication_context_ref="auth:current-kernel-fixture", beichen_consultation_allowed=False,
    ), allowed_task_port_refs=("port:current-kernel-fixture",))
    control_grant = ports.StandardControlCallerGrant(
        owner=owner, caller_ref="caller:current-kernel-control", authentication_context_ref="auth:current-kernel-control",
        authenticated=True, disclosure_class=ports.ControlDisclosureClass.WORKBENCH_OWNER,
        task_scope=ports.ControlTaskScope.WORKBENCH_MANAGEMENT,
        authority_refs=tuple(getattr(ports, name) for name in dir(ports) if name.startswith("CONTROL_") and name.endswith("_AUTHORITY")),
    )
    calls, kernels = [], []

    def transport(request):
        calls.append(request)
        return respond(request)

    def provider(host, channel, runtime):
        return ProviderClient(channel, runtime, transport=httpx.MockTransport(transport), asset_manager=host._asset_manager)

    activate = CurrentTaskProductionKernel._activate

    def observe_activation(kernel):
        activate(kernel)
        kernels.append(kernel)

    with monkeypatch.context() as patch:
        patch.setattr(ProviderRuntimeHost, "_create_provider", provider)
        patch.setattr(CurrentTaskProductionKernel, "_activate", observe_activation)
        if sidecar_facade:
            from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
            from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
            from ..v2.test_sidecar_runtime import _OcrTasks
            for package in ("browser.service","beichen.target","resource_index.structure"):
                copytree(repository/'tool_packages'/package,resources/'tool_packages'/package)
            def factory(**kwargs):
                host=prepare_workbench_v2_production_host(**kwargs)
                if configure is not None:configure(host)
                return host
            sidecar=WorkbenchV2SidecarRuntime(WorkbenchRoots.resolve(str(data),str(resources)),session_token='s'*64,
                host_gateway=SidecarHostGateway(),_host_factory=factory,_ocr_task_manager_factory=_OcrTasks)
            try:
                sidecar.start()
                yield SimpleNamespace(host=sidecar._host,kernel=kernels[-1],published=None,
                    task=sidecar._task_port,control=sidecar._control_port,sidecar=sidecar,calls=calls,
                    task_grant=sidecar._task_grant,control_grant=sidecar._control_grant,data_root=data,resources=resources)
            finally:sidecar.stop()
            return
        host = prepare_workbench_v2_production_host(
            roots=WorkbenchRoots.resolve(str(data), str(resources)), task_callers={"task": task_grant},
            control_callers={"control": control_grant}, expose_managed_web_tools=False,
            managed_non_web_tools=managed_non_web_tools,
        )
        try:
            if configure is not None:
                configure(host)
            published = host.start()
            yield SimpleNamespace(host=host, kernel=kernels[-1], published=published,
                                  task=published.task_port("task"), control=published.control_port("control"),
                                  calls=calls, task_grant=task_grant, control_grant=control_grant,
                                  data_root=data, resources=resources)
        finally:
            host.stop()
            host.retire()
