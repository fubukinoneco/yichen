"""U49 native-session adapter; synthetic peer, no model or business owner."""
import copy
import io
import json
from pathlib import Path

import pytest

from core.yichen_llm_workbench.sidecar_protocol import SIDECAR_PROTOCOL_VERSION, SidecarProtocolServer
from core.yichen_llm_workbench.v2.contracts import TaskOriginKind
from core.yichen_llm_workbench.v2.sidecar_runtime import SIDECAR_MODULE_TASK_PORT_REF, _SidecarModuleOriginAuthority
from core.yichen_llm_workbench.v2.task_tool_prepare import prepare_module_private_tools
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime
from tests.yichen_llm_workbench.v2.test_task_tool_prepare import declaration, caller as component_caller


def native_registration(**overrides):
    return {"scope_ref": "module-scope:review-a", "auth_epoch": "native-epoch-a",
        "person_id": "person-a", "native_principal_id": "principal-a", "workspace_id": "workspace-a",
        "module_id": "test.module", "module_version": "test-version", "declaration_ref": "test.module.review.v1",
        "owner_instance_ref": "test-review:pending-a", "native_runtime_instance_ref": "native-runtime-a:1",
        "feature_slices": ["llm.task.submit", "llm.task.get", "llm.task.list", "llm.task.cancel",
            "llm.task.terminal_report.pull", "llm.task.terminal_report.ack"],
        "task_type_ids": ["test.module.review.v1"], "private_tools": declaration(), **overrides}


def register(authority, **overrides):
    receipt = authority.register(native_registration(**overrides))
    return {key: receipt[key] for key in ("scope_ref", "grant_ref")}


def submit_scope(scope):
    return {**scope, "task_type_id": "test.module.review.v1"}


def test_module_origin_requires_a_registered_native_session_and_has_no_bootstrap_grant():
    authority = _SidecarModuleOriginAuthority("native-private-session-a")
    with pytest.raises(ValueError):
        authority.grant(native_registration(), feature_slice="llm.task.submit")
    scope = register(authority)
    grant = authority.grant(submit_scope(scope), feature_slice="llm.task.submit")
    assert grant.origin.origin_kind is TaskOriginKind.MODULE
    assert grant.origin.owner.owner_namespace == "desktop.module"
    assert grant.allowed_task_port_refs == (SIDECAR_MODULE_TASK_PORT_REF,)
    assert grant.producer_binding is None and grant.remote_provenance is None
    assert authority.authenticate(grant.origin) == grant.origin
    for change in ({"scope_ref": "module-scope:unknown"}, {"grant_ref": "module-grant:" + "0" * 64},
            {"module_id": "test.forged"}, {"authorized": True}):
        with pytest.raises(ValueError):
            authority.grant({**submit_scope(scope), **change}, feature_slice="llm.task.submit")
    restarted = _SidecarModuleOriginAuthority("native-private-session-b")
    with pytest.raises(ValueError):
        restarted.grant(submit_scope(scope), feature_slice="llm.task.submit")
    with pytest.raises(ValueError):
        restarted.authenticate(grant.origin)


@pytest.mark.parametrize("field,value", [("person_id", "person-b"), ("module_id", "test.other"),
    ("workspace_id", "workspace-b"), ("owner_instance_ref", "test-review:pending-b")])
def test_module_session_capability_cannot_be_combined_with_another_owner(field, value):
    authority = _SidecarModuleOriginAuthority("native-private-session")
    first = register(authority)
    other = register(authority, scope_ref="module-scope:other", **{field: value})
    with pytest.raises(ValueError):
        authority.grant(submit_scope({**other, "grant_ref": first["grant_ref"]}), feature_slice="llm.task.submit")
    assert authority.grant(submit_scope(first), feature_slice="llm.task.submit").origin != (
        authority.grant(submit_scope(other), feature_slice="llm.task.submit").origin)


def test_new_scope_and_epoch_do_not_inherit_old_task_identity_or_old_credentials():
    authority = _SidecarModuleOriginAuthority("native-private-session")
    old = register(authority)
    old_origin = authority.grant(submit_scope(old), feature_slice="llm.task.submit").origin
    new = register(authority, scope_ref="module-scope:new", auth_epoch="native-epoch-b")
    with pytest.raises(ValueError):
        authority.grant(submit_scope(old), feature_slice="llm.task.submit")
    with pytest.raises(ValueError):
        register(authority)
    assert old_origin.caller_ref != authority.grant(submit_scope(new), feature_slice="llm.task.submit").origin.caller_ref


def test_declared_operation_type_and_registration_metadata_cannot_be_extended():
    authority = _SidecarModuleOriginAuthority("native-private-session")
    readonly = register(authority, feature_slices=["llm.task.get"])
    assert authority.grant(readonly, feature_slice="llm.task.get")
    for feature in ("llm.task.submit", "llm.control.apply"):
        with pytest.raises(ValueError):
            authority.grant(submit_scope(readonly), feature_slice=feature)
    with pytest.raises(ValueError):
        authority.grant(submit_scope(readonly), feature_slice="llm.task.get")
    submitter = register(authority, scope_ref="module-scope:submit")
    for task_type in (None, "test.other.v1"):
        with pytest.raises(ValueError):
            authority.grant({**submitter, "task_type_id": task_type}, feature_slice="llm.task.submit")
    with pytest.raises(ValueError):
        authority.register(native_registration(scope_ref="module-scope:submit", module_version="forged"))


def test_module_factory_uses_original_profiles_and_rejects_a_component_grant():
    authority = _SidecarModuleOriginAuthority("native-private-session")
    scope = register(authority)
    caller = authority.grant(submit_scope(scope), feature_slice="llm.task.submit")
    prepared = prepare_module_private_tools(caller=caller, module_id="test.module", module_version="test-version",
        declaration_ref="test.module.review.v1", declaration=declaration())
    package = prepared.packages[0]
    assert package.manifest.owner_module == "test.module"
    assert package.binding.delivery_profile == "json_only" and not package.binding.canonical_binary_ingest
    assert package.profiles[0].reservation.model_retries == 0
    with pytest.raises(ValueError):
        prepare_module_private_tools(caller=component_caller(), module_id="test.module", module_version="test-version",
            declaration_ref="test.module.review.v1", declaration=declaration())


def test_module_prepare_uses_only_the_registered_owner_declaration_without_task_admission(tmp_path):
    runtime, host, calls, _, assembly = _runtime(tmp_path, validate_task=True)
    runtime.start()
    try:
        receipt = _call(runtime, "module.llm_workbench.grant.register", {"schema_version": "1.0", "scope": native_registration()})
        assert receipt.failure is None
        scope = {key: receipt.completed[key] for key in ("scope_ref", "grant_ref")}
        response = _call(runtime, "module.llm_workbench.private_tools.prepare", {"caller_scope": submit_scope(scope)})
        assert response.failure is None and response.completed["packages"][0]["manifest"]["owner_module"] == "test.module"
        grant = runtime._module_origin_authority.grant(submit_scope(scope), feature_slice="llm.task.submit")
        assert assembly["trusted_host_origin_authenticator"].authenticate(grant.origin) == grant.origin
        assert calls == [] and host.trusted_task_calls == []
        forged = _call(runtime, "module.llm_workbench.private_tools.prepare", {"caller_scope": submit_scope(scope), "declaration": declaration()})
        assert forged.failure == ("llm.workbench.request_invalid", False)
        assert "grant_ref" not in json.dumps(response.completed)
    finally:
        runtime.stop()


@pytest.mark.parametrize("operation,body", [
    ("submit", {"caller_idempotency_key": "new-review", "external_task_ref": None,
        "goal": "Review a bounded owner snapshot", "acceptance_contract": {
            "summary": "Review the selected snapshot", "criteria": ["Return a bounded review"]},
        "context": {}, "business_input": {}, "asset_bindings": [], "task_port_ref": SIDECAR_MODULE_TASK_PORT_REF}),
    ("get", {"execution_ref": "task:" + "a" * 64}),
    ("list", {"lifecycle_states": [], "terminal_dispositions": [], "limit": 50, "cursor": None}),
    ("cancel", {"caller_idempotency_key": "cancel", "execution_ref": "task:" + "a" * 64, "reason": "User request"}),
    ("terminal-report.pull", {"execution_ref": None, "limit": 50}),
    ("terminal-report.ack", {"caller_idempotency_key": "ack", "report_ref": "terminal-report:" + "a" * 64,
        "disposition": "accepted", "reason": None}),
])
def test_native_module_six_operations_use_the_original_standard_parser_and_dispatch(tmp_path, operation, body):
    runtime, host, calls, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    try:
        receipt = _call(runtime, "module.llm_workbench.grant.register", {"schema_version": "1.0", "scope": native_registration()})
        scope = {key: receipt.completed[key] for key in ("scope_ref", "grant_ref")}
        task = {"schema_version": "2.0", "operation": "llm.task." + operation, **copy.deepcopy(body)}
        response = _call(runtime, "module.llm_workbench.task." + operation,
            {"caller_scope": submit_scope(scope) if operation == "submit" else scope, "task": task})
        assert response.failure is None and calls == [task] and len(host.trusted_task_calls) == 1
        assert host.trusted_task_calls[0][0].origin.origin_kind is TaskOriginKind.MODULE
        assert "grant_ref" not in json.dumps(response.completed)
        if operation == "submit":
            # This original fixture deliberately returns only operation/schema.
            # Observing that incomplete reply must not replace its response or
            # pretend the original admission is proven safe to discard.
            assert runtime._module_origin_authority._scopes[scope["scope_ref"]][3].requests
            probes = probe_host(host, admission="unknown")
            assert release_scope(runtime, scope).completed["released"] is False
            assert [payload["operation"] for _, payload in probes] == ["llm.task.admission-status"]
    finally:
        runtime.stop()


@pytest.mark.parametrize("token", [None, "x" * 64])
def test_forged_registration_never_reaches_a_handler_without_the_native_stdio_token(token):
    calls = []
    def handler(request, responder, cancelled):
        calls.append(request.operation)
        responder.complete({})
    frames = [] if token is None else [{"type": "hello", "protocol_version": SIDECAR_PROTOCOL_VERSION, "session_token": token}]
    frames.append({"type": "request", "protocol_version": SIDECAR_PROTOCOL_VERSION, "request_id": "forged-register",
        "operation": "module.llm_workbench.grant.register", "trace": {"trace_id": "1" * 32, "span_id": "2" * 16},
        "payload": {"schema_version": "1.0", "scope": native_registration()}, "max_output_bytes": 4096})
    output = io.BytesIO()
    SidecarProtocolServer(handler).serve(io.BytesIO(b"".join((json.dumps(item) + "\n").encode() for item in frames)), output, "s" * 64)
    assert calls == [] and b"authentication" in output.getvalue()


def test_native_typed_registration_has_no_ui_remote_component_entry_or_cold_task_loop():
    root = Path(__file__).resolve().parents[3]
    native = (root / "apps/yichen-desktop/src-tauri/src/module_llm_workbench.rs").read_text(encoding="utf-8")
    bridge = (root / "apps/yichen-desktop/src-tauri/src/llm_workbench.rs").read_text(encoding="utf-8")
    remote = (root / "apps/yichen-desktop/src-tauri/src/remote_component_task_scope.rs").read_text(encoding="utf-8")
    assert "fn register_module_grant_locked(" in bridge and "pub(crate) fn register_module_grant_locked(" not in bridge
    assert "grant.ensure_current(identity, operation, task_type_id)?" in bridge
    assert "with_native_session_grant" in bridge and "module_session_changed" in native
    assert "module.llm_workbench.grant.register" not in native + remote
    assert "module_llm_workbench_grant_register" not in native + bridge
    assert "Deserialize" not in native[native.index("#[derive(Clone)]\npub(crate) struct AuthorizedModuleWorkbenchScope"):native.index("impl AuthorizedModuleWorkbenchScope")]
    assert "start_terminal_reconciler" not in native and "admission-status" not in native


def release_scope(runtime, scope, loan_refs=None):
    return _call(runtime, "module.llm_workbench.grant.release", {
        "caller_scope": scope, "loan_refs": [] if loan_refs is None else loan_refs})


def probe_host(host, *, tasks=(), reports=(), admission="unknown", fail=False):
    from core.yichen_llm_workbench.v2.standard_port_contracts import (
        StandardTaskListResponse, StandardTaskTerminalReportPullResponse, StandardPortError,
    )
    from core.yichen_llm_workbench.v2.task_runtime_admission import CurrentTaskAdmissionStatusResponse
    calls = []
    def dispatch(*, caller, payload):
        calls.append((caller, copy.deepcopy(payload)))
        if fail:
            raise RuntimeError("probe unavailable")
        if payload["operation"] == "llm.task.list":
            return StandardTaskListResponse(tasks=tuple(tasks), next_cursor=None)
        if payload["operation"] == "llm.task.terminal-report.pull":
            return StandardTaskTerminalReportPullResponse(reports=tuple(reports))
        if payload["operation"] == "llm.task.admission-status":
            return CurrentTaskAdmissionStatusResponse(caller_idempotency_key=payload["caller_idempotency_key"],
                task_port_ref=payload["task_port_ref"], execution_ref="task:" + "a" * 64, state=admission,
                worker_submitted=True if admission == "current" else None,
                dispatch_phase="submitted" if admission == "current" else "unknown",
                error=None if admission == "current" else StandardPortError(code="task_admission_unknown", message="Unconfirmed", retryable=False))
        raise AssertionError("release dispatched a non-read operation")
    host.dispatch_trusted_host_task = dispatch
    return calls


def release_display():
    from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
    from core.yichen_llm_workbench.v2.standard_port_contracts import StandardTaskDisplaySnapshot
    return StandardTaskDisplaySnapshot(display_locale=DisplayLanguage.EN,
        display_name="Module test", display_title="Bounded review")


def active_summary():
    from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState, TaskPhase
    from core.yichen_llm_workbench.v2.standard_port_contracts import StandardTaskSummary
    return StandardTaskSummary(execution_ref="task:" + "a" * 64, task_port_ref=SIDECAR_MODULE_TASK_PORT_REF,
        lifecycle_state=TaskLifecycleState.ACTIVE, phase=TaskPhase.INITIALIZING, terminal_disposition=None,
        display=release_display(), created_at_unix_ms=1, updated_at_unix_ms=1)


def pending_report():
    from core.yichen_llm_workbench.v2.contracts import canonical_sha256
    from core.yichen_llm_workbench.v2.terminal_reports import TerminalReport
    values = {"schema_version": "terminal-report.v1", "report_ref": "terminal-report:" + "a" * 64,
        "execution_ref": "task:" + "a" * 64, "external_task_ref": None, "task_port_ref": SIDECAR_MODULE_TASK_PORT_REF,
        "result_summary": "Reviewed", "terminal_disposition": "completed", "finalized_at_unix_ms": 2,
        "acceptance_coverage_verified": True, "required_evidence_committed": True, "structured_self_review_committed": True,
        "artifacts": [], "artifact_count": 0, "artifacts_truncated": False,
        "errors": [], "error_count": 0, "errors_truncated": False, "final_record_sha256": "b" * 64}
    return TerminalReport.model_validate_json(json.dumps({**values, "report_sha256": canonical_sha256(values)}))


def original_submit(key):
    return {"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": key,
        "task_port_ref": SIDECAR_MODULE_TASK_PORT_REF, "goal": "Review the selected owner snapshot",
        "acceptance_contract": {"summary": "Review", "criteria": ["Return a bounded review"]}}


def completed_contract_host(host):
    """Typed Workbench reply double; no provider, model or scheduler executes."""
    from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState, TaskSubmitDisposition
    from core.yichen_llm_workbench.v2.standard_port_contracts import (
        StandardTaskSubmitResponse, StandardTaskListResponse, StandardTaskTerminalReportPullResponse,
        StandardTaskTerminalReportAckResponse, TerminalReportAckDisposition,
    )
    calls = []
    def dispatch(*, caller, payload):
        calls.append((caller, copy.deepcopy(payload)))
        if payload["operation"] == "llm.task.submit":
            return StandardTaskSubmitResponse(caller_idempotency_key=payload["caller_idempotency_key"],
                task_port_ref=SIDECAR_MODULE_TASK_PORT_REF, disposition=TaskSubmitDisposition.ADMITTED,
                admitted=True, retryable=False, execution_ref="task:" + "a" * 64,
                lifecycle_state=TaskLifecycleState.QUEUED, display=release_display(), error=None)
        if payload["operation"] == "llm.task.terminal-report.ack":
            return StandardTaskTerminalReportAckResponse(caller_idempotency_key=payload["caller_idempotency_key"],
                report_ref=payload["report_ref"], disposition=TerminalReportAckDisposition.ACCEPTED,
                acknowledged=True, acknowledged_at_unix_ms=2, error=None)
        if payload["operation"] == "llm.task.list":
            return StandardTaskListResponse(tasks=(), next_cursor=None)
        if payload["operation"] == "llm.task.terminal-report.pull":
            return StandardTaskTerminalReportPullResponse(reports=())
        raise AssertionError("a known original reply must not trigger admission recovery")
    host.dispatch_trusted_host_task = dispatch
    return calls


def test_more_than_512_sequential_healthy_release_cycles_do_not_accumulate_authority(tmp_path):
    runtime, host, _, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    calls = completed_contract_host(host)
    try:
        for index in range(600):
            scope = register(runtime._module_origin_authority, scope_ref=f"module-scope:cycle-{index}")
            accepted = _call(runtime, "module.llm_workbench.task.submit", {
                "caller_scope": submit_scope(scope), "task": original_submit(f"review-{index}")})
            assert accepted.failure is None and accepted.completed["admitted"]
            acknowledged = _call(runtime, "module.llm_workbench.task.terminal-report.ack", {
                "caller_scope": scope, "task": {"schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
                    "caller_idempotency_key": f"ack-{index}", "report_ref": "terminal-report:" + "a" * 64,
                    "disposition": "accepted"}})
            assert acknowledged.failure is None and acknowledged.completed["acknowledged"]
            outcome = release_scope(runtime, scope)
            assert outcome.failure is None and outcome.completed["released"] is True
            assert runtime._module_origin_authority._scopes == {}
        assert len(calls) == 2400
        assert {payload["operation"] for _, payload in calls} == {
            "llm.task.submit", "llm.task.terminal-report.ack", "llm.task.list", "llm.task.terminal-report.pull"}
    finally:
        runtime.stop()


@pytest.mark.parametrize("kind", ["active", "unacked", "probe_unknown"])
def test_release_never_retires_an_active_unacked_or_unknown_scope(tmp_path, kind):
    runtime, host, _, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    scope = register(runtime._module_origin_authority)
    calls = probe_host(host, tasks=(active_summary(),) if kind == "active" else (),
        reports=(pending_report(),) if kind == "unacked" else (), fail=kind == "probe_unknown")
    try:
        assert release_scope(runtime, scope).completed["released"] is False
        assert runtime._module_origin_authority.grant(submit_scope(scope), feature_slice="llm.task.submit")
        assert all(payload["operation"] not in {"llm.task.submit", "llm.task.terminal-report.ack"} for _, payload in calls)
    finally:
        runtime.stop()


@pytest.mark.parametrize("admission", ["unknown", "unavailable", "not_found", "historical", "current"])
def test_unpublished_original_admission_is_not_cleared_by_an_empty_task_list(tmp_path, admission):
    runtime, host, _, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    scope = register(runtime._module_origin_authority)
    from core.yichen_llm_workbench.v2.standard_port_contracts import StandardPortProtocolError, StandardPortError
    def unconfirmed(*, caller, payload):
        raise StandardPortProtocolError(StandardPortError(code="task_admission_unknown", message="Unpublished admission", retryable=False))
    host.dispatch_trusted_host_task = unconfirmed
    accepted = _call(runtime, "module.llm_workbench.task.submit", {
        "caller_scope": submit_scope(scope), "task": original_submit("original-key")})
    assert accepted.failure is not None
    assert runtime._module_origin_authority._scopes[scope["scope_ref"]][3].requests
    calls = probe_host(host, admission=admission)
    try:
        outcome = release_scope(runtime, scope)
        assert outcome.failure is None and outcome.completed["released"] is (admission == "current")
        assert calls[0][1]["operation"] == "llm.task.admission-status"
        assert calls[0][1]["caller_idempotency_key"] == "original-key"
        assert calls[0][0].origin.caller_ref.startswith("caller:module:")
        assert not any(payload["operation"] in {"llm.task.submit", "llm.task.terminal-report.ack"} for _, payload in calls)
    finally:
        runtime.stop()


@pytest.mark.parametrize("ack_lost", [False, True])
def test_release_requires_original_attachment_ack_and_prepared_loan_is_not_absence_proof(tmp_path, ack_lost):
    from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
    from core.yichen_llm_workbench.v2.tools.generic_package_host import GenericPackageHostError
    from core.yichen_llm_workbench.v2.task_tool_transport import build_sidecar_task_tool_attachment
    from tests.yichen_llm_workbench.v2.test_task_tool_transport import Gateway, native_loan, submit
    runtime, host, _, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    scope = register(runtime._module_origin_authority)
    caller = runtime._module_origin_authority.grant(submit_scope(scope), feature_slice="llm.task.submit")
    loan = native_loan()
    gateway = Gateway(SidecarHostGatewayError("release_ack_lost") if ack_lost else {"released": True, "loan_id": loan.loan_id})
    attachment = build_sidecar_task_tool_attachment(gateway=gateway,
        native_loan=loan, caller=caller, request=submit(caller))
    runtime._module_origin_authority.bind_original_attachment(caller, loan.loan_id, attachment)
    probe_host(host)
    try:
        assert release_scope(runtime, scope, [loan.loan_id]).completed["released"] is False
        if ack_lost:
            with pytest.raises(GenericPackageHostError):
                attachment.release_unadopted()
            assert not attachment.released
            assert release_scope(runtime, scope, [loan.loan_id]).completed["released"] is False
            assert len(gateway.calls) == 1  # Scope cleanup never retries a tool release.
            gateway.response = {"released": True, "loan_id": loan.loan_id}
        attachment.release_unadopted()
        assert release_scope(runtime, scope, ["unsubmitted-native-loan"]).completed["released"] is False
        assert release_scope(runtime, scope, [loan.loan_id]).completed["released"] is True
    finally:
        runtime.stop()


def test_live_sibling_scope_is_not_deleted_and_does_not_block_an_idle_scope(tmp_path):
    from core.yichen_llm_workbench.v2.standard_port_contracts import StandardTaskListResponse, StandardTaskTerminalReportPullResponse
    runtime, host, _, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    active = register(runtime._module_origin_authority)
    idle = register(runtime._module_origin_authority, scope_ref="module-scope:idle")
    active_caller = runtime._module_origin_authority.grant(submit_scope(active), feature_slice="llm.task.submit")
    calls = []
    def dispatch(*, caller, payload):
        calls.append((caller, payload))
        if payload["operation"] == "llm.task.list":
            return StandardTaskListResponse(tasks=(active_summary(),) if caller == active_caller else ())
        assert payload["operation"] == "llm.task.terminal-report.pull"
        return StandardTaskTerminalReportPullResponse(reports=())
    host.dispatch_trusted_host_task = dispatch
    try:
        assert release_scope(runtime, active).completed["released"] is False
        assert release_scope(runtime, idle).completed["released"] is True
        assert active["scope_ref"] in runtime._module_origin_authority._scopes
        assert idle["scope_ref"] not in runtime._module_origin_authority._scopes
        assert calls[0][0] == active_caller and calls[-1][0] != active_caller
    finally:
        runtime.stop()


def test_release_rejects_cross_scope_and_retired_epoch_without_query_or_regrant(tmp_path):
    runtime, host, _, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    first = register(runtime._module_origin_authority)
    other = register(runtime._module_origin_authority, scope_ref="module-scope:other")
    calls = probe_host(host)
    try:
        forged = release_scope(runtime, {**other, "grant_ref": first["grant_ref"]})
        assert forged.failure == ("llm.workbench.request_invalid", False) and calls == []
        register(runtime._module_origin_authority, scope_ref="module-scope:new-epoch", auth_epoch="native-epoch-b")
        assert release_scope(runtime, first).failure == ("llm.workbench.request_invalid", False)
        assert calls == []
    finally:
        runtime.stop()


def test_native_release_is_a_narrow_helper_not_a_task_lifecycle_mirror():
    root = Path(__file__).resolve().parents[3]
    native = (root / "apps/yichen-desktop/src-tauri/src/module_llm_workbench.rs").read_text(encoding="utf-8")
    bridge = (root / "apps/yichen-desktop/src-tauri/src/llm_workbench.rs").read_text(encoding="utf-8")
    assert "Weak<CapturedModuleScope>" in native
    assert "ModuleReleaseFence" not in native and "unknown_submits" not in native and "AtomicUsize" not in native
    assert "try_release_window" in native and "release_unsubmitted" in native
    assert "fn release_module_grant(" in bridge
    assert "module.llm_workbench.grant.release" in bridge
    assert "grant.begin_call" not in bridge and "grant.mark_submit_unknown" not in bridge
    body = native[native.index("pub(crate) fn task_request("):native.index("pub(crate) fn prepare_private_tools(")]
    assert body.index("if let Err(error)") < body.index("let _ = self.release(identity, workbench)")
