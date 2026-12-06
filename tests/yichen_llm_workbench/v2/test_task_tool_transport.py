import hashlib
import json
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime, _sidecar_grants
from core.yichen_llm_workbench.v2.standard_port_contracts import StandardTaskSubmitRequest
from core.yichen_llm_workbench.v2.managed_runtime import ToolPackageRuntimeBinding
from core.yichen_llm_workbench.v2.task_tool_transport import (
    NativeTaskToolLoan,
    PRIVATE_TOOL_HOST_OPERATION,
    PRIVATE_TOOL_HOST_ROUTE_PREFIX,
    PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION,
    PrivateToolLoanNotAdopted,
    SidecarTaskToolTransport,
    build_sidecar_task_tool_attachment,
)
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    GenericPackageBinaryAttachment, GenericPackageHostError, GenericPackageTransportRequest,
)
from tests.yichen_llm_workbench.v2.test_browser_service_transport import _control
from tests.yichen_llm_workbench.v2.test_managed_runtime import _ArtifactIngestor, _package_result, _package_setup


class Gateway:
    def __init__(self, response):
        self.response, self.calls = response, []

    def request(self, **values):
        self.calls.append(values)
        if isinstance(self.response, BaseException):
            raise self.response
        return self.response


def request(operation="execute", *, execution_id="execution-a"):
    return GenericPackageTransportRequest.create(
        operation=operation, package_id="private.test", package_version=1, package_digest="a" * 64,
        handler_ref="private.write", host_operation="private.write", attempt_ref="attempt-a",
        idempotency_key="call-a", current_owner_epoch="owner-a", arguments={"value": "hello"} if operation == "execute" else {},
        execution_id=execution_id, generation=1, step_id="step-a",
        controller_request_sha256="b" * 64, timeout_ms=1000,
    )


ROOT = {"root_execution_id": "root-a", "public_execution_ref": "task:" + "c" * 64, "external_task_ref": None}


def native_loan(loan_id="loan-a", *, delivery_profile="json_only"):
    entry, registration, host = _package_setup()
    binding = host.binding
    if delivery_profile == "json_only":
        binding = ToolPackageRuntimeBinding.create(**{
            **{field: getattr(binding, field) for field in type(binding).model_fields if field != "binding_sha256"},
            "delivery_profile": "json_only",
            "canonical_binary_ingest": False,
            "artifact_commit_ack": False,
        })
        entry = entry.model_copy(update={"binding_sha256": binding.binding_sha256})
    return NativeTaskToolLoan.model_validate_json(json.dumps({
        "loan_id": loan_id,
        "declaration_sha256": "d" * 64,
        "packages": [{"entry": entry.model_dump(mode="json"),
            "manifest": registration.manifest.model_dump(mode="json"),
            "binding": binding.model_dump(mode="json"),
            "profiles": [profile.model_dump(mode="json") for profile in registration.profiles]}],
    }))


def submit(caller, key="submit-a"):
    return StandardTaskSubmitRequest.model_validate({
        "schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": key,
        "task_port_ref": caller.allowed_task_port_refs[0], "goal": "Use caller tools",
        "acceptance_contract": {"summary": "Use the declared tool", "criteria": ["Keep result ownership"]},
    }, strict=False)


def test_transport_preserves_complete_no_effect_result_and_exact_root_route():
    call = request()
    result = _package_result(attempt_ref=call.attempt_ref, authority_ref="host:test")
    result = result.model_copy(update={"disposition": "validation_failed", "effect": False,
        "effect_ref": None, "result": {"accepted": False, "issues": ["retry with corrected input"]}})
    gateway = Gateway({"state": "completed", "response": result.model_dump(mode="json"), "attachments": []})
    transport = SidecarTaskToolTransport(gateway, loan_id="loan-a", execution_binding=lambda _: ROOT)
    response = transport.invoke(call, control=_control(call))
    assert response.result == result
    assert response.attachments == ()
    assert gateway.calls == [{
        "parent_request_id": PRIVATE_TOOL_HOST_ROUTE_PREFIX + "loan-a",
        "operation": PRIVATE_TOOL_HOST_OPERATION,
        "payload": {"kind": "attempt", "loan_id": "loan-a", "root": ROOT, "request": call.model_dump(mode="json")},
        "timeout_seconds": 1.0,
    }]


@pytest.mark.parametrize("response", [
    {"accepted": True, "request_id": "queue-only"},
    {"state": "absent"},
    {"state": "outcome_unknown"},
    {"state": "completed", "response": {}, "attachments": []},
])
def test_execute_does_not_turn_ack_absence_or_unknown_into_result(response):
    call = request()
    transport = SidecarTaskToolTransport(Gateway(response), loan_id="loan-a", execution_binding=lambda _: ROOT)
    with pytest.raises((GenericPackageHostError, ValueError)):
        transport.invoke(call, control=_control(call))


def test_query_absence_and_host_failure_are_distinct_and_neither_replays():
    call = request("query")
    gateway = Gateway({"state": "absent"})
    transport = SidecarTaskToolTransport(gateway, loan_id="loan-a", execution_binding=lambda _: ROOT)
    assert transport.invoke(call, control=_control(call)) is None
    gateway.response = SidecarHostGatewayError("private_tool.outcome_unknown")
    with pytest.raises(GenericPackageHostError, match="outcome_unknown"):
        transport.invoke(call, control=_control(call))
    assert len(gateway.calls) == 2
    assert all(item["payload"]["request"]["operation"] == "query" for item in gateway.calls)


def test_wrong_control_and_wrong_root_fail_before_native_call():
    call, other = request(), request(execution_id="another-execution")
    gateway = Gateway({"state": "absent"})
    transport = SidecarTaskToolTransport(gateway, loan_id="loan-a", execution_binding=lambda _: ROOT)
    with pytest.raises(GenericPackageHostError, match="another request"):
        transport.invoke(call, control=_control(other))
    def wrong_root(_):
        raise ValueError("another root")
    transport = SidecarTaskToolTransport(gateway, loan_id="loan-a", execution_binding=wrong_root)
    with pytest.raises(ValueError, match="another root"):
        transport.invoke(call, control=_control(call))
    assert gateway.calls == []


def test_native_loan_materialization_is_task_local_and_unused_release_requires_ack():
    caller, _, _ = _sidecar_grants("synthetic-session")
    gateway = Gateway({"released": False, "loan_id": "loan-a"})
    declaration = native_loan()
    attachment = build_sidecar_task_tool_attachment(
        gateway=gateway, native_loan=declaration, caller=caller, request=submit(caller))
    assert attachment.bundle.descriptors and not attachment.adopted
    assert declaration.packages[0].binding.delivery_profile == "json_only"
    assert not declaration.packages[0].binding.canonical_binary_ingest
    assert not declaration.packages[0].binding.artifact_commit_ack
    with pytest.raises(ValueError, match="not being released"):
        attachment.host_release_binding()
    with pytest.raises(GenericPackageHostError, match="confirm"):
        attachment.release_unadopted()
    assert not attachment.released
    gateway.response = {"released": True, "loan_id": "loan-a"}
    assert attachment.release_unadopted()
    assert attachment.release_unadopted()
    assert len(gateway.calls) == 2
    assert gateway.calls[-1]["payload"] == {
        "kind": "release", "loan_id": "loan-a", "reason": "unadmitted", "root": None,
    }


def test_private_transport_rejects_legacy_binary_delivery_before_admission_and_returns_loan():
    caller, _, _ = _sidecar_grants("synthetic-session")
    gateway = Gateway({"released": True, "loan_id": "loan-a"})
    with pytest.raises(PrivateToolLoanNotAdopted) as failure:
        build_sidecar_task_tool_attachment(gateway=gateway,
            native_loan=native_loan(delivery_profile="canonical_binary"),
            caller=caller, request=submit(caller))
    assert "explicit JSON-only" in str(failure.value.__cause__)
    assert [item["payload"]["kind"] for item in gateway.calls] == ["release"]
    assert gateway.calls[0]["payload"]["root"] is None


@pytest.mark.parametrize("forgery", ["attachments", "commits"])
def test_private_transport_does_not_accept_binary_or_caller_canonical_artifacts(forgery):
    call = request()
    result = _package_result(attempt_ref=call.attempt_ref, authority_ref="host:test")
    payload = {"state": "completed", "response": result.model_dump(mode="json"), "attachments": []}
    if forgery == "attachments":
        payload["attachments"] = [{"attachment_ref": "forged", "data": "not-permitted"}]
    elif forgery == "commits":
        attachment = GenericPackageBinaryAttachment(attachment_ref="forged", media_type="text/plain",
            sha256=hashlib.sha256(b"forged").hexdigest(), data=b"forged")
        proof = _ArtifactIngestor([]).commit_and_readback(attempt_ref=call.attempt_ref, attachment=attachment)
        payload["response"]["canonical_artifact_commits"] = [proof.model_dump(mode="json")]
    gateway = Gateway(payload)
    transport = SidecarTaskToolTransport(gateway, loan_id="loan-a", execution_binding=lambda _: ROOT)
    with pytest.raises((GenericPackageHostError, ValueError)):
        transport.invoke(call, control=_control(call))
    assert len(gateway.calls) == 1


def test_private_sidecar_wrapper_keeps_task_json_unchanged_and_releases_only_unused_loan():
    caller, _, _ = _sidecar_grants("synthetic-session")
    runtime = object.__new__(WorkbenchV2SidecarRuntime)
    runtime._host_gateway = Gateway({"released": True, "loan_id": "loan-a"})
    runtime._managed_input_resolver = None
    task = submit(caller).model_dump(mode="json")
    calls = []
    def dispatch(**values):
        calls.append(values)
        return "original-idempotent-response"
    result = runtime._dispatch_task_with_managed_inputs(
        SimpleNamespace(dispatch_trusted_host_task=dispatch), caller, task, native_loan=native_loan())
    assert result == "original-idempotent-response"
    assert calls[0]["payload"] is task
    assert calls[0]["caller"] is caller
    assert calls[0]["tool_attachment"].released
    assert "tool_loan" not in task


@pytest.mark.parametrize("dispatch_fails,cleanup_fails", [(True, False), (True, True), (False, True)])
def test_unused_loan_has_positive_rejection_proof_even_when_cleanup_ack_is_lost(dispatch_fails, cleanup_fails):
    caller, _, _ = _sidecar_grants("synthetic-session")
    runtime = object.__new__(WorkbenchV2SidecarRuntime)
    runtime._host_gateway = Gateway(
        SidecarHostGatewayError("cleanup-ack-lost") if cleanup_fails
        else {"released": True, "loan_id": "loan-a"})
    runtime._managed_input_resolver = None
    attachments = []
    def dispatch(**values):
        attachments.append(values["tool_attachment"])
        if dispatch_fails:
            raise ValueError("host rejected before admission")
        return "original-idempotent-response"
    with pytest.raises(PrivateToolLoanNotAdopted, match=PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION):
        runtime._dispatch_task_with_managed_inputs(
            SimpleNamespace(dispatch_trusted_host_task=dispatch), caller,
            submit(caller).model_dump(mode="json"), native_loan=native_loan())
    assert len(attachments) == 1 and not attachments[0].adopted
    assert attachments[0].released is not cleanup_fails
    assert len(runtime._host_gateway.calls) == 1


def test_adopted_dispatch_failure_is_not_rejection_or_release_proof(monkeypatch):
    caller, _, _ = _sidecar_grants("synthetic-session")
    runtime = object.__new__(WorkbenchV2SidecarRuntime)
    runtime._host_gateway = Gateway(None)
    runtime._managed_input_resolver = None
    releases = []
    attachment = SimpleNamespace(adopted=True, release_unadopted=lambda: releases.append(True))
    monkeypatch.setattr(
        "core.yichen_llm_workbench.v2.sidecar_runtime.build_sidecar_task_tool_attachment",
        lambda **_: attachment)
    def dispatch(**_):
        raise RuntimeError("response lost after admission")
    with pytest.raises(RuntimeError, match="response lost after admission") as failure:
        runtime._dispatch_task_with_managed_inputs(
            SimpleNamespace(dispatch_trusted_host_task=dispatch), caller,
            submit(caller).model_dump(mode="json"), native_loan=native_loan())
    assert not isinstance(failure.value, PrivateToolLoanNotAdopted)
    assert releases == [] and runtime._host_gateway.calls == []


@pytest.mark.parametrize("case", ["task_parse", "disabled_package", "profile_mismatch"])
def test_failure_before_attachment_creation_still_returns_the_unused_native_loan(case):
    caller, _, _ = _sidecar_grants("synthetic-session")
    runtime = object.__new__(WorkbenchV2SidecarRuntime)
    runtime._host_gateway = Gateway({"released": True, "loan_id": "loan-a"})
    runtime._managed_input_resolver = None
    task = submit(caller).model_dump(mode="json")
    raw = native_loan().model_dump(mode="json")
    if case == "task_parse":
        task["invented_task_authority"] = True
    elif case == "disabled_package":
        raw["packages"][0]["entry"]["desired_enabled"] = False
    else:
        raw["packages"][0]["entry"]["profile_bindings"][0]["profile_sha256"] = "0" * 64
    declaration = NativeTaskToolLoan.model_validate_json(json.dumps(raw))
    calls = []
    host = SimpleNamespace(dispatch_trusted_host_task=lambda **values: calls.append(values))
    with pytest.raises((ValueError, RuntimeError)):
        runtime._dispatch_task_with_managed_inputs(host, caller, task, native_loan=declaration)
    assert calls == []
    assert len(runtime._host_gateway.calls) == 1
    assert runtime._host_gateway.calls[0]["payload"] == {
        "kind": "release", "loan_id": "loan-a", "reason": "unadmitted", "root": None,
    }


@pytest.mark.parametrize("field", ["absolute_directory", "caller_scope", "authorization", "command"])
def test_native_loan_schema_is_not_a_path_command_or_identity_grant(field):
    payload = native_loan().model_dump(mode="json")
    payload[field] = "forged"
    with pytest.raises(ValueError):
        NativeTaskToolLoan.model_validate_json(json.dumps(payload))


def test_native_scoped_envelope_materializes_tools_without_changing_the_public_task(tmp_path):
    from core.yichen_llm_workbench.v2.sidecar_runtime import SIDECAR_COMPONENT_TASK_PORT_REF
    from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime
    runtime, host, task_calls, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    runtime._host_gateway = Gateway({"released": True, "loan_id": "loan-a"})
    original = host.dispatch_trusted_host_task
    attachments = []
    def dispatch(*, caller, payload, tool_attachment):
        attachments.append(tool_attachment)
        return original(caller=caller, payload=payload)
    host.dispatch_trusted_host_task = dispatch
    task = {"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": "scoped-a",
        "task_port_ref": SIDECAR_COMPONENT_TASK_PORT_REF, "goal": "Use scoped tools",
        "acceptance_contract": {"summary": "Use scoped tools", "criteria": ["Return caller result"]}}
    try:
        result = _call(runtime, "component.llm_workbench.task.submit", {
            "caller_scope": {"person_id": "person-a", "component_id": "test.private", "instance_id": "instance-a"},
            "task": task, "tool_loan": native_loan().model_dump(mode="json"),
        })
        assert result.failure is None
        assert result.completed is not None
        assert task_calls == [task]
        assert len(attachments) == 1 and attachments[0].released
        assert attachments[0].caller.origin.origin_kind.value == "component"
    finally:
        runtime.stop()


@pytest.mark.parametrize("case", ["non_submit", "beichen", "inside_task", "bad_loan", "bad_scope", "bad_port", "host_missing", "resource_prefilter"])
def test_private_loan_stays_outside_public_tasks_and_existing_unapproved_origins(tmp_path, case):
    from core.yichen_llm_workbench.v2.sidecar_runtime import SIDECAR_BEICHEN_TASK_PORT_REF, SIDECAR_COMPONENT_TASK_PORT_REF
    from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime
    runtime, host, task_calls, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    try:
        scope = {"person_id": "person-a", "component_id": "test.private", "instance_id": "instance-a"}
        task = {"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": "guard-a",
            "task_port_ref": SIDECAR_COMPONENT_TASK_PORT_REF, "goal": "Test private envelope",
            "acceptance_contract": {"summary": "Keep scope", "criteria": ["No authority from task body"]}}
        operation = "component.llm_workbench.task.submit"
        envelope = {"caller_scope": scope, "task": task, "tool_loan": native_loan().model_dump(mode="json")}
        if case == "non_submit":
            operation = "component.llm_workbench.task.list"
            envelope["task"] = {"schema_version": "2.0", "operation": "llm.task.list"}
        elif case == "beichen":
            operation = "beichen.llm_workbench.task.submit"
            envelope["caller_scope"] = {"person_id": "person-a", "workspace_id": "workspace-a", "instance_id": "beichen-a"}
            task["task_port_ref"] = SIDECAR_BEICHEN_TASK_PORT_REF
        elif case == "inside_task":
            task["tool_loan"] = envelope.pop("tool_loan")
        elif case == "bad_loan":
            envelope["tool_loan"] = {"loan_id": "forged-unvalidated-id"}
        elif case == "bad_scope":
            envelope["caller_scope"] = {"person_id": "not-a-grant"}
        elif case == "bad_port":
            task["task_port_ref"] = "port:unauthorized"
        elif case == "host_missing":
            runtime._host = None
        elif case == "resource_prefilter":
            operation = "resource.llm_workbench.task.submit"
            task["external_task_ref"] = None
        result = _call(runtime, operation, envelope)
        assert result.failure == (
            "llm.workbench.request_invalid" if case == "inside_task" else PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION,
            case == "host_missing",
        )
        assert task_calls == []
        assert len(host.trusted_task_calls) == (1 if case == "inside_task" else 0)
    finally:
        runtime._host = host
        runtime.stop()
