from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.budget import ReservationKind
from core.yichen_llm_workbench.v2.contracts import ToolExecutionDisposition, canonical_json_bytes
from core.yichen_llm_workbench.v2.managed_package_declarations import beichen_target_managed_package_declaration
from core.yichen_llm_workbench.v2.measurements import MeasuredBudgetVector
from core.yichen_llm_workbench.v2.production_config import _budget_policy
from core.yichen_llm_workbench.v2.task_runtime_budget import (
    BudgetEffectKind, RuntimeBudgetState, dispatch_runtime_budget, reserve_runtime_budget,
)
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeValueRef
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
from core.yichen_llm_workbench.v2.tools.generic_package_host import GenericPackageTransportResponse, GenericToolPackageHost
from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter, ToolPackageExecutionBackend
from tests.yichen_llm_workbench.current_runtime.test_task_runtime_tools import setup
from tests.yichen_llm_workbench.v2.test_managed_runtime import _ArtifactIngestor, _Transport, _package_result


@pytest.mark.parametrize("case", ["at_limit", "one_byte_over", "no_reservation", "usage", "reconcile"])
def test_current_package_projection_reuses_only_known_first_result_headroom(monkeypatch, case):
    declaration = beichen_target_managed_package_declaration(Path(__file__).resolve().parents[3])
    binding = declaration.binding
    descriptor = next(item for item in ToolPackageDescriptorAdapter().adapt(declaration.manifest, binding.descriptor_binding())
                      if item.origin.package_handler_ref == "beichen_target.read")
    profile = next(item for item in declaration.profiles if item.descriptor_ref == descriptor.descriptor_ref)
    assert profile.reservation.model_projection_bytes == 64 * 1024

    attempt_ref = "attempt-current"
    response = _package_result(attempt_ref=attempt_ref, authority_ref=binding.host_authority_ref)
    payload = {"target_ref": "target-1", "offset": 0, "size_bytes": 100000,
               "end_of_file": False, "sha256": "a" * 64, "content": '\u6c49"\n' * 8000}
    expected = {"surface": "model", "result_ref": response.result_ref, "status": "succeeded",
                "disposition": ToolExecutionDisposition.EXECUTED_NO_EFFECT.value, "executed": True,
                "effect": False, "outcome_known": True, "result": payload, "error": None}
    limit = 64 * 1024 + int(case == "one_byte_over")
    payload["content"] += "a" * (limit - len(canonical_json_bytes(expected)))
    assert len(canonical_json_bytes(expected)) == limit
    # Raw text is shorter than its quoted JSON; both UTF-8 and escaping matter.
    raw_size = len(payload["content"].encode("utf-8"))
    assert 32 * 1024 < raw_size < 64 * 1024
    response = response.model_copy(update={"effect": False, "effect_ref": None, "result": payload,
        "cumulative_usage": MeasuredBudgetVector.known_zero(model_projection_bytes=int(case == "usage"))})
    known = GenericPackageTransportResponse(result=response)
    initial = known
    if case == "reconcile":
        initial = GenericPackageTransportResponse(result=response.model_copy(update={
            "status": "outcome_unknown", "disposition": "outcome_unknown", "outcome_known": False,
            "executed": None, "effect": None, "retryable": True,
            "responsibility_receipt_ref": response.receipt_ref,
            "measurement_responsibility_receipt_ref": response.receipt_ref,
            "cumulative_usage": MeasuredBudgetVector.unknown_all(),
        }))
    events = []
    transport = _Transport(response=initial, events=events, operation_responses={"reconcile": known})
    host = GenericToolPackageHost(manifest=declaration.manifest, binding=binding, transport=transport,
                                 artifact_ingestor=_ArtifactIngestor(events))
    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, ToolPackageExecutionBackend(descriptor=descriptor, host=host))
    runtime._projector = CurrentToolProjector()
    call["arguments"] = {"target_ref": "target-1", "offset": 0, "max_bytes": raw_size}
    if case != "no_reservation":
        policy = _budget_policy(1, "a" * 64, child_slots_per_main=0,
            management_tool_registry_sha256="b" * 64, tool_attempt_profiles=(profile,))
        reserved = reserve_runtime_budget(RuntimeBudgetState.initial(policy), attempt_ref=attempt_ref,
            kind=ReservationKind.ATTEMPT, effect_kind=BudgetEffectKind.TOOL, requested=profile.reservation)
        assert reserved.reservation is not None
        call["dispatched_budget"] = RuntimeValueRef("dispatched", dispatch_runtime_budget(
            reserved.state, reservation_number=reserved.reservation.reservation_number, attempt_ref=attempt_ref))

    result = runtime.execute(**call)
    if case == "reconcile":
        assert result.outcome.outcome_known is False
        assert result.model_content["projection_kind"] == "deterministic_secondary"
        result = runtime.reconcile(owner=owner, token=token)
        assert [request.operation for request in transport.requests] == ["execute", "reconcile"]
    else:
        assert [request.operation for request in transport.requests] == ["execute"]
    assert result.outcome.outcome_known and result.error_code is None
    assert result.outcome.payload["content"] == payload["content"]
    if case == "at_limit":
        assert result.model_content["result"]["content"] == payload["content"]
        assert len(canonical_json_bytes(result.model_content)) == limit
    else:
        assert result.model_content["projection_kind"] == "deterministic_secondary"
        assert result.model_content["primary_projection_size_bytes"] == limit
        assert result.model_content["truncated"] is True
        assert "result" not in result.model_content
