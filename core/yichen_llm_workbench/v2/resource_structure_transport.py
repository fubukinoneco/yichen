from __future__ import annotations

import time
from collections.abc import Callable, Mapping

from pydantic import ValidationError

from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from .contracts import canonical_sha256
from .generated_digests import create_with_digests
from .measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
)
from .tool_artifacts import GenericPackageArtifactAck, GenericPackageArtifactAckReceipt
from .tools.execution_context import ToolExecutionControl
from .tools.generic_package_host import (
    GenericPackageHostError,
    GenericPackageTransportRequest,
    GenericPackageTransportResponse,
)
from .tools.package_adapter import ToolPackageV2HostResult


RESOURCE_STRUCTURE_HOST_ROUTE_PREFIX = "llm-workbench-resource-structure:"
RESOURCE_STRUCTURE_HOST_OPERATION = "llm.workbench.tool_packages.call"
RESOURCE_STRUCTURE_COMPLETE_HANDLER = "resource.structure.complete_structure"
_CORRECTABLE_DISPOSITIONS = frozenset({"revision_conflict", "validation_failed"})


class SidecarResourceStructureTransport:
    """Authenticated generic-package bridge for the bound resource structure task."""

    def __init__(
        self,
        gateway: SidecarHostGateway,
        *,
        execution_binding: Callable[[str], tuple[str, str | None]],
    ) -> None:
        if not callable(getattr(gateway, "request", None)):
            raise TypeError("resource structure transport requires the sidecar host gateway")
        if not callable(execution_binding):
            raise TypeError("resource structure execution binding is invalid")
        self._gateway = gateway
        self._execution_binding = execution_binding

    def invoke(
        self,
        request: GenericPackageTransportRequest,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageTransportResponse | None:
        self._assert_control(request, control)
        control.checkpoint_deadline()
        public_execution_ref, external_task_ref = self._execution_binding(
            request.execution_id
        )
        if not external_task_ref:
            raise GenericPackageHostError(
                "resource structure execution lacks an external task reference"
            )
        payload = self._request(
            {
                "kind": "attempt",
                "request": request.model_dump(mode="json"),
                "public_execution_ref": public_execution_ref,
                "external_task_ref": external_task_ref,
            },
            parent_request_id=(
                RESOURCE_STRUCTURE_HOST_ROUTE_PREFIX + external_task_ref
            ),
            timeout_ms=request.timeout_ms,
        )
        state = payload.get("state")
        if state == "absent":
            return None
        if state != "completed":
            raise GenericPackageHostError(
                "resource structure host returned an invalid attempt state"
            )
        response = payload.get("response")
        attachments = payload.get("attachments", [])
        if not isinstance(response, Mapping) or attachments != []:
            raise GenericPackageHostError(
                "resource structure host returned an invalid response"
            )
        return GenericPackageTransportResponse(
            result=self._tool_result(request, dict(response)),
            attachments=(),
        )

    def acknowledge_artifacts(
        self,
        ack: GenericPackageArtifactAck,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageArtifactAckReceipt:
        if ack.attempt_ref != control.attempt_ref:
            raise GenericPackageHostError(
                "resource structure artifact ACK belongs to another Attempt"
            )
        raise GenericPackageHostError(
            "resource structure tools do not return binary attachments"
        )

    @staticmethod
    def _assert_control(
        request: GenericPackageTransportRequest,
        control: ToolExecutionControl,
    ) -> None:
        if (
            request.execution_id != control.execution_id
            or request.generation != control.generation
            or request.step_id != control.step_id
            or request.attempt_ref != control.attempt_ref
            or request.controller_request_sha256 != control.request_sha256
        ):
            raise GenericPackageHostError(
                "resource structure transport control belongs to another request"
            )

    def _request(
        self,
        payload: dict[str, object],
        *,
        parent_request_id: str,
        timeout_ms: int,
    ) -> dict[str, object]:
        try:
            return self._gateway.request(
                parent_request_id=parent_request_id,
                operation=RESOURCE_STRUCTURE_HOST_OPERATION,
                payload=payload,
                timeout_seconds=max(0.001, min(600.0, timeout_ms / 1000.0)),
            )
        except SidecarHostGatewayError as error:
            raise GenericPackageHostError(error.code) from error

    @staticmethod
    def _tool_result(
        request: GenericPackageTransportRequest,
        response: dict[str, object],
    ) -> ToolPackageV2HostResult:
        outcome = response.get("outcome")
        if not isinstance(outcome, Mapping):
            raise GenericPackageHostError(
                "resource structure command response is invalid"
            )
        outcome_status = outcome.get("status")
        if outcome_status not in {"succeeded", "failed"}:
            raise GenericPackageHostError(
                "resource structure command status is invalid"
            )
        raw_disposition = response.get("disposition")
        if not isinstance(raw_disposition, str) or not raw_disposition:
            raw_disposition = outcome.get("disposition")
        correctable = raw_disposition in _CORRECTABLE_DISPOSITIONS
        succeeded = outcome_status == "succeeded"
        disposition = (
            str(raw_disposition)
            if correctable
            else "replayed"
            if succeeded and raw_disposition == "replayed"
            else "applied"
            if succeeded
            else "resource_structure_operation_failed"
        )
        completed_at = time.time_ns() // 1_000_000
        receipt_ref = f"resource-structure-receipt-{request.attempt_ref}"
        source_sha256 = canonical_sha256(response)
        provenance_values = {
            "schema_version": "1.0",
            "authority_ref": "host:resource-index.structure.standard-tool.v1",
            "source_kind": MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
            "source_receipt_ref": receipt_ref,
            "source_receipt_sha256": source_sha256,
            "attempt_ref": request.attempt_ref,
            "generation": request.generation,
            "method_ref": "resource-structure-host-result-v1",
            "measured_at_unix_ms": completed_at,
            "cumulative": True,
        }
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            **provenance_values,
        )
        applied_effect = bool(
            succeeded
            and not correctable
            and request.handler_ref == RESOURCE_STRUCTURE_COMPLETE_HANDLER
            and response.get("accepted") is not False
        )
        error = None
        if not succeeded and not correctable:
            raw_error = outcome.get("error")
            if not isinstance(raw_error, Mapping):
                raise GenericPackageHostError(
                    "resource structure command failure is invalid"
                )
            error = {
                "code": str(
                    raw_error.get("code")
                    or "resource_structure.operation_failed"
                ),
                "message": str(
                    raw_error.get("message")
                    or "Resource structure operation failed."
                ),
                "retryable": bool(raw_error.get("retryable", False)),
                "details": {"resource_structure_response": response},
            }
        usage = MeasuredBudgetVector.known_zero(
            tool_cost_units=1,
            page_reads=int(
                request.handler_ref != RESOURCE_STRUCTURE_COMPLETE_HANDLER
            ),
        )
        try:
            return ToolPackageV2HostResult(
                attempt_ref=request.attempt_ref,
                result_ref=f"resource-structure-result-{request.attempt_ref}",
                status="succeeded" if succeeded else "failed",
                disposition=disposition,
                executed=True,
                effect=applied_effect,
                effect_ref=(
                    f"resource-structure-effect-{request.attempt_ref}"
                    if applied_effect
                    else None
                ),
                outcome_known=True,
                receipt_ref=receipt_ref,
                responsibility_receipt_ref=None,
                measurement_responsibility_receipt_ref=None,
                retryable=bool(error and error["retryable"]),
                retry_after_unix_ms=None,
                result=response,
                cumulative_usage=usage,
                measurement_provenance=(provenance,),
                error=error,
                completed_at_unix_ms=completed_at,
            )
        except ValidationError as validation_error:
            raise GenericPackageHostError(
                "resource structure command result is invalid"
            ) from validation_error


__all__ = [
    "RESOURCE_STRUCTURE_COMPLETE_HANDLER",
    "RESOURCE_STRUCTURE_HOST_OPERATION",
    "RESOURCE_STRUCTURE_HOST_ROUTE_PREFIX",
    "SidecarResourceStructureTransport",
]
