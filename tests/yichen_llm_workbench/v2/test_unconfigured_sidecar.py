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
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.sidecar import _StagedRuntime
from core.yichen_llm_workbench.v2.config import atomic_write_json
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.production_config import ProductionConfigError
from core.yichen_llm_workbench.v2.production_host import (
    ProductionHostError, ProductionHostPhase, _WorkbenchV2ProductionRootAuthority,
    prepare_workbench_v2_production_host,
)
from core.yichen_llm_workbench.v2.shared_channel_state import SharedChannelStateError
from core.yichen_llm_workbench.v2.task_tool_transport import PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime

from ..channel_fixture import apply_fixture_channel, fixture_search_registry, publish_fixture_channels, seed_fixture_chat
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
        assert health["channel_configuration"] == "beichen"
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


@pytest.mark.parametrize("first_catalog", ["bundled", "empty", "disabled", "stale", "explicit-null", "existing"])
def test_staged_bundled_reviewer_default_uses_only_the_first_trusted_catalog(tmp_path, monkeypatch, first_catalog):
    runtime, *_ = _runtime(tmp_path, configured=False, _fixture_furnace=True)
    search = fixture_search_registry(runtime._roots)
    search_state = search.safety_projection(search.read_configuration())
    if first_catalog == "existing":
        WorkbenchV2SettingsStore(runtime._roots.data_root / "v2_control").initialize()
    pages = {}
    monkeypatch.setattr(runtime._furnace, "catalog", lambda: pages)
    ref = "model:local.qwen3_5_0_8b_q8_0"
    bundled = {
        "channel_id": "yichen_local", "provider_id": "yichen_local", "adapter": "llama_cpp",
        "channel_role": "chat", "enabled": True, "max_concurrent": 1, "auth_kind": "none",
        "native_web_search_enabled": False, "system_managed": True,
        "credential": None, "protocol": "other", "options": {}, "models": [{
            "model_id": "qwen3_5_0_8b_q8_0", "operations": ["chat"],
            "capabilities": ["structured_output"], "default_parameters": {},
        }],
    }
    runtime.start()
    try:
        initial = _snapshot(runtime)
        assert initial["settings"]["settings_revision"] == 1
        assert initial["model_settings"].get("default_approval_model_ref") is None
        assert initial["model_options"]["options"] == []
        if first_catalog == "explicit-null":
            reply = _apply_settings(runtime, {"default_approval_model_ref": None}, key="manual-only")
            assert reply.failure is None and reply.completed["disposition"] == "no-change"

        cache = runtime._channel_cache

        def capture(revision, *channels):
            grants = {row["channel_id"]: canonical_sha256(row) for row in channels}
            # The list and grants model the authenticated Furnace reply; no
            # file reads from the Beichen owner or provider effects are needed.
            pages.update(channels=list(channels), catalog_generation=revision, furnace_generation=1, channel_grants=grants)
            cache.fence.publish({"state_revision": revision, "status": "ready", "catalog_revision": revision,
                                 "channel_grants": grants, **search_state})
            return cache.capture(timeout_seconds=0)

        with runtime._task_admission_lock:
            if first_catalog == "empty":
                runtime._publish_channel_cache(capture(1))
            elif first_catalog == "disabled":
                runtime._publish_channel_cache(capture(1, {**bundled, "enabled": False}))
            elif first_catalog == "stale":
                stale = capture(1, bundled)
                current = capture(2, bundled)
                with pytest.raises(SharedChannelStateError):
                    runtime._publish_channel_cache(stale)
                assert _snapshot(runtime)["model_settings"].get("default_approval_model_ref") is None
                runtime._publish_channel_cache(current)
            runtime._publish_channel_cache(capture(3, bundled))

        result = _snapshot(runtime)
        seeded = first_catalog in {"bundled", "stale"}
        assert result["model_settings"].get("default_approval_model_ref") == (ref if seeded else None)
        assert result["settings"]["settings_revision"] == (2 if seeded else 1)
        assert result["model_settings"]["default_main_model_ref"] is None
        assert result["model_settings"]["allowed_child_model_refs"] == []
        assert result["model_options"]["options"][0]["model_option_ref"] == ref
        assert "approval_review_only" in result["model_options"]["options"][0]["capabilities"]

        if seeded:
            cleared = _apply_settings(runtime, {"default_approval_model_ref": None}, key="clear-bundled-reviewer")
            assert cleared.failure is None and cleared.completed["disposition"] == "applied"
            with runtime._task_admission_lock:
                runtime._publish_channel_cache(capture(4, bundled))
            assert _snapshot(runtime)["model_settings"].get("default_approval_model_ref") is None
    finally:
        runtime.stop()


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
        first = apply_fixture_channel(runtime, payload)
        assert _snapshot(runtime)["model_options"]["options"] == []
        replay = apply_fixture_channel(runtime, payload)
        assert replay["catalog"]["disposition"] == "replayed"

        enabled = _put_provider_payload(key="enable-real-draft")
        enabled["expected_revision"] = first["catalog"]["snapshot"]["catalog_revision"]
        apply_fixture_channel(runtime, enabled)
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
        again = apply_fixture_channel(runtime, enabled)
        assert again["catalog"]["disposition"] == "replayed"
        assert len(assembly["ocr_managers"]) == 2
    finally:
        runtime.stop()


def test_configuration_activation_does_not_stop_busy_ocr(tmp_path: Path):
    runtime, host, *_rest, assembly = _runtime(tmp_path, configured=False)
    runtime.start()
    manager, owner = runtime._ocr_tasks, runtime._configuration_ocr_owner
    try:
        apply_fixture_channel(runtime, _put_provider_payload())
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
        apply_fixture_channel(runtime, _put_provider_payload())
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
        assert rejected.failure == ("llm.workbench.providers.beichen_managed", False)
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
    apply_fixture_channel(runtime, _put_provider_payload())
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
        apply_fixture_channel(runtime, _put_provider_payload())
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


@pytest.mark.parametrize("broken", ["runtime", "settings", "ocr"])
def test_unconfigured_does_not_swallow_invalid_startup(tmp_path: Path, monkeypatch, broken):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    if broken == "runtime":
        path = runtime._roots.resource_root / "core" / "yichen_llm_workbench" / "config" / "runtime.json"
        atomic_write_json(path, {"not_a_runtime_setting": True})
    elif broken == "settings":
        atomic_write_json(runtime._roots.data_root / "v2_control" / "settings.json", {
            "schema_version": "2.0", "default_main_model_ref": {"not": "a logical model ref"},
        })
    else:
        from core.yichen_llm_workbench.v2 import sidecar_runtime
        monkeypatch.setattr(sidecar_runtime.ManagedOcrProductionOwner, "prepare",
            lambda **_kwargs: (_ for _ in ()).throw(RuntimeError("OCR preparation failed")))
    with pytest.raises((ProductionConfigError, RuntimeError, ValueError)):
        runtime.start()
    assert runtime.terminal_zero_active
    assert not runtime._configuration_only


def test_removed_optional_child_does_not_block_cold_chat_or_grant_a_substitute(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError
    from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
    from ..channel_fixture import fixture_channel_registry, seed_fixture_model_choices
    from ..test_conversation_framework import Host, scope, uid

    runtime, *_ = _runtime(tmp_path, configured=False)
    roots = runtime._roots
    runtime._host_factory = prepare_workbench_v2_production_host
    main = provider_model_option_ref("external_chat", "external_model")
    child = provider_model_option_ref("retired_chat", "old")
    seed_fixture_chat(roots, select=False)
    seed_fixture_chat(roots, channel_id="retired_chat", model_id="old", select=False)
    seed_fixture_model_choices(roots, main, child_refs=(child,))
    registry = fixture_channel_registry(roots)
    registry.apply({"expected_revision": registry.initialize().catalog_revision,
                    "mutation": {"mutation_kind": "remove_channel", "channel_id": "retired_chat"}})
    publish_fixture_channels(runtime, before_start=True)

    framework = Host(tmp_path / "conversation")
    framework.models = (main, child)
    runtime._interactive_framework_factory = lambda **_: framework.owner
    kernels = []
    activate = CurrentTaskProductionKernel._activate

    def capture(kernel):
        activate(kernel)
        kernels.append(kernel)

    monkeypatch.setattr(CurrentTaskProductionKernel, "_activate", capture)
    try:
        runtime.start()
        assert runtime._host.phase is ProductionHostPhase.RUNNING
        kernel, = kernels
        assert kernel.configuration.settings_store.load().allowed_child_model_refs == (child,)
        binding = framework.owner.issue_binding(**scope(framework.create()))
        frozen = kernel.freeze_interactive_turn(binding, None, uid())
        assert frozen.model_option_ref == main
        assert frozen.child_model_refs == () and frozen.child_provider_routes == ()
        with pytest.raises(InteractiveError, match="model_unavailable"):
            kernel.freeze_interactive_turn(binding, child, uid())
    finally:
        runtime.stop()


def test_old_same_id_model_is_dormant_until_explicit_selection_and_survives_restart(tmp_path):
    runtime, _host, *_ = _runtime(tmp_path, configured=False)
    seed_fixture_chat(runtime._roots, select=False)
    publish_fixture_channels(runtime, before_start=True)
    store = WorkbenchV2SettingsStore(runtime._roots.data_root / "v2_control")
    stale = provider_model_option_ref("external_chat", "external_model")
    atomic_write_json(runtime._roots.data_root / "config" / "settings.json", {
        "schema_version": "1.0", "default_chat_route": {"channel_id": "external_chat", "model_id": "external_model"},
    })
    runtime.start()
    try:
        assert _snapshot(runtime)["model_settings"]["default_main_model_ref"] is None
    finally:
        runtime.stop()

    # A predecessor selected the exact same logical ID through its own store.
    # Neither the older apply receipt nor the matching Beichen row grants it.
    legacy_revision = store.load().revision
    legacy_patch = {"default_main_model_ref": stale, "default_approval_model_ref": stale,
                    "role_default_model_refs": {"chat": stale}, "allowed_child_model_refs": [stale]}
    runtime, _host, *_ = _runtime(tmp_path / "legacy-sidecar", configured=False, roots=runtime._roots)
    from core.yichen_llm_workbench.v2.standard_control_port import control_command_id
    from core.yichen_llm_workbench.v2.standard_port_contracts import StandardControlApplyRequest

    old_payload = {"schema_version": "2.0", "operation": "llm.control.apply", "caller_idempotency_key": "original",
                   "expected_settings_revision": legacy_revision, "patch": legacy_patch}
    request = StandardControlApplyRequest.model_validate_json(json.dumps(old_payload))
    command_ref = control_command_id(caller=runtime._control_grant, operation=request.operation,
                                     caller_idempotency_key=request.caller_idempotency_key)
    store.apply_control_patch(legacy_patch, expected_revision=legacy_revision,
                              command_ref=command_ref, request_sha256=canonical_sha256(request),
                              applied_at_unix_ms=10)
    before = store.settings_path.read_bytes()
    runtime.start()
    try:
        assert runtime._host is None
        model_settings = _snapshot(runtime)["model_settings"]
        assert model_settings["default_main_model_ref"] is None
        assert model_settings.get("default_approval_model_ref") is None
        assert model_settings["allowed_child_model_refs"] == [] and model_settings["role_default_model_refs"]["chat"] is None
        assert _call(runtime, "system.health", {}).completed["chat"]["status"] == "unconfigured"
        assert store.settings_path.read_bytes() == before
        assert _apply_settings(runtime, {"active_main_slots": 2}, key="not-a-selection").completed["disposition"] == "applied"
        assert store.load().default_main_model_ref == stale and runtime._host is None
        replay = _call(runtime, "llm.control.apply", old_payload)
        assert replay.completed["disposition"] == "replayed" and runtime._host is None
        picked = _apply_settings(runtime, {"default_main_model_ref": stale}, key="explicit-current-selection")
        assert picked.completed["disposition"] == "applied" and runtime._host is not None
        document = json.loads(store.settings_path.read_bytes())
        assert set(document["canonical_model_choices"]) == {"default_main_model_ref"}
        assert document["settings"]["default_approval_model_ref"] == stale
        assert len(document["apply_receipts"]) == 3
    finally:
        runtime.stop()
    restarted = WorkbenchV2SidecarRuntime(runtime._roots, session_token="s" * 64, host_gateway=SidecarHostGateway(),
        _host_factory=prepare_workbench_v2_production_host, _ocr_task_manager_factory=WorkbenchOcrTaskManager,
        _isolated_test_provider=True)
    publish_fixture_channels(restarted, before_start=True)
    restarted.start()
    try:
        assert restarted._host is not None
        assert restarted._host._assembly.composition.settings_store.load().default_main_model_ref == stale
        assert restarted._approval_model_ref(None, None) is None
    finally:
        restarted.stop()
