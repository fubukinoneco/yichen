"""Caller declarations are data; preparation uses the original host factories."""
import copy
import json

import pytest

from core.yichen_llm_workbench.v2.sidecar_runtime import (
    SIDECAR_COMPONENT_TASK_PORT_REF,
    _SidecarComponentOriginAuthority,
)
from core.yichen_llm_workbench.v2.task_tool_prepare import prepare_component_private_tools
from core.yichen_llm_workbench.v2.task_tool_transport import (
    NativeTaskToolLoan,
    build_sidecar_task_tool_attachment,
)
from tests.yichen_llm_workbench.v2.test_task_tool_transport import Gateway, submit


def declaration():
    return {"schema_version": "1.0", "packages": [{
        "package_id": "caller.tools", "package_version": 1,
        "tools": [{"name": "caller.write", "version": "1.0", "description": "Write a caller result",
            "handler_ref": "caller.write", "host_operation": "caller.write",
            "argument_schema": {"type": "object", "properties": {"value": {"type": "string"}},
                "required": ["value"], "additionalProperties": False},
            "max_calls_per_step": 1, "timeout_ms": 1000, "max_result_bytes": 16384}],
        "reservations": [{"handler_ref": "caller.write", "reservation": {
            "wall_time_ms": 1000, "active_time_ms": 1000, "tool_cost_units": 1,
            "artifact_bytes": 65536, "step_working_set_bytes": 65536}}],
    }]}


def caller(component="component.test", instance="instance-a"):
    return _SidecarComponentOriginAuthority("synthetic-private-preparation-session").grant({
        "person_id": "person-a", "component_id": component, "instance_id": instance})


def prepared_loan(grant, *, component="component.test", loan_id="loan-a"):
    prepared = prepare_component_private_tools(caller=grant, component_id=component,
        declaration=declaration()).model_dump(mode="json")
    return prepared, NativeTaskToolLoan.model_validate_json(json.dumps({
        "schema_version": "1.0", "loan_id": loan_id,
        "declaration_sha256": prepared["declaration_sha256"], "packages": prepared["packages"]}))


def test_prepare_is_deterministic_json_only_and_uses_original_materialization_without_catalog(tmp_path):
    grant = caller()
    prepared, loan = prepared_loan(grant)
    assert prepared == prepare_component_private_tools(caller=grant, component_id="component.test",
        declaration=declaration()).model_dump(mode="json")
    package = loan.packages[0]
    assert package.manifest.owner_module == "component.test"
    assert package.binding.delivery_profile == "json_only"
    assert package.binding.executable
    assert not package.binding.canonical_binary_ingest and not package.binding.artifact_commit_ack
    assert package.binding.managed_asset_refs == ()
    assert package.profiles[0].reservation.model_retries == 0
    assert package.profiles[0].reservation.wall_time_ms == 1000
    assert prepared["bindings"] == [{"package_id": "caller.tools", "package_version": 1,
        "package_digest": package.manifest.package_digest, "handler_ref": "caller.write",
        "host_operation": "caller.write", "max_result_bytes": 16384}]
    gateway = Gateway({"released": True, "loan_id": "loan-a"})
    attachment = build_sidecar_task_tool_attachment(gateway=gateway, native_loan=loan,
        caller=grant, request=submit(grant))
    assert attachment.task_port_ref == SIDECAR_COMPONENT_TASK_PORT_REF
    assert list(tmp_path.iterdir()) == []
    attachment.release_unadopted()
    assert len(gateway.calls) == 1 and gateway.calls[0]["payload"]["reason"] == "unadmitted"


@pytest.mark.parametrize("component,instance", [
    ("component.other", "instance-a"), ("component.test", "instance-b"),
])
def test_prepare_keeps_same_named_packages_scoped_to_the_original_caller(component, instance):
    first, _ = prepared_loan(caller())
    other_grant = caller(component, instance)
    other, _ = prepared_loan(other_grant, component=component)
    assert first["declaration_sha256"] != other["declaration_sha256"]
    assert first["packages"][0]["binding"]["binding_sha256"] != other["packages"][0]["binding"]["binding_sha256"]


@pytest.mark.parametrize("case", [
    "host_flags", "owner_module", "absolute_directory", "catalog_entry", "binding",
    "duplicate_package", "missing_reservation", "duplicate_reservation", "unknown_budget",
    "short_timeout_reservation", "missing_operation", "unsafe_capability",
])
def test_prepare_does_not_accept_authority_claims_or_invalid_existing_profile_shapes(case):
    draft = declaration()
    package = draft["packages"][0]
    if case == "host_flags":
        package["canonical_binary_ingest"] = True
    elif case == "owner_module":
        package["owner_module"] = "other.owner"
    elif case == "absolute_directory":
        draft["absolute_directory"] = "C:/private"
    elif case == "catalog_entry":
        package["entry"] = {"desired_enabled": True}
    elif case == "binding":
        package["binding"] = {"host_authority_ref": "host:claimed"}
    elif case == "duplicate_package":
        draft["packages"].append(copy.deepcopy(package))
    elif case == "missing_reservation":
        package["reservations"] = []
    elif case == "duplicate_reservation":
        package["reservations"].append(copy.deepcopy(package["reservations"][0]))
    elif case == "unknown_budget":
        package["reservations"][0]["reservation"]["made_up_cost"] = 1
    elif case == "short_timeout_reservation":
        package["reservations"][0]["reservation"]["active_time_ms"] = 999
    elif case == "missing_operation":
        package["tools"][0].pop("host_operation")
    else:
        package["tools"][0]["required_capabilities"] = ["arbitrary_shell"]
    with pytest.raises((ValueError, TypeError)):
        prepare_component_private_tools(caller=caller(), component_id="component.test", declaration=draft)


def test_private_prepare_sidecar_branch_does_not_admit_or_change_an_ordinary_task(tmp_path):
    from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime
    runtime, host, task_calls, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    scope = {"person_id": "person-a", "component_id": "component.test", "instance_id": "instance-a"}
    try:
        prepared = _call(runtime, "component.llm_workbench.private_tools.prepare", {
            "caller_scope": scope, "declaration": declaration()})
        assert prepared.failure is None and prepared.completed["bindings"][0]["handler_ref"] == "caller.write"
        assert task_calls == [] and host.trusted_task_calls == []
        task = submit(caller()).model_dump(mode="json")
        result = _call(runtime, "component.llm_workbench.task.submit", {"caller_scope": scope, "task": task})
        assert result.failure is None and task_calls == [task]
    finally:
        runtime.stop()


@pytest.mark.parametrize("case", ["scope_claim", "outer_authority", "inside_task", "host_missing"])
def test_private_prepare_sidecar_rejects_non_host_envelopes_without_dispatch(tmp_path, case):
    from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime
    runtime, host, task_calls, _, _ = _runtime(tmp_path, validate_task=True)
    runtime.start()
    payload = {"caller_scope": {"person_id": "person-a", "component_id": "component.test", "instance_id": "instance-a"},
        "declaration": declaration()}
    if case == "scope_claim":
        payload["caller_scope"]["authorized"] = True
    elif case == "outer_authority":
        payload["authorized"] = True
    elif case == "inside_task":
        payload = {"caller_scope": payload["caller_scope"], "task": payload["declaration"]}
    else:
        runtime._host = None
    try:
        result = _call(runtime, "component.llm_workbench.private_tools.prepare", payload)
        expected = (("llm.workbench.runtime_not_started", True) if case == "host_missing"
            else ("llm.workbench.request_invalid", False))
        assert result.failure == expected
        assert task_calls == [] and host.trusted_task_calls == []
    finally:
        runtime._host = host
        runtime.stop()
