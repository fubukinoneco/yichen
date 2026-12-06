from __future__ import annotations

from pathlib import Path

from core.yichen_llm_workbench.v2.managed_package_declarations import (
    RESOURCE_STRUCTURE_HANDLER_REFS,
    RESOURCE_STRUCTURE_PACKAGE_DIGEST,
    resource_structure_managed_package_declaration,
)
from core.yichen_llm_workbench.v2.resource_structure_transport import (
    RESOURCE_STRUCTURE_HOST_OPERATION,
    RESOURCE_STRUCTURE_HOST_ROUTE_PREFIX,
    SidecarResourceStructureTransport,
)
from core.yichen_llm_workbench.v2.tools.execution_context import (
    ToolExecutionControl,
)
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    GenericPackageTransportRequest,
)


class _NeverCancelled:
    reason_code = None

    def is_set(self):
        return False

    def checkpoint_deadline(self):
        return None


class _Gateway:
    def __init__(self, response: dict[str, object]) -> None:
        self.response = response
        self.calls: list[dict[str, object]] = []

    def request(self, **kwargs):
        self.calls.append(kwargs)
        return {
            "state": "completed",
            "response": self.response,
            "attachments": [],
        }


def _request(handler_ref: str) -> GenericPackageTransportRequest:
    return GenericPackageTransportRequest.create(
        operation="execute",
        package_id="resource_index.structure",
        package_version=1,
        package_digest=RESOURCE_STRUCTURE_PACKAGE_DIGEST,
        handler_ref=handler_ref,
        host_operation=RESOURCE_STRUCTURE_HOST_OPERATION,
        attempt_ref="attempt-resource-structure-1",
        idempotency_key="resource-structure-idempotency-1",
        effect_receipt_ref="resource-structure-effect-1",
        arguments={
            "selected_paths": ["documents"],
        }
        if handler_ref == "resource.structure.complete_structure"
        else {"relative_path": "."},
        execution_id="execution-resource-structure-1",
        generation=1,
        step_id="step-resource-structure-1",
        controller_request_sha256="a" * 64,
        timeout_ms=120_000,
    )


def _control(request: GenericPackageTransportRequest) -> ToolExecutionControl:
    return ToolExecutionControl(
        execution_id=request.execution_id,
        generation=request.generation,
        step_id=request.step_id,
        attempt_ref=request.attempt_ref,
        request_sha256=request.controller_request_sha256,
        deadline_monotonic_ns=10_000_000_000,
        cancellation=_NeverCancelled(),
        _monotonic_ns=lambda: 1,
    )


def test_resource_structure_release_has_only_the_three_non_terminal_tools() -> None:
    repository_root = Path(__file__).resolve().parents[3]
    declaration = resource_structure_managed_package_declaration(repository_root)

    assert declaration.manifest.package_digest == RESOURCE_STRUCTURE_PACKAGE_DIGEST
    assert tuple(sorted(tool.handler_ref for tool in declaration.manifest.tools)) == (
        RESOURCE_STRUCTURE_HANDLER_REFS
    )
    assert {
        tool.exposure_scope for tool in declaration.manifest.tools
    } == {"resource.structure"}
    assert all(
        not tool.completes_run_on_success
        and tool.completes_run_on_success_when is None
        for tool in declaration.manifest.tools
    )
    assert all(
        binding.host_operation == RESOURCE_STRUCTURE_HOST_OPERATION
        for binding in declaration.binding.handler_bindings
    )
    complete = next(
        tool
        for tool in declaration.manifest.tools
        if tool.handler_ref == "resource.structure.complete_structure"
    )
    assert complete.argument_schema["properties"]["selected_paths"]["minItems"] == 0
    assert declaration.binding.network_policy_ref == (
        "policy:resource-index.structure.no-network.v1"
    )


def test_resource_structure_transport_uses_exact_bound_route_and_correlation() -> None:
    request = _request("resource.structure.read_directory")
    gateway = _Gateway(
        {
            "outcome": {"status": "succeeded"},
            "relative_path": ".",
            "entries": [],
        }
    )
    transport = SidecarResourceStructureTransport(
        gateway,
        execution_binding=lambda execution_id: (
            f"task:{'b' * 64}",
            "resource-structure:task-42",
        ),
    )

    response = transport.invoke(request, control=_control(request))

    assert response is not None
    assert response.result.status == "succeeded"
    assert response.result.disposition == "applied"
    assert response.result.effect is False
    assert gateway.calls == [
        {
            "parent_request_id": (
                RESOURCE_STRUCTURE_HOST_ROUTE_PREFIX
                + "resource-structure:task-42"
            ),
            "operation": RESOURCE_STRUCTURE_HOST_OPERATION,
            "payload": {
                "kind": "attempt",
                "request": request.model_dump(mode="json"),
                "public_execution_ref": f"task:{'b' * 64}",
                "external_task_ref": "resource-structure:task-42",
            },
            "timeout_seconds": 120.0,
        }
    ]


def test_structure_validation_feedback_is_model_correctable_without_effect() -> None:
    request = _request("resource.structure.complete_structure")
    structured_feedback = {
        "outcome": {"status": "succeeded"},
        "accepted": False,
        "disposition": "validation_failed",
        "issues": [
            {
                "code": "parent_child_overlap",
                "paths": ["documents", "documents/report.pdf"],
            }
        ],
    }
    gateway = _Gateway(structured_feedback)
    transport = SidecarResourceStructureTransport(
        gateway,
        execution_binding=lambda _execution_id: (
            f"task:{'c' * 64}",
            "resource-structure:task-43",
        ),
    )

    response = transport.invoke(request, control=_control(request))

    assert response is not None
    assert response.result.status == "succeeded"
    assert response.result.disposition == "validation_failed"
    assert response.result.executed is True
    assert response.result.effect is False
    assert response.result.result == structured_feedback


def test_complete_structure_seals_candidate_without_declaring_task_completion() -> None:
    request = _request("resource.structure.complete_structure")
    gateway = _Gateway(
        {
            "outcome": {"status": "succeeded"},
            "accepted": True,
            "disposition": "applied",
            "candidate_ref": "resource-structure-candidate:42",
        }
    )
    transport = SidecarResourceStructureTransport(
        gateway,
        execution_binding=lambda _execution_id: (
            f"task:{'d' * 64}",
            "resource-structure:task-44",
        ),
    )

    response = transport.invoke(request, control=_control(request))

    assert response is not None
    assert response.result.status == "succeeded"
    assert response.result.effect is True
    assert response.result.effect_ref is not None
