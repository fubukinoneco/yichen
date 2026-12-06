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
from core.yichen_llm_workbench.v2.request_failure_diagnostics import (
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
    _request_failure_runtime,
    _runtime,
)


def test_retired_provider_updates_are_denied_without_publishing_secret(tmp_path: Path) -> None:
    runtime, host, *_ = _runtime(tmp_path)
    runtime.start()
    try:
        payload = _put_provider_payload()
        payload["mutation"]["credential_value"] = "private-channel-test-key"
        reply = _call(runtime, payload["operation"], payload)
        assert reply.failure == ("llm.workbench.providers.beichen_managed", False)
        entry = runtime._request_failure_diagnostics.recent(limit=8)[0][0]
        assert entry["error_code"] == reply.failure[0]
        assert entry["issues"] == [] and "private-channel-test-key" not in json.dumps(entry)
        assert runtime._host is host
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


def test_web_and_ocr_setting_rejections_have_safe_domain_diagnostics() -> None:
    runtime = _request_failure_runtime(RecentRequestFailureDiagnostics())
    web = {
        "schema_version": "1.0", "operation": "llm.management.web.apply", "expected_revision": 1,
        "mutation": {"mutation_kind": "set_credential", "expected_credential_generation": 0,
                     "credential_value": "private credential value"},
    }
    assert _call(runtime, web["operation"], web).failure == ("llm.workbench.web.beichen_managed", False)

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
        "llm.workbench.ocr.settings_conflict", "llm.workbench.ocr.request_invalid", "llm.workbench.web.beichen_managed",
    ]
    assert entries[1]["validation_model"] == "OcrSettingsUpdateRequest"
    assert entries[1]["issues"] == [
        {"location": ["expected_revision"], "type": "greater_than"},
        {"location": ["field"], "type": "extra_forbidden"},
    ]
    assert entries[2]["validation_model"] is None and entries[2]["issues"] == []
    assert "private" not in json.dumps(entries)


def test_management_diagnostic_failure_cannot_change_the_rejection() -> None:
    class BrokenDiagnostics:
        def record_management_failure(self, **_kwargs):
            raise RuntimeError("broken diagnostics")

    runtime = _request_failure_runtime(BrokenDiagnostics())
    payload = _put_provider_payload()
    payload["mutation"]["channel"]["models"] = []
    assert _call(runtime, payload["operation"], payload).failure == (
        "llm.workbench.providers.beichen_managed", False,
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
        "llm.workbench.providers.beichen_managed", False,
    )
    assert json.dumps(payload) == before

