"""Management swaps against real current production hosts, without model calls."""
from __future__ import annotations

from pathlib import Path
import threading
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.production_host import ProductionHostError, ProductionHostPhase
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
from core.yichen_llm_workbench.v2.task_runtime_state import (
    RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeDataRef, RuntimeStateConflict,
    RuntimeTaskStatus, RuntimeValueRef,
)
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.standard_port_contracts import StandardTaskSubmitRequest
from tests.yichen_llm_workbench.v2.legacy_kernel_fixture import _measured_usage
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _put_provider_payload


@pytest.fixture
def current_runtime(tmp_path, monkeypatch):
    kernels = []
    activate = CurrentTaskProductionKernel._activate

    def capture(kernel):
        activate(kernel)
        kernels.append(kernel)

    monkeypatch.setattr(CurrentTaskProductionKernel, "_activate", capture)
    runtime = WorkbenchV2SidecarRuntime(
        WorkbenchRoots.resolve(str(tmp_path / "data"), str(Path(__file__).resolve().parents[3])),
        session_token="current-management-test-session",
        host_gateway=SidecarHostGateway(),
    )
    runtime.start()
    try:
        yield runtime, kernels
    finally:
        runtime.stop()
        assert runtime.terminal_zero_active


def _snapshot(runtime, management):
    operation = f"llm.management.{management}.snapshot"
    result = _call(runtime, operation, {
        "schema_version": "2.0" if management == "providers" else "1.0",
        "operation": operation,
    })
    assert result.failure is None
    return result.completed


def _payload(management, snapshot):
    if management == "providers":
        payload = _put_provider_payload(key="current-management-no-credentials")
        payload["expected_revision"] = snapshot["catalog_revision"]
        payload["mutation"]["channel"]["enabled"] = False
        return payload
    return {
        "schema_version": "1.0", "operation": "llm.management.web.apply",
        "expected_revision": snapshot["revision"],
        "mutation": {
            "mutation_kind": "replace_policy", "backend": "local_no_api",
            "default_limit": 9, "default_region": "cn-zh",
            "default_safesearch": "moderate", "default_time_range": None,
            "request_timeout_seconds": 15,
        },
    }


def _apply_and_assert_rebuild(runtime, kernels, management, snapshot):
    initial = runtime._host
    payload = _payload(management, snapshot)
    response = _call(runtime, payload["operation"], payload)
    assert response.failure is None
    assert response.completed is not None
    if management == "web":
        assert initial.phase is ProductionHostPhase.RETIRED
        with pytest.raises(ProductionHostError):
            initial.reconfiguration_live_task_count()
        assert runtime._host is not initial
    else:
        assert runtime._host is initial
    assert runtime._host.phase is ProductionHostPhase.RUNNING
    assert len(kernels) == (2 if management == "web" else 1)
    assert runtime._host.reconfiguration_live_task_count() == 0
    after = _snapshot(runtime, management)
    if management == "providers":
        assert after["catalog_revision"] == snapshot["catalog_revision"] + 1
        assert response.completed["runtime"]["state"] == "applied"
        assert runtime._host.runtime_provider_catalog_identity() == (
            after["catalog_revision"], after["catalog_sha256"],
        )
        channel = next(row for row in after["channels"] if row["channel"]["channel_id"] == "backup_chat")
        assert channel["channel"]["enabled"] is False
    else:
        assert after["revision"] == snapshot["revision"] + 1
        assert after["default_limit"] == 9
        assert response.completed["effect_boundary"] == "zero-active-rebuild"


@pytest.mark.parametrize("management", ("providers", "web"))
def test_empty_current_host_allows_real_management_rebuild(current_runtime, management):
    runtime, kernels = current_runtime
    assert runtime._host.reconfiguration_live_task_count() == 0
    _apply_and_assert_rebuild(runtime, kernels, management, _snapshot(runtime, management))


@pytest.mark.parametrize("management", ("providers", "web"))
@pytest.mark.parametrize("responsibility", ("active", "finalizing", "unknown", "child_delivery"))
def test_current_owner_blocks_swap_until_retired(current_runtime, management, responsibility):
    runtime, kernels = current_runtime
    kernel = kernels[0]
    # Populate the genuine ownership authority, not a fake host count. No
    # worker or transport is started by these explicit state transitions.
    owner = kernel._current_tasks.admit(
        execution_id="management-owner", command_id="admit",
        admission=RuntimeValueRef("management-admission", object()),
    )
    token = None
    if responsibility in {"unknown", "child_delivery"}:
        token = owner.claim_attempt(
            expected=owner.snapshot().version, command_id="claim", attempt_id="attempt",
            kind=RuntimeAttemptKind.TOOL if responsibility == "unknown" else RuntimeAttemptKind.CHILD,
            request_ref=RuntimeDataRef("request"),
        ).attempt
        owner.mark_dispatched(expected=owner.snapshot().version, command_id="dispatch", token=token)
        owner.accept_result(
            command_id="result", token=token,
            outcome=RuntimeAttemptStatus.UNKNOWN if responsibility == "unknown" else RuntimeAttemptStatus.COMPLETED,
            result_ref=RuntimeDataRef("result"), usage_ref=RuntimeDataRef("usage"),
        )
    if responsibility != "active":
        owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                               terminal_ref=RuntimeDataRef("terminal"))
    if responsibility in {"unknown", "child_delivery"}:
        with pytest.raises(RuntimeStateConflict):
            owner.retire(expected=owner.snapshot().version, command_id="early-retire")
    if responsibility == "unknown":
        assert owner.snapshot().unknown_attempt_count == 1
    if responsibility == "child_delivery":
        assert owner.snapshot().open_attempt_count == 0
        assert owner.snapshot().pending_child_count == 1
    assert runtime._host.reconfiguration_live_task_count() == 1
    before = _snapshot(runtime, management)
    payload = _payload(management, before)
    original_host = runtime._host
    result = _call(runtime, payload["operation"], payload)
    if management == "web":
        assert result.failure == (f"llm.workbench.{management}.active_tasks", True)
        assert _snapshot(runtime, management) == before
    else:
        assert result.failure is None
        assert owner.snapshot().status is (RuntimeTaskStatus.ACTIVE if responsibility == "active" else RuntimeTaskStatus.FINALIZING)
        assert len(kernels) == 1
    assert runtime._host is original_host
    assert original_host.phase is ProductionHostPhase.RUNNING

    if responsibility == "unknown":
        owner.resolve_unknown(command_id="resolve", token=token, outcome=RuntimeAttemptStatus.COMPLETED,
                              result_ref=RuntimeDataRef("known-result"), usage_ref=RuntimeDataRef("known-usage"))
    if responsibility == "child_delivery":
        owner.ack_child_delivery(command_id="child-ack", token=token)
    if responsibility == "active":
        owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                               terminal_ref=RuntimeDataRef("terminal"))
    owner.retire(expected=owner.snapshot().version, command_id="retire")
    assert kernel._current_tasks.get("management-owner") is owner
    assert owner.snapshot().status is RuntimeTaskStatus.RETIRED
    assert runtime._host.reconfiguration_live_task_count() == 0
    if management == "web":
        _apply_and_assert_rebuild(runtime, kernels, management, before)


def test_provider_save_preserves_inflight_and_old_agent_but_refreshes_new_children(current_runtime, monkeypatch):
    runtime, kernels = current_runtime
    kernel = kernels[0]
    payload = _put_provider_payload(key="external-route")
    payload["expected_revision"] = _snapshot(runtime, "providers")["catalog_revision"]
    assert _call(runtime, payload["operation"], payload).failure is None
    model_ref = provider_model_option_ref("backup_chat", "backup_model")
    settings = kernel.configuration.settings_store.load()
    kernel.configuration.settings_store.apply_patch({
        "default_main_model_ref": model_ref, "allowed_child_model_refs": (model_ref,),
    }, expected_revision=settings.revision)
    entered, release = threading.Event(), threading.Event()
    observed = []

    def execute(client, request, model):
        observed.append((request.job_id, client.channel.base_url, model.provider_model))
        if len(observed) == 1:
            entered.set()
            assert release.wait(10)
        return {"data": {"text": "{}", "status": "completed"},
                "artifacts": [], "usage": _measured_usage()}

    monkeypatch.setattr(ProviderClient, "execute", execute)
    request = StandardTaskSubmitRequest(
        schema_version="2.0", operation="llm.task.submit", caller_idempotency_key="old-agent",
        task_port_ref=runtime._task_grant.allowed_task_port_refs[0], goal="Check provider publication.",
        acceptance_contract={"summary": "Check completed", "criteria": ("Check the selected route.",)},
    )
    session = kernel.coordinator.admit(runtime._task_grant, request)
    try:
        assert entered.wait(10)
        old_route = dict(session.spec.route)
        payload = _put_provider_payload(key="changed-route")
        payload["expected_revision"] = _snapshot(runtime, "providers")["catalog_revision"]
        payload["mutation"]["channel"]["base_url"] = "http://localhost:11435/api"
        payload["mutation"]["channel"]["models"][0]["provider_model"] = "changed-model"
        payload["mutation"]["channel"]["max_concurrent"] = 2
        assert _call(runtime, payload["operation"], payload).failure is None
        assert len(kernels) == 1 and not session.done.is_set()
        assert dict(session.spec.route) == old_route
        main = kernel.build_current_task_spec(runtime._task_grant, request, "new-main")
        child = kernel.build_current_child_spec(session.spec, SimpleNamespace(
            proposed_model_option_ref=model_ref, capability_subset=(),
            requested_tranche=session.spec.child_tranche, objective="Check new child route.",
            completion_contract=request.acceptance_contract,
        ), "new-child")
        assert main.route["definition_fingerprint"] != old_route["definition_fingerprint"]
        assert child.route == main.route
        for execution_id in ("new-main", "new-child"):
            assert kernel._admitted_provider_routes[execution_id][1].base_url == "http://localhost:11435/api"
            kernel.discard_unadmitted_task_spec(execution_id)
    finally:
        release.set()
    assert session.done.wait(10)
    assert len(observed) >= 2
    assert all(url == "http://localhost:11434/api" and model == "backup-model"
               for _, url, model in observed)
    new_session = kernel.coordinator.admit(runtime._task_grant, request.model_copy(update={
        "caller_idempotency_key": "new-agent",
    }))
    assert new_session.done.wait(10)
    new_calls = [item for item in observed if item[0] == new_session.execution_id]
    assert new_calls and all(url == "http://localhost:11435/api" and model == "changed-model"
                             for _, url, model in new_calls)

    # A definition fingerprint intentionally excludes the secret. The broker
    # must also compare the physical channel to kernel-owned admission data.
    invoke = kernel._current_provider_executor._invoke

    def tamper(operation, *args, **kwargs):
        if operation == "submit":
            kwargs["channel_snapshot"] = kwargs["channel_snapshot"].model_copy(update={"api_key": "injected"})
        return invoke(operation, *args, **kwargs)

    monkeypatch.setattr(kernel._current_provider_executor, "_invoke", tamper)
    bad_session = kernel.coordinator.admit(runtime._task_grant, request.model_copy(update={
        "caller_idempotency_key": "tampered-physical-channel",
    }))
    assert bad_session.done.wait(10)
    assert not any(item[0] == bad_session.execution_id for item in observed)


def test_provider_publication_failure_preserves_host_and_replay_repairs_admission(current_runtime, monkeypatch):
    runtime, kernels = current_runtime
    host, kernel = runtime._host, kernels[0]
    publish = type(host).publish_provider_catalog
    payload = _payload("providers", _snapshot(runtime, "providers"))

    def fail(*_args):
        raise RuntimeError("injected publication failure")

    monkeypatch.setattr(type(host), "publish_provider_catalog", fail)
    response = _call(runtime, payload["operation"], payload)
    assert response.failure == ("llm.workbench.providers.rebuild_failed", True)
    assert runtime._host is host and host.phase is ProductionHostPhase.RUNNING
    request = StandardTaskSubmitRequest(
        schema_version="2.0", operation="llm.task.submit", caller_idempotency_key="pending",
        task_port_ref=runtime._task_grant.allowed_task_port_refs[0], goal="Check admission fence.",
        acceptance_contract={"summary": "Check", "criteria": ("Check route",)},
    )
    with pytest.raises(RuntimeError, match="publication is pending"):
        kernel.build_current_task_spec(runtime._task_grant, request, "pending")
    monkeypatch.setattr(type(host), "publish_provider_catalog", publish)
    response = _call(runtime, payload["operation"], payload)
    assert response.failure is None
    assert response.completed["catalog"]["disposition"] == "replayed"
    kernel.build_current_task_spec(runtime._task_grant, request, "after-replay")
    kernel.discard_unadmitted_task_spec("after-replay")
    assert len(kernels) == 1


def test_unified_channel_save_publishes_once_and_replay_keeps_generation(current_runtime, monkeypatch):
    runtime, kernels = current_runtime
    host = runtime._host
    payload = _put_provider_payload(key="unified-channel-save")
    payload["expected_revision"] = _snapshot(runtime, "providers")["catalog_revision"]
    payload["mutation"]["channel"].update(auth_kind="bearer", enabled=True)
    payload["mutation"].update(credential_action="set", expected_credential_generation=0,
                               credential_value="fixture-unified-key")
    publish = type(host).publish_provider_catalog
    def fail(*_args):
        raise RuntimeError("injected publication failure")
    monkeypatch.setattr(type(host), "publish_provider_catalog", fail)
    response = _call(runtime, payload["operation"], payload)
    assert response.failure == ("llm.workbench.providers.rebuild_failed", True)
    after_commit = _snapshot(runtime, "providers")
    channel = next(row for row in after_commit["channels"] if row["channel"]["channel_id"] == "backup_chat")
    assert channel["channel"]["enabled"]
    assert channel["credential"]["generation"] == 1
    assert "fixture-unified-key" not in repr(after_commit)
    monkeypatch.setattr(type(host), "publish_provider_catalog", publish)
    response = _call(runtime, payload["operation"], payload)
    assert response.failure is None
    assert response.completed["catalog"]["disposition"] == "replayed"
    assert _snapshot(runtime, "providers") == after_commit
    assert runtime._host is host and len(kernels) == 1


def test_rotated_credentials_keep_old_agent_generation_fence(current_runtime):
    from core.yichen_llm_workbench.contracts import JobRequest, Operation

    runtime, kernels = current_runtime
    kernel = kernels[0]

    def apply(key, mutation):
        payload = {"schema_version": "2.0", "operation": "llm.management.providers.apply",
                   "caller_idempotency_key": key,
                   "expected_revision": _snapshot(runtime, "providers")["catalog_revision"],
                   "mutation": mutation}
        response = _call(runtime, payload["operation"], payload)
        assert response.failure is None

    mutation = _put_provider_payload()["mutation"]
    mutation["channel"].update(auth_kind="bearer", enabled=False)
    apply("create-bearer", mutation)
    apply("initial-key", {"mutation_kind": "set_credential", "channel_id": "backup_chat",
                          "expected_credential_generation": 0, "credential_value": "fixture-first-key"})
    apply("enable-bearer", {"mutation_kind": "set_enabled", "channel_id": "backup_chat", "enabled": True})
    settings = kernel.configuration.settings_store.load()
    kernel.configuration.settings_store.apply_patch(
        {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")},
        expected_revision=settings.revision,
    )
    request = StandardTaskSubmitRequest(
        schema_version="2.0", operation="llm.task.submit", caller_idempotency_key="credential-agent",
        task_port_ref=runtime._task_grant.allowed_task_port_refs[0], goal="Check credential fence.",
        acceptance_contract={"summary": "Check", "criteria": ("Check route",)},
    )
    old = kernel.build_current_task_spec(runtime._task_grant, request, "old-credential")
    old_request = JobRequest.model_construct(job_id=old.execution_id, step_id="probe", operation=Operation.CHAT, **old.route)
    assert kernel._provider_credentials_current(old_request)
    apply("rotate-key", {"mutation_kind": "set_credential", "channel_id": "backup_chat",
                         "expected_credential_generation": 1, "credential_value": "fixture-second-key"})
    assert not kernel._provider_credentials_current(old_request)
    new = kernel.build_current_task_spec(runtime._task_grant, request, "new-credential")
    new_request = JobRequest.model_construct(job_id=new.execution_id, step_id="probe", operation=Operation.CHAT, **new.route)
    assert kernel._provider_credentials_current(new_request)
    for spec in (old, new):
        kernel.discard_unadmitted_task_spec(spec.execution_id)


def test_removed_channel_keeps_running_and_pending_jobs_in_diagnostics(current_runtime, monkeypatch):
    runtime, kernels = current_runtime
    kernel = kernels[0]
    payload = _put_provider_payload(key="diagnostic-route")
    payload["expected_revision"] = _snapshot(runtime, "providers")["catalog_revision"]
    assert _call(runtime, payload["operation"], payload).failure is None
    store = kernel.configuration.settings_store
    original_settings = store.load()
    store.apply_patch({"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")},
                      expected_revision=original_settings.revision)
    entered, release, queued = threading.Event(), threading.Event(), threading.Event()

    def execute(_client, _request, _model):
        if not entered.is_set():
            entered.set()
            assert release.wait(10)
        return {"data": {"text": "{}", "status": "completed"},
                "artifacts": [], "usage": _measured_usage()}

    submit = kernel._current_provider_executor.submit

    def observe_submit(*args, **kwargs):
        result = submit(*args, **kwargs)
        if kernel._provider_runtime.scheduling_diagnostics()["pending_jobs"]:
            queued.set()
        return result

    monkeypatch.setattr(ProviderClient, "execute", execute)
    monkeypatch.setattr(kernel._current_provider_executor, "submit", observe_submit)
    request = StandardTaskSubmitRequest(
        schema_version="2.0", operation="llm.task.submit", caller_idempotency_key="running-route",
        task_port_ref=runtime._task_grant.allowed_task_port_refs[0], goal="Retain removed route.",
        acceptance_contract={"summary": "Check", "criteria": ("Check retained route",)},
    )
    first = kernel.coordinator.admit(runtime._task_grant, request)
    try:
        assert entered.wait(10)
        second = kernel.coordinator.admit(runtime._task_grant, request.model_copy(update={
            "caller_idempotency_key": "pending-route",
        }))
        assert queued.wait(10)
        store.apply_patch({"default_main_model_ref": original_settings.default_main_model_ref},
                          expected_revision=store.load().revision)
        payload = {"schema_version": "2.0", "operation": "llm.management.providers.apply",
                   "caller_idempotency_key": "remove-live-route",
                   "expected_revision": _snapshot(runtime, "providers")["catalog_revision"],
                   "mutation": {"mutation_kind": "remove_channel", "channel_id": "backup_chat"}}
        assert _call(runtime, payload["operation"], payload).failure is None
        diagnostics = runtime._host.scheduling_diagnostics()
        assert diagnostics["running_jobs"] == 1
        assert diagnostics["pending_jobs"] == 1
        assert kernel._provider_runtime.health()["active_jobs"] == 2
    finally:
        release.set()
    assert first.done.wait(10) and second.done.wait(10)
    diagnostics = runtime._host.scheduling_diagnostics()
    assert diagnostics["running_jobs"] == diagnostics["pending_jobs"] == 0
