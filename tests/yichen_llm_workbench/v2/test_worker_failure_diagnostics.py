from __future__ import annotations

import json

import pytest
from pydantic import ValidationError, create_model

from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes
from core.yichen_llm_workbench.v2.standard_control_port import ControlCommandService
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    StandardControlDiagnosticsCaptureRequest,
    StandardControlWorkerFailureProjection,
)
from core.yichen_llm_workbench.v2.worker_failure_diagnostics import (
    RuntimeWorkerFailureDiagnostics,
    WORKER_FAILURE_CLOSURE_STAGE,
    WORKER_FAILURE_PRIMARY_STAGE,
)


def test_worker_coordinates_are_bounded_private_and_readable_by_control() -> None:
    owner = RuntimeWorkerFailureDiagnostics()
    error = OSError(5, "secret-message", "C:/private/key.txt")
    error._fence_rejection = {
        "head_mismatch": True, "expected_sequence": 7,
        "current_sequence": 2**64, "secret": "must-not-escape",
    }
    owner.record(execution_id="private-task", stage=WORKER_FAILURE_PRIMARY_STAGE, error=error)
    owner.record(
        execution_id="private-task", stage=WORKER_FAILURE_CLOSURE_STAGE,
        error=RuntimeError("secret-closure"),
    )
    service = object.__new__(ControlCommandService)
    service._worker_failure_reader = owner.recent_for_execution
    values = service._task_worker_failures("private-task")
    assert values is not None and len(values) == 2
    assert values[0].errno == 5
    assert values[0].fence_rejection.head_mismatch is True
    assert values[0].fence_rejection.expected_sequence == 7
    assert values[0].fence_rejection.current_sequence is None
    serialized = canonical_json_bytes([value.model_dump(mode="json") for value in values])
    for secret in (b"secret", b"private-task", b"key.txt", b"C:/"):
        assert secret not in serialized
    assert service._task_worker_failures("other-task") == ()


def test_worker_validation_uses_only_known_contract_names_and_fields() -> None:
    owner = RuntimeWorkerFailureDiagnostics()
    with pytest.raises(ValidationError) as caught:
        StandardControlDiagnosticsCaptureRequest.model_validate_json(json.dumps({
            "schema_version": "2.0", "operation": "llm.control.diagnostics.capture",
            "window_ms": "secret-value",
        }))
    owner.record(execution_id="a", stage=WORKER_FAILURE_PRIMARY_STAGE, error=caught.value)
    [entry] = owner.recent_for_execution("a")
    result = StandardControlWorkerFailureProjection.model_validate_json(canonical_json_bytes(entry))
    assert result.validation_model == "StandardControlDiagnosticsCaptureRequest"
    assert result.issues
    assert "secret-value" not in repr(entry)
    unknown_model = create_model("SecretTenantModel", private_field=(int, ...))
    with pytest.raises(ValidationError) as unknown:
        unknown_model(private_field="secret")
    owner.record(execution_id="b", stage=WORKER_FAILURE_PRIMARY_STAGE, error=unknown.value)
    [entry] = owner.recent_for_execution("b")
    assert entry["validation_model"] is None
    assert entry["issues"] == []
    assert "SecretTenantModel" not in repr(entry)


def test_worker_diagnostics_capacity_ttl_first_failure_and_detached_copies() -> None:
    now = [10]
    owner = RuntimeWorkerFailureDiagnostics(wall_clock=lambda: 100, monotonic_clock=lambda: now[0])
    for index in range(9):
        owner.record(execution_id=str(index), stage=WORKER_FAILURE_PRIMARY_STAGE, error=RuntimeError())
    assert owner.recent_for_execution("0") == ()
    owner.record(execution_id="8", stage=WORKER_FAILURE_PRIMARY_STAGE, error=ValueError())
    [entry] = owner.recent_for_execution("8")
    assert entry["exception_type"] == "RuntimeError"
    entry["issues"].append("untrusted")
    assert owner.recent_for_execution("8")[0]["issues"] == []
    now[0] += 600_000
    assert owner.recent_for_execution("8") == ()


def test_worker_diagnostics_fail_open_and_control_drops_malformed_data() -> None:
    def fail(_value):
        raise RuntimeError("unavailable")

    owner = RuntimeWorkerFailureDiagnostics(serializer=fail)
    owner.record(execution_id="a", stage=WORKER_FAILURE_PRIMARY_STAGE, error=RuntimeError())
    assert owner.recent_for_execution("a") == ()
    service = object.__new__(ControlCommandService)
    service._worker_failure_reader = lambda _key: ({"secret": "not-a-contract"},)
    assert service._task_worker_failures("a") is None
