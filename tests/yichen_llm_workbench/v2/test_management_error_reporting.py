from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.ocr import WorkbenchOcrError
from core.yichen_llm_workbench.ocr_tasks import OcrSettingsUpdateRequest
from core.yichen_llm_workbench.v2.control_settings import (
    SettingsAuthorityExceeded,
    SettingsModelUnavailable,
    SettingsPatchInvalid,
)
from core.yichen_llm_workbench.v2.contracts import OwnerRef
from core.yichen_llm_workbench.v2.production_host import ProductionHostPhase
from core.yichen_llm_workbench.v2.request_failure_diagnostics import (
    MANAGEMENT_DIAGNOSTIC_FIELDS,
    RecentRequestFailureDiagnostics,
)
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.standard_control_port import ControlCommandService
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    CONTROL_SETTINGS_WRITE_AUTHORITY,
    ControlDisclosureClass,
    ControlTaskScope,
    StandardControlApplyRequest,
    StandardControlCallerGrant,
)
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import (
    _Responder,
    _call,
    _put_provider_payload,
    _request,
    _request_failure_query,
    _request_failure_runtime,
    _runtime,
    _seed_provider_catalog,
)


@pytest.mark.parametrize(
    ("updates", "reason"),
    [
        ({"models": []}, "models_required"),
        ({"models": [{"model_id": "", "provider_model": "x", "operations": ["chat"]}]}, "model_invalid"),
        ({"models": [{"model_id": "x", "provider_model": "", "operations": ["chat"]}]}, "model_invalid"),
        ({"base_url": "ftp://private-endpoint.invalid"}, "base_url_invalid"),
        ({"base_url": "https://private.invalid/?token=private-url-value"}, "base_url_invalid"),
        ({"base_url": "http://private.invalid", "auth_kind": "bearer"}, "base_url_insecure"),
        ({"adapter": "private_unsupported_adapter"}, "adapter_unsupported"),
        ({"max_concurrent": 0}, "concurrency_invalid"),
        ({"auth_kind": "private_auth_kind"}, "authentication_invalid"),
        ({"headers": {"Authorization": "private-header-value"}}, "channel_invalid"),
        ({"native_web_search_enabled": True}, "channel_invalid"),
    ],
)
def test_provider_schema_rejection_has_a_safe_specific_reason(updates, reason) -> None:
    diagnostics = RecentRequestFailureDiagnostics(wall_clock=lambda: 10, monotonic_clock=lambda: 20)
    runtime = _request_failure_runtime(diagnostics)
    payload = _put_provider_payload()
    payload["mutation"]["channel"].update(updates)

    response = _call(runtime, payload["operation"], payload)

    code = "llm.workbench.providers." + reason
    assert response.failure == (code, False)
    query = _request_failure_query(runtime)
    entries = query.completed["failures"]
    assert len(entries) == 1
    entry = entries[0]
    assert entry["operation"] == payload["operation"]
    assert entry["error_code"] == code
    assert entry["exception_type"] == "ValidationError"
    assert entry["validation_model"] == "ProviderCatalogApplyRequest"
    assert len(entry["trace_ref"]) == 20
    assert entry["issues"]
    assert not any(value in json.dumps(entry) for value in (
        "private-endpoint", "private-url-value", "private-header-value", "private_unsupported_adapter",
        "private_auth_kind", "http://", "https://", "ftp://",
    ))
    if "models" in updates:
        assert entry["issues"][0]["location"] == ["mutation", "channel", "models", 0, "model_id"] or (
            entry["issues"][0]["location"] in (["mutation", "channel"], ["mutation", "channel", "models", 0, "provider_model"])
        )


def test_nested_model_fields_remain_specific_and_unknown_keys_are_redacted() -> None:
    diagnostics = RecentRequestFailureDiagnostics(wall_clock=lambda: 10, monotonic_clock=lambda: 20)
    runtime = _request_failure_runtime(diagnostics)
    payload = _put_provider_payload()
    channel = payload["mutation"]["channel"]
    channel["models"][0]["model_id"] = ""
    channel["models"][0]["private-model-key"] = "private-model-value"
    channel["options"] = {"private-options-key": "private-options-value"}

    response = _call(runtime, payload["operation"], payload)

    assert response.failure == ("llm.workbench.providers.model_invalid", False)
    entry = diagnostics.recent(limit=8)[0][0]
    assert entry["issues"] == [
        {"location": ["mutation", "channel", "models", 0, "model_id"], "type": "string_too_short"},
        {"location": ["mutation", "channel", "models", 0, "field"], "type": "extra_forbidden"},
    ]
    assert all(part in MANAGEMENT_DIAGNOSTIC_FIELDS for issue in entry["issues"]
               for part in issue["location"] if isinstance(part, str))
    assert "private-" not in json.dumps(entry)


def test_duplicate_models_and_invalid_model_defaults_are_classified() -> None:
    runtime = _request_failure_runtime(RecentRequestFailureDiagnostics())
    payload = _put_provider_payload()
    models = payload["mutation"]["channel"]["models"]
    models.append(dict(models[0]))
    assert _call(runtime, payload["operation"], payload).failure == (
        "llm.workbench.providers.models_duplicate", False,
    )
    models.pop()
    models[0]["default_parameters"] = {"temperature": 3}
    assert _call(runtime, payload["operation"], payload).failure == (
        "llm.workbench.providers.model_invalid", False,
    )


def test_disabled_empty_model_draft_can_be_saved_but_cannot_be_enabled(tmp_path: Path) -> None:
    runtime, host, _tasks, _controls, _assembly = _runtime(tmp_path)
    _seed_provider_catalog(runtime)
    runtime.start()
    payload = _put_provider_payload()
    payload["mutation"]["channel"].update({"enabled": False, "models": []})
    try:
        saved = _call(runtime, payload["operation"], payload)
        assert saved.failure is None
        assert saved.completed["catalog"]["snapshot"]["catalog_revision"] == 2
        catalog_path = runtime._roots.data_root / "v2_control" / "channels.json"
        before = catalog_path.read_bytes()
        enable = {
            "schema_version": "2.0", "operation": payload["operation"],
            "caller_idempotency_key": "enable-empty", "expected_revision": 2,
            "mutation": {"mutation_kind": "set_enabled", "channel_id": "backup_chat", "enabled": True},
        }
        assert _call(runtime, enable["operation"], enable).failure == (
            "llm.workbench.providers.models_required", False,
        )
        assert catalog_path.read_bytes() == before
        assert host.phase is ProductionHostPhase.RUNNING
    finally:
        runtime.stop()


@pytest.mark.parametrize("reason", [
    "auth_kind_immutable", "system_managed", "channel_not_found", "receipt_capacity_exhausted",
    "credential_not_supported", "credential_required",
])
def test_provider_business_rejections_preserve_the_catalog(tmp_path: Path, monkeypatch, reason) -> None:
    runtime, _host, _tasks, _controls, _assembly = _runtime(tmp_path)
    _seed_provider_catalog(runtime)
    runtime.start()
    payload = _put_provider_payload()
    payload["mutation"]["channel"]["enabled"] = False
    if reason == "credential_required":
        payload["mutation"]["channel"]["auth_kind"] = "bearer"
    try:
        assert _call(runtime, payload["operation"], payload).failure is None
        payload["expected_revision"] = 2
        payload["caller_idempotency_key"] = "rejected-" + reason
        if reason == "auth_kind_immutable":
            payload["mutation"]["channel"]["auth_kind"] = "bearer"
        elif reason == "system_managed":
            payload["mutation"] = {"mutation_kind": "set_enabled", "channel_id": "yichen_local", "enabled": False}
        elif reason == "channel_not_found":
            payload["mutation"] = {"mutation_kind": "remove_channel", "channel_id": "private-unknown-channel"}
        elif reason == "receipt_capacity_exhausted":
            monkeypatch.setattr("core.yichen_llm_workbench.v2.provider_management.MAX_PROVIDER_CATALOG_RECEIPTS", 0)
        elif reason == "credential_not_supported":
            payload["mutation"] = {
                "mutation_kind": "set_credential", "channel_id": "backup_chat",
                "expected_credential_generation": 0, "credential_value": "private-credential-value",
            }
        else:
            payload["mutation"] = {"mutation_kind": "set_enabled", "channel_id": "backup_chat", "enabled": True}
        catalog_path = runtime._roots.data_root / "v2_control" / "channels.json"
        before = catalog_path.read_bytes()
        response = _call(runtime, payload["operation"], payload)
        assert response.failure == ("llm.workbench.providers." + reason, False)
        assert catalog_path.read_bytes() == before
        entry = runtime._request_failure_diagnostics.recent(limit=8)[0][0]
        assert entry["error_code"] == response.failure[0]
        assert entry["exception_type"] == "ProviderManagementError"
        assert "private-" not in json.dumps(entry)
    finally:
        runtime.stop()


@pytest.mark.parametrize("store_failed", [False, True])
def test_invalid_credential_and_failed_store_are_not_conflated(tmp_path: Path, monkeypatch, store_failed) -> None:
    from core.yichen_llm_workbench.v2.credential_store import CredentialStoreError

    runtime, _host, _tasks, _controls, _assembly = _runtime(tmp_path)
    _seed_provider_catalog(runtime)
    runtime.start()
    payload = _put_provider_payload()
    payload["mutation"]["channel"].update({"auth_kind": "bearer", "enabled": False})
    try:
        assert _call(runtime, payload["operation"], payload).failure is None
        payload["expected_revision"] = 2
        payload["caller_idempotency_key"] = "credential-rejection"
        payload["mutation"].update({
            "credential_action": "set", "expected_credential_generation": 0,
            "credential_value": "private-valid-credential" if store_failed else "private invalid credential",
        })
        if store_failed:
            def fail_preview(_channel_id, _value):
                raise CredentialStoreError("private-store-failure")
            monkeypatch.setattr(runtime._provider_catalog_authority.credential_store, "preview_channel_secret", fail_preview)
        catalog_path = runtime._roots.data_root / "v2_control" / "channels.json"
        before = catalog_path.read_bytes()
        reason = "unavailable" if store_failed else "credential_invalid"
        response = _call(runtime, payload["operation"], payload)
        assert response.failure == ("llm.workbench.providers." + reason, store_failed)
        assert catalog_path.read_bytes() == before
        entry = runtime._request_failure_diagnostics.recent(limit=8)[0][0]
        assert entry["error_code"] == response.failure[0]
        assert "private" not in json.dumps(entry)
    finally:
        runtime.stop()


@pytest.mark.parametrize(("error_type", "code"), [
    (SettingsPatchInvalid, "settings_patch_invalid"),
    (SettingsModelUnavailable, "settings_model_unavailable"),
    (SettingsAuthorityExceeded, "settings_authority_exceeded"),
])
def test_settings_typed_rejection_stays_a_completed_rejected_response(error_type, code) -> None:
    def reject(*_args, **_kwargs):
        raise error_type("private-input-message")

    service = ControlCommandService(
        control_settings=SimpleNamespace(
            apply_control=reject,
            snapshot=lambda: SimpleNamespace(settings=SimpleNamespace(revision=1)),
        ),
        task_store=object(), final_store=object(), lifecycle=object(), budget=object(), scheduler=object(),
        provider_health=lambda: {}, clock=lambda: 10,
    )
    caller = StandardControlCallerGrant(
        owner=OwnerRef(owner_namespace="current-person", owner_id="settings-person"),
        caller_ref="control:settings-test", authentication_context_ref="auth:settings-test",
        authenticated=True, disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
        task_scope=ControlTaskScope.OWNER, authority_refs=(CONTROL_SETTINGS_WRITE_AUTHORITY,),
    )
    payload = {
        "schema_version": "2.0", "operation": "llm.control.apply",
        "caller_idempotency_key": "typed-rejection", "expected_settings_revision": 1,
        "patch": {"child_slots_per_main": 0},
    }
    request = StandardControlApplyRequest.model_validate_json(json.dumps(payload))
    result = service._apply(request, caller=caller)
    assert result.disposition.value == "rejected"
    assert result.error.code == code
    assert "private-input-message" not in result.model_dump_json()

    runtime = _request_failure_runtime(RecentRequestFailureDiagnostics())
    runtime._browser_transport = None
    responder = _Responder()
    runtime._complete_standard_call(responder, lambda: result, diagnostic_request=_request(payload["operation"], payload))
    assert responder.failure is None
    assert responder.completed["disposition"] == "rejected"
    assert responder.completed["error"]["code"] == code
    entry = runtime._request_failure_diagnostics.recent(limit=8)[0][0]
    assert entry["error_code"] == code
    assert entry["exception_type"] == "UnknownError"
    assert entry["issues"] == []


def test_web_saved_settings_are_not_reported_as_an_unsaved_rebuild_failure(tmp_path: Path) -> None:
    runtime, host, _tasks, _controls, _assembly = _runtime(tmp_path)
    runtime.start()

    def fail_replacement(**_kwargs):
        raise RuntimeError("private-rebuild-message")

    runtime._host_factory = fail_replacement
    payload = {
        "schema_version": "1.0", "operation": "llm.management.web.apply", "expected_revision": 1,
        "mutation": {
            "mutation_kind": "replace_policy", "backend": "local_no_api", "default_limit": 9,
            "default_region": "cn-zh", "default_safesearch": "moderate", "default_time_range": None,
            "request_timeout_seconds": 15,
        },
    }
    response = _call(runtime, payload["operation"], payload)

    assert response.failure == ("llm.workbench.web.persisted_rebuild_failed", True)
    persisted = runtime._web_management_authority.freeze_snapshot()
    assert persisted.revision == 2
    assert persisted.default_limit == 9
    assert host.phase is ProductionHostPhase.RETIRED
    entry = runtime._request_failure_diagnostics.recent(limit=8)[0][0]
    assert entry["error_code"] == response.failure[0]
    assert "private-rebuild-message" not in json.dumps(entry)
    runtime.stop()


def test_web_and_ocr_setting_rejections_have_safe_domain_diagnostics() -> None:
    runtime = _request_failure_runtime(RecentRequestFailureDiagnostics())
    web = {
        "schema_version": "1.0", "operation": "llm.management.web.apply", "expected_revision": 1,
        "mutation": {"mutation_kind": "set_credential", "expected_credential_generation": 0,
                     "credential_value": "private credential value"},
    }
    assert _call(runtime, web["operation"], web).failure == ("llm.workbench.web.request_invalid", False)

    def reject_settings(payload):
        OcrSettingsUpdateRequest.model_validate(payload)
        raise WorkbenchOcrError("llm.workbench.ocr.settings_conflict")

    runtime._ocr_tasks = SimpleNamespace(
        catalog=lambda _payload: {}, start_task=lambda _payload: {}, status=lambda _payload: {},
        list_recent=lambda _payload: {}, cancel=lambda _payload: {}, result=lambda _payload: {},
        update_policy=lambda _payload: {}, settings_snapshot=lambda: {}, update_settings=reject_settings,
    )
    invalid = {"expected_revision": 0, "enabled": True, "private-field-key": "private-field-value"}
    assert _call(runtime, "llm.ocr.settings.update", invalid).failure == ("llm.workbench.ocr.request_invalid", False)
    valid = {"expected_revision": 1, "enabled": True}
    assert _call(runtime, "llm.ocr.settings.update", valid).failure == ("llm.workbench.ocr.settings_conflict", True)
    entries = runtime._request_failure_diagnostics.recent(limit=8)[0]
    assert [entry["error_code"] for entry in entries] == [
        "llm.workbench.ocr.settings_conflict", "llm.workbench.ocr.request_invalid", "llm.workbench.web.request_invalid",
    ]
    assert entries[1]["validation_model"] == "OcrSettingsUpdateRequest"
    assert entries[1]["issues"] == [
        {"location": ["expected_revision"], "type": "greater_than"},
        {"location": ["field"], "type": "extra_forbidden"},
    ]
    assert entries[2]["validation_model"] == "DesktopWebManagementApplyRequest"
    assert "private" not in json.dumps(entries)


def test_management_diagnostic_failure_cannot_change_the_rejection() -> None:
    class BrokenDiagnostics:
        def record_management_failure(self, **_kwargs):
            raise RuntimeError("broken diagnostics")

    runtime = _request_failure_runtime(BrokenDiagnostics())
    payload = _put_provider_payload()
    payload["mutation"]["channel"]["models"] = []
    assert _call(runtime, payload["operation"], payload).failure == (
        "llm.workbench.providers.models_required", False,
    )


def test_management_diagnostic_never_publishes_an_unrecognized_error_code() -> None:
    diagnostics = RecentRequestFailureDiagnostics()
    diagnostics.record_management_failure(
        trace={"trace_id": "1" * 32}, operation="llm.management.providers.apply",
        error_code="llm.workbench.providers.private_secret_token",
        error=ValueError("private-error-message"),
    )
    entry = diagnostics.recent(limit=8)[0][0]
    assert entry["error_code"] == "llm.workbench.operation_failed"
    assert "private" not in json.dumps(entry)


def test_schema_error_capture_does_not_mutate_the_channel_payload() -> None:
    payload = _put_provider_payload()
    payload["mutation"]["channel"]["models"] = []
    before = json.dumps(payload)
    runtime = object.__new__(WorkbenchV2SidecarRuntime)
    runtime._request_failure_diagnostics = RecentRequestFailureDiagnostics()
    assert _call(runtime, payload["operation"], payload).failure == (
        "llm.workbench.providers.models_required", False,
    )
    assert json.dumps(payload) == before

