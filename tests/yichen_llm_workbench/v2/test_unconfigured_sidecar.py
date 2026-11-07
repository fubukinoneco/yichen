from __future__ import annotations

import json
import threading
from pathlib import Path

import pytest
import httpx

from core.yichen_llm_workbench.ocr import (
    OCR_CATALOG_OPERATION, OCR_SETTINGS_GET_OPERATION,
    OCR_SETTINGS_UPDATE_OPERATION, OCR_TASK_START_OPERATION,
)
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.sidecar import _StagedRuntime
from core.yichen_llm_workbench.v2.config import (
    RoleModelDefaults, WorkbenchV2Settings, atomic_write_json,
)
from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.production_config import ProductionConfigError
from core.yichen_llm_workbench.v2.production_host import (
    ProductionHostError, ProductionHostPhase, _WorkbenchV2ProductionRootAuthority,
    prepare_workbench_v2_production_host,
)
from core.yichen_llm_workbench.v2.provider_management import (
    ProviderCatalogAuthority, provider_model_option_ref,
)
from core.yichen_llm_workbench.v2.task_tool_transport import PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION

from .test_provider_management import _local_channel, _external_channel
from .test_sidecar_runtime import _call, _runtime, _put_provider_payload, _request, _Responder
from .test_task_tool_transport import native_loan


def _snapshot(runtime):
    reply = _call(runtime, "llm.control.snapshot", {
        "schema_version": "2.0", "operation": "llm.control.snapshot",
    })
    assert reply.failure is None
    return reply.completed


def _apply_settings(runtime, patch, *, key="configure-default"):
    snapshot = _snapshot(runtime)
    return _call(runtime, "llm.control.apply", {
        "schema_version": "2.0", "operation": "llm.control.apply",
        "caller_idempotency_key": key,
        "expected_settings_revision": snapshot["settings"]["settings_revision"],
        "patch": patch,
    })


def test_fresh_unconfigured_uses_real_control_and_ocr_manager(tmp_path: Path):
    runtime, host, task_calls, _control_calls, _assembly = _runtime(tmp_path, configured=False)
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    runtime.start()
    try:
        assert runtime._host is None
        assert host.phase is ProductionHostPhase.PREPARED
        assert isinstance(runtime._ocr_tasks, WorkbenchOcrTaskManager)
        assert runtime._configuration_ocr_owner.opened
        snapshot = _snapshot(runtime)
        assert snapshot["model_settings"]["default_main_model_ref"] is None
        assert snapshot["model_options"]["options"] == []
        assert _call(runtime, "llm.control.catalog", {
            "schema_version": "2.0", "operation": "llm.control.catalog",
        }).failure is None
        reply = _apply_settings(runtime, {"active_main_slots": 2})
        assert reply.failure is None and reply.completed["error"] is None
        assert _snapshot(runtime)["settings"]["active_main_slots"] == 2
        assert _call(runtime, OCR_CATALOG_OPERATION, {}).failure is None
        assert _call(runtime, OCR_SETTINGS_GET_OPERATION, {}).failure is None
        assert runtime._ocr_tasks._chat_route_resolver is None
        assert _call(runtime, OCR_SETTINGS_UPDATE_OPERATION, {
            "expected_revision": 1, "enabled": False,
        }).failure is None
        forwarded = _call(runtime, OCR_TASK_START_OPERATION, {
            "request_id": "fixture-forward", "input_path": str(tmp_path / "unused.png"),
            "source_sha256": "a" * 64,
        })
        assert forwarded.failure == ("llm.workbench.ocr.chat_route_unavailable", True)
        health = _call(runtime, "system.health", {}).completed
        assert health["status"] == "ready"
        assert health["chat"]["status"] == "unconfigured"
        submit = _call(runtime, "llm.task.submit", {
            "schema_version": "2.0", "operation": "llm.task.submit",
        })
        assert submit.failure == ("llm.workbench.chat_unconfigured", False)
        assert not task_calls
        with pytest.raises(ProductionHostError):
            _WorkbenchV2ProductionRootAuthority.acquire(runtime._roots.data_root)
    finally:
        runtime.stop()
    assert runtime.terminal_zero_active


def test_staged_unconfigured_is_serviceable_not_bootstrap_failed(tmp_path: Path):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    staged = _StagedRuntime(runtime)
    staged.start()
    staged._thread.join(timeout=10)
    try:
        assert not staged._thread.is_alive()
        assert staged.error is None
        responder = _Responder()
        staged.handle(_request("llm.control.snapshot", {
            "schema_version": "2.0", "operation": "llm.control.snapshot",
        }), responder, threading.Event())
        assert responder.failure is None
        assert responder.completed["model_options"]["options"] == []
    finally:
        staged.stop()


def test_provider_configuration_can_be_saved_in_steps_then_activates_once(tmp_path: Path):
    runtime, host, *_rest, assembly = _runtime(tmp_path, configured=False)
    runtime.start()
    original_owner = runtime._configuration_ocr_owner
    original_manager = runtime._ocr_tasks
    original_root = runtime._root_authority
    try:
        payload = _put_provider_payload(key="disabled-draft")
        payload["mutation"]["channel"]["enabled"] = False
        payload["mutation"]["channel"]["models"] = []
        first = _call(runtime, "llm.management.providers.apply", payload)
        assert first.failure is None
        assert _snapshot(runtime)["model_options"]["options"] == []
        replay = _call(runtime, "llm.management.providers.apply", payload)
        assert replay.failure is None
        assert replay.completed["catalog"]["disposition"] == "replayed"

        enabled = _put_provider_payload(key="enable-real-draft")
        enabled["expected_revision"] = first.completed["catalog"]["snapshot"]["catalog_revision"]
        reply = _call(runtime, "llm.management.providers.apply", enabled)
        assert reply.failure is None
        options = _snapshot(runtime)["model_options"]["options"]
        assert len(options) == 1
        assert runtime._host is None
        assert original_owner.opened and not original_manager.stopped
        result = _apply_settings(runtime, {"default_main_model_ref": options[0]["model_option_ref"]})
        assert result.failure is None and result.completed["error"] is None
        assert runtime._host is host
        assert original_owner.closed and original_manager.stopped
        assert assembly["_root_authority"] is original_root
        assert runtime._root_authority is original_root
        assert len(assembly["ocr_managers"]) == 2
        assert not runtime._provider_catalog_authority._allow_unconfigured
        again = _call(runtime, "llm.management.providers.apply", enabled)
        assert again.failure is None
        assert len(assembly["ocr_managers"]) == 2
    finally:
        runtime.stop()


def test_configuration_activation_does_not_stop_busy_ocr(tmp_path: Path):
    runtime, host, *_rest, assembly = _runtime(tmp_path, configured=False)
    runtime.start()
    manager, owner = runtime._ocr_tasks, runtime._configuration_ocr_owner
    try:
        assert _call(runtime, "llm.management.providers.apply", _put_provider_payload()).failure is None
        option = _snapshot(runtime)["model_options"]["options"][0]["model_option_ref"]
        manager.active_tasks = 1
        assert _apply_settings(runtime, {"default_main_model_ref": option}).failure is None
        assert runtime._host is None and not manager.stopped and owner.opened
        assert len(assembly["ocr_managers"]) == 1
        busy = _call(runtime, "llm.task.submit", {"schema_version": "2.0", "operation": "llm.task.submit"})
        assert busy.failure == ("llm.workbench.providers.active_tasks", True)
        assert not manager.stopped and owner.opened
        manager.active_tasks = 0
        assert _call(runtime, "llm.task.submit", {
            "schema_version": "2.0", "operation": "llm.task.submit",
        }).failure is None
        assert runtime._host is host and owner.closed
        assert len(assembly["ocr_managers"]) == 2
    finally:
        runtime.stop()


def test_complete_configuration_activates_original_host_without_provider_requests(tmp_path: Path, monkeypatch):
    def deny_network(*_args, **_kwargs):
        raise AssertionError("this lifecycle test must not send a provider request")

    monkeypatch.setattr(httpx.Client, "send", deny_network)
    runtime, _fixture_host, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    runtime.start()
    owner, authority = runtime._configuration_ocr_owner, runtime._root_authority
    try:
        assert _call(runtime, "llm.management.providers.apply", _put_provider_payload()).failure is None
        option = _snapshot(runtime)["model_options"]["options"][0]["model_option_ref"]
        response = _apply_settings(runtime, {"default_main_model_ref": option})
        assert response.failure is None and response.completed["error"] is None
        host = runtime._host
        assert host.phase is ProductionHostPhase.RUNNING
        assert owner.closed and runtime._configuration_ocr_owner is None
        assert runtime._root_authority is authority and authority.is_held
        snapshot = runtime._provider_catalog_authority.snapshot()
        assert host.runtime_provider_catalog_identity() == (snapshot.catalog_revision, snapshot.catalog_sha256)
        assert _snapshot(runtime)["model_settings"]["default_main_model_ref"] == option
        with runtime._task_admission_lock:
            assert runtime._activate_configured_chat()
        assert runtime._host is host
        cleared = _apply_settings(runtime, {"default_main_model_ref": None}, key="clear-main-before-removal")
        assert cleared.failure is None and cleared.completed["error"] is None
        rejected = _call(runtime, "llm.management.providers.apply", {
            "schema_version": "2.0", "operation": "llm.management.providers.apply",
            "caller_idempotency_key": "running-last-chat-removal",
            "expected_revision": snapshot.catalog_revision,
            "mutation": {"mutation_kind": "remove_channel", "channel_id": "backup_chat"},
        })
        assert rejected.failure is not None
        assert runtime._provider_catalog_authority.snapshot() == snapshot
        assert runtime._host is host and host.phase is ProductionHostPhase.RUNNING
    finally:
        runtime.stop()
    assert runtime.terminal_zero_active


def test_private_submit_is_rejected_before_native_loan_adoption(tmp_path: Path):
    runtime, _host, task_calls, *_ = _runtime(tmp_path, configured=False)
    runtime.start()
    try:
        reply = _call(runtime, "component.llm_workbench.task.submit", {
            "caller_scope": {"person_id": "person", "component_id": "component", "instance_id": "instance"},
            "task": {"schema_version": "2.0", "operation": "llm.task.submit",
                "task_port_ref": "port:llm-workbench-component-v2"},
            "tool_loan": native_loan().model_dump(mode="json"),
        })
        assert reply.failure == (PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION, False)
        assert not task_calls
        assert not runtime._private_tool_loans._active
    finally:
        runtime.stop()


def test_unconfigured_module_has_no_unresolved_admission_or_grant(tmp_path: Path):
    from .test_module_task_authorization import native_registration, submit_scope
    runtime, _host, calls, *_ = _runtime(tmp_path, configured=False)
    runtime.start()
    try:
        registration = _call(runtime, "module.llm_workbench.grant.register", {
            "schema_version": "1.0", "scope": native_registration(),
        })
        assert registration.failure is None
        scope = {key: registration.completed[key] for key in ("scope_ref", "grant_ref")}
        rejected = _call(runtime, "module.llm_workbench.task.submit", {
            "caller_scope": submit_scope(scope), "task": {
                "schema_version": "2.0", "operation": "llm.task.submit",
                "task_port_ref": "port:llm-workbench-module-v2",
            },
        })
        assert rejected.failure == ("llm.workbench.chat_unconfigured", False)
        assert not calls
        entry = runtime._module_origin_authority.cleanup_entry(scope)
        assert runtime._module_origin_authority.cleanup_references(entry) == ({}, {})
        released = _call(runtime, "module.llm_workbench.grant.release", {"caller_scope": scope, "loan_refs": []})
        assert released.failure is None and released.completed["released"] is True
    finally:
        runtime.stop()


def test_activation_failure_is_not_published_as_configuration_ready(tmp_path: Path):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    runtime.start()
    assert _call(runtime, "llm.management.providers.apply", _put_provider_payload()).failure is None
    option = _snapshot(runtime)["model_options"]["options"][0]["model_option_ref"]
    attempts = []

    def failed_factory(**kwargs):
        attempts.append(kwargs)
        assert runtime._configuration_ocr_owner is None
        assert runtime._ocr_tasks is None
        raise RuntimeError("ordinary host startup failure")

    runtime._host_factory = failed_factory
    response = _apply_settings(runtime, {"default_main_model_ref": option})
    assert response.failure == ("llm.workbench.operation_failed", True)
    assert len(attempts) == 1
    assert _call(runtime, "system.health", {}).completed["status"] == "failed"
    assert runtime.terminal_zero_active
    runtime.stop()


@pytest.mark.parametrize("activation", [False, True], ids=["initial-start", "activation"])
@pytest.mark.parametrize("cleanup_owner", ["host", "ocr"])
def test_failed_publication_retains_incomplete_owners_and_root_authority(
    tmp_path: Path, activation: bool, cleanup_owner: str,
):
    runtime, host, *_rest, assembly = _runtime(tmp_path, configured=not activation)
    cleanup_blocked = True
    failed_managers = []
    if activation:
        runtime.start()
        assert _call(runtime, "llm.management.providers.apply", _put_provider_payload()).failure is None
        option = _snapshot(runtime)["model_options"]["options"][0]["model_option_ref"]
        original_root = runtime._root_authority

    def fail_publication():
        raise RuntimeError("fixture publication failure")

    host.runtime_publication_identity = fail_publication
    if cleanup_owner == "host":
        original_stop = host.stop

        def stop_host():
            if cleanup_blocked:
                raise RuntimeError("fixture host cleanup blocked")
            original_stop()

        host.stop = stop_host
    else:
        original_factory = runtime._ocr_task_manager_factory

        def ocr_factory(*args, **kwargs):
            manager = original_factory(*args, **kwargs)
            original_stop = manager.stop

            def stop_ocr():
                if cleanup_blocked:
                    raise RuntimeError("fixture OCR cleanup blocked")
                original_stop()

            manager.stop = stop_ocr
            failed_managers.append(manager)
            return manager

        runtime._ocr_task_manager_factory = ocr_factory
    try:
        if activation:
            result = _apply_settings(runtime, {"default_main_model_ref": option})
            assert result.failure == ("llm.workbench.operation_failed", True)
            assert runtime._root_authority is original_root
        else:
            with pytest.raises(RuntimeError, match="fixture publication failure"):
                runtime.start()
        authority = runtime._root_authority
        assert authority is not None and authority.is_held
        assert assembly["_root_authority"] is authority
        assert not runtime.terminal_zero_active
        assert runtime._task_port is runtime._control_port is runtime._observer_control_port is None
        if cleanup_owner == "host":
            assert runtime._host is host and host.phase is ProductionHostPhase.RUNNING
            assert runtime._ocr_tasks is None and assembly["ocr_managers"][-1].stopped
        else:
            assert runtime._ocr_tasks is failed_managers[0] and not failed_managers[0].stopped
            assert runtime._host is None and host.terminal_zero_active
        with pytest.raises(ProductionHostError):
            _WorkbenchV2ProductionRootAuthority.acquire(runtime._roots.data_root)
        health = _call(runtime, "system.health", {})
        assert health.failure is not None or health.completed["status"] != "ready"
        cleanup_blocked = False
        runtime.stop()
        assert runtime.terminal_zero_active and not authority.is_held
        assert runtime._host is runtime._ocr_tasks is None
        next_authority = _WorkbenchV2ProductionRootAuthority.acquire(runtime._roots.data_root)
        next_authority.close()
    finally:
        cleanup_blocked = False
        runtime.stop()


def test_unconfigured_bearer_channel_crud_keeps_secret_off_public_projection(tmp_path: Path):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    runtime.start()
    try:
        put = _put_provider_payload(key="save-disabled-bearer")
        put["mutation"]["channel"].update(enabled=False, adapter="openai", auth_kind="bearer",
            base_url="https://example.invalid/v1", models=[], options={})
        saved = _call(runtime, "llm.management.providers.apply", put)
        assert saved.failure is None
        snapshot = saved.completed["catalog"]["snapshot"]
        secret = _call(runtime, "llm.management.providers.apply", {
            "schema_version": "2.0", "operation": "llm.management.providers.apply",
            "caller_idempotency_key": "store-fixture-secret", "expected_revision": snapshot["catalog_revision"],
            "mutation": {"mutation_kind": "set_credential", "channel_id": "backup_chat",
                "expected_credential_generation": 0, "credential_value": "fixture-test-key-only"},
        })
        assert secret.failure is None
        assert "fixture-test-key-only" not in json.dumps(secret.completed)
        assert _snapshot(runtime)["model_options"]["options"] == []
        removed = _call(runtime, "llm.management.providers.apply", {
            "schema_version": "2.0", "operation": "llm.management.providers.apply",
            "caller_idempotency_key": "remove-disabled-bearer",
            "expected_revision": secret.completed["catalog"]["snapshot"]["catalog_revision"],
            "mutation": {"mutation_kind": "remove_channel", "channel_id": "backup_chat"},
        })
        assert removed.failure is None
        assert runtime._provider_catalog_authority.credential_store.describe_channel("backup_chat").credential_present
    finally:
        runtime.stop()


def test_pending_channel_can_be_removed_before_a_default_is_selected(tmp_path: Path):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    runtime.start()
    owner = runtime._configuration_ocr_owner
    try:
        saved = _call(runtime, "llm.management.providers.apply", _put_provider_payload())
        assert saved.failure is None
        revision = saved.completed["catalog"]["snapshot"]["catalog_revision"]
        removed = _call(runtime, "llm.management.providers.apply", {
            "schema_version": "2.0", "operation": "llm.management.providers.apply",
            "caller_idempotency_key": "remove-pending-chat", "expected_revision": revision,
            "mutation": {"mutation_kind": "remove_channel", "channel_id": "backup_chat"},
        })
        assert removed.failure is None
        assert _snapshot(runtime)["model_options"]["options"] == []
        assert runtime._host is None and runtime._configuration_ocr_owner is owner and owner.opened
    finally:
        runtime.stop()


@pytest.mark.parametrize("broken", ["runtime", "settings", "ocr"])
def test_unconfigured_does_not_swallow_invalid_startup(tmp_path: Path, monkeypatch, broken):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    if broken == "runtime":
        path = runtime._roots.resource_root / "core" / "yichen_llm_workbench" / "config" / "runtime.json"
        atomic_write_json(path, {"not_a_runtime_setting": True})
    elif broken == "settings":
        atomic_write_json(runtime._roots.data_root / "v2_control" / "settings.json", {
            "schema_version": "2.0", "default_main_model_ref": "model:missing.test",
        })
    else:
        from core.yichen_llm_workbench.v2 import sidecar_runtime
        monkeypatch.setattr(sidecar_runtime.ManagedOcrProductionOwner, "prepare",
            lambda **_kwargs: (_ for _ in ()).throw(RuntimeError("OCR preparation failed")))
    with pytest.raises((ProductionConfigError, RuntimeError, ValueError)):
        runtime.start()
    assert runtime.terminal_zero_active
    assert not runtime._configuration_only


@pytest.mark.parametrize("channel_id", ["yichen_local", "yichen_local_builtin", "yichen_local_builtin_2"])
def test_precise_official_retirement_preserves_users_secrets_and_receipts(tmp_path: Path, channel_id):
    official = _local_channel()
    official["channel_id"] = channel_id
    second = dict(official["models"][0], model_id="qwen3_5_2b_q8_0", provider_model="qwen3_5_2b_q8_0")
    official["models"].append(second)
    user = _local_channel()
    user.update(channel_id="user_local", system_managed=False,
        adapter="ollama", base_url="http://localhost:11434/api")
    external = _external_channel()
    atomic_write_json(tmp_path / "channels.json", {
        "schema_version": "2.0", "channels": [official, user, external],
    })
    authority = ProviderCatalogAuthority(tmp_path)
    authority.credential_store.set_channel_secret("volcengine_test", "fixture-only-secret")
    before = authority.initialize()
    secret_bytes = authority.credential_store.secrets_path.read_bytes()
    old_ref = provider_model_option_ref(channel_id, "qwen3_5_0_8b_q8_0")
    user_ref = provider_model_option_ref("user_local", "qwen3_5_0_8b_q8_0")
    store = WorkbenchV2SettingsStore(tmp_path)
    settings = store.initialize(WorkbenchV2Settings(
        default_main_model_ref=old_ref,
        role_default_model_refs=RoleModelDefaults(chat=old_ref),
        allowed_child_model_refs=tuple(sorted((old_ref, user_ref))), active_main_slots=3,
    ))
    store.apply_control_patch({"compression_target_tokens": 8192}, expected_revision=settings.revision,
        command_ref="control-command:" + "a" * 64, request_sha256="b" * 64, applied_at_unix_ms=1)
    receipts = json.loads(store.settings_path.read_text(encoding="utf-8"))["apply_receipts"]

    retired = authority._reconcile_retired_bundled_chat_models()
    after = authority.snapshot()
    assert retired == {old_ref, provider_model_option_ref(channel_id, "qwen3_5_2b_q8_0")}
    assert after.catalog_revision == before.catalog_revision + 1
    assert after.channels == tuple(item for item in before.channels if item.channel.channel_id != channel_id)
    assert authority.credential_store.secrets_path.read_bytes() == secret_bytes
    current = store.load()
    assert current.default_main_model_ref is None and current.role_default_model_refs.chat is None
    assert current.allowed_child_model_refs == (user_ref,)
    assert current.active_main_slots == 3 and current.compression_target_tokens == 8192
    assert json.loads(store.settings_path.read_text(encoding="utf-8"))["apply_receipts"] == receipts
    assert not authority._reconcile_retired_bundled_chat_models()
    assert authority.snapshot() == after and store.load() == current


@pytest.mark.parametrize("change", [
    {"system_managed": False}, {"channel_id": "yichen_local_builtin_custom"},
    {"provider_id": "other"}, {"base_url": "local://custom-llama.cpp"},
])
def test_retirement_does_not_match_nearby_nonofficial_rows(tmp_path: Path, change):
    row = _local_channel()
    row.update(change)
    # The physical validator rejects nonofficial llama_cpp identities itself;
    # exercise only valid nearby rows, not an invented bypass of that contract.
    if change.get("system_managed") is False or change.get("provider_id") == "other" or "base_url" in change:
        row["adapter"] = "ollama"
        row["base_url"] = "http://localhost:11434/api"
        row["system_managed"] = False
    atomic_write_json(tmp_path / "channels.json", {"schema_version": "2.0", "channels": [row]})
    authority = ProviderCatalogAuthority(tmp_path)
    before = authority.initialize()
    assert not authority._reconcile_retired_bundled_chat_models()
    assert authority.snapshot() == before


def test_retirement_clears_defaults_before_catalog_write_and_can_resume(tmp_path: Path, monkeypatch):
    official = _local_channel()
    atomic_write_json(tmp_path / "channels.json", {"schema_version": "2.0", "channels": [official]})
    authority = ProviderCatalogAuthority(tmp_path)
    before = authority.initialize()
    store = WorkbenchV2SettingsStore(tmp_path)
    store.initialize(WorkbenchV2Settings(default_main_model_ref="model:local.qwen3_5_0_8b_q8_0"))
    writer = authority._write_payload_locked

    def interrupted(_payload):
        assert store.load().default_main_model_ref is None
        raise RuntimeError("fixture catalog write interruption")

    monkeypatch.setattr(authority, "_write_payload_locked", interrupted)
    with pytest.raises(RuntimeError, match="write interruption"):
        authority._reconcile_retired_bundled_chat_models()
    monkeypatch.setattr(authority, "_write_payload_locked", writer)
    assert authority.snapshot() == before
    assert authority._reconcile_retired_bundled_chat_models()
    assert not authority.snapshot().channels


def test_repeated_sidecar_start_does_not_restore_retired_builtin(tmp_path: Path):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    root = runtime._roots.data_root / "v2_control"
    atomic_write_json(root / "channels.json", {"schema_version": "2.0", "channels": [_local_channel()]})
    WorkbenchV2SettingsStore(root).initialize(WorkbenchV2Settings(
        default_main_model_ref="model:local.qwen3_5_0_8b_q8_0"))
    for _ in range(2):
        runtime.start()
        try:
            assert _snapshot(runtime)["model_options"]["options"] == []
            assert not runtime._provider_catalog_authority.snapshot().channels
        finally:
            runtime.stop()


def _legacy_qwen_default(runtime, *, official=True):
    source = runtime._roots.resource_root / "core" / "yichen_llm_workbench" / "config"
    row = _local_channel()
    row.pop("credential_present")
    row.pop("credential_generation")
    row["api_key"] = ""
    if not official:
        row.update(system_managed=False, adapter="ollama", base_url="http://localhost:11434/api")
    atomic_write_json(source / "channels.json", {"schema_version": "1.0", "channels": [row]})
    settings = json.loads((source / "settings.json").read_text(encoding="utf-8"))
    settings["default_chat_route"] = {"channel_id": "yichen_local", "model_id": "qwen3_5_0_8b_q8_0"}
    atomic_write_json(source / "settings.json", settings)


def test_retirement_resumes_after_catalog_commit_before_first_settings_write(tmp_path: Path, monkeypatch):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    _legacy_qwen_default(runtime)
    control_root = runtime._roots.data_root / "v2_control"
    atomic_write_json(control_root / "channels.json", {
        "schema_version": "2.0", "channels": [_local_channel()],
    })
    settings_store = WorkbenchV2SettingsStore(control_root)

    def interrupted_initialize(_store, _initial=None):
        assert not ProviderCatalogAuthority(control_root).snapshot().channels
        assert not settings_store.settings_path.exists()
        raise OSError("fixture first settings write interrupted")

    with monkeypatch.context() as patch:
        patch.setattr(WorkbenchV2SettingsStore, "initialize", interrupted_initialize)
        with pytest.raises(OSError, match="first settings write interrupted"):
            runtime.start()
    assert runtime.terminal_zero_active
    assert not settings_store.settings_path.exists()
    assert not runtime._provider_catalog_authority._reconcile_retired_bundled_chat_models()
    runtime.start()
    try:
        assert runtime._configuration_only and runtime._host is None
        assert _snapshot(runtime)["model_settings"]["default_main_model_ref"] is None
        assert _snapshot(runtime)["model_options"]["options"] == []
    finally:
        runtime.stop()


def test_missing_same_named_nonofficial_legacy_default_is_not_silently_cleared(tmp_path: Path):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    _legacy_qwen_default(runtime, official=False)
    with pytest.raises(ProductionConfigError):
        runtime.start()
    assert runtime.terminal_zero_active
    settings = WorkbenchV2SettingsStore(runtime._roots.data_root / "v2_control").load()
    assert settings.default_main_model_ref == "model:local.qwen3_5_0_8b_q8_0"


def test_legacy_retirement_does_not_clear_a_current_nonofficial_same_ref(tmp_path: Path):
    runtime, host, *_ = _runtime(tmp_path, configured=False)
    _legacy_qwen_default(runtime)
    current = _local_channel()
    current.update(system_managed=False, adapter="ollama", base_url="http://localhost:11434/api")
    control_root = runtime._roots.data_root / "v2_control"
    atomic_write_json(control_root / "channels.json", {"schema_version": "2.0", "channels": [current]})
    runtime.start()
    try:
        assert runtime._host is host
        assert WorkbenchV2SettingsStore(control_root).load().default_main_model_ref == "model:local.qwen3_5_0_8b_q8_0"
        snapshot = runtime._provider_catalog_authority.snapshot()
        assert len(snapshot.channels) == 1 and not snapshot.channels[0].channel.system_managed
    finally:
        runtime.stop()
