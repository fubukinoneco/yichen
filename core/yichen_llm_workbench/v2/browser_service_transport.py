from __future__ import annotations

import base64
import threading
import time
from collections.abc import Callable, Mapping
from urllib.parse import urlsplit

from pydantic import ValidationError

from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from .contracts import canonical_sha256
from .generated_digests import create_with_digests
from .managed_package_declarations import (
    BEICHEN_TARGET_HOST_AUTHORITY_REF,
    BEICHEN_TARGET_PACKAGE_ID,
    BROWSER_SERVICE_HOST_AUTHORITY_REF,
    BROWSER_SERVICE_PACKAGE_ID,
)
from .measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
)
from .tool_artifacts import GenericPackageArtifactAck, GenericPackageArtifactAckReceipt
from .tools.execution_context import ToolExecutionControl
from .tools.generic_package_host import (
    GenericPackageBinaryAttachment,
    GenericPackageHostError,
    GenericPackageTransportRequest,
    GenericPackageTransportResponse,
)
from .tools.package_adapter import ToolPackageV2HostResult


BROWSER_SERVICE_HOST_ROUTE = "llm-workbench-browser-service"
BROWSER_SERVICE_HOST_OPERATION = "llm.workbench.tool_packages.call"
_ATTACHMENT_CHUNK_BYTES = 384 * 1024
_EFFECT_HANDLERS = frozenset(
    {
        "browser_service.acquire",
        "browser_service.act",
        "browser_service.cancel",
        "browser_service.close",
        "browser_service.extract",
        "browser_service.navigate",
        "browser_service.open",
        "browser_service.refresh",
        "browser_service.release",
        "beichen_target.write",
    }
)
_BROWSER_SERVICE_DISPOSITIONS = frozenset(
    {
        "succeeded",
        "authentication_required",
        "user_authorization_required",
        "access_challenge",
        "automation_prohibited",
        "recipe_not_configured",
        "financial_policy_denied",
        "site_policy_denied",
        "network_policy_denied",
        "stale_generation",
        "lease_expired",
        "cancelled",
        "timed_out",
        "backend_unavailable",
        "outcome_unknown",
        "failed",
    }
)
_OUTCOME_UNKNOWN_DISPOSITION = "outcome_unknown"


class SidecarBrowserServiceTransport:
    """One authenticated bridge from the V2 tool host to Desktop BrowserService."""

    def __init__(
        self,
        gateway: SidecarHostGateway,
        *,
        public_execution_ref: Callable[[str], str] | None = None,
        execution_binding: Callable[[str], tuple[str, str | None]] | None = None,
        beichen_execution_binding: Callable[[str], bool] | None = None,
    ) -> None:
        if not callable(getattr(gateway, "request", None)):
            raise TypeError("browser service transport requires the sidecar host gateway")
        self._gateway = gateway
        self._public_execution_ref = public_execution_ref
        self._execution_binding = execution_binding
        self._beichen_execution_binding = beichen_execution_binding
        self._execution_refs: dict[str, str] = {}
        self._lock = threading.Lock()

    def invoke(
        self,
        request: GenericPackageTransportRequest,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageTransportResponse | None:
        if (
            request.execution_id != control.execution_id
            or request.generation != control.generation
            or request.step_id != control.step_id
            or request.attempt_ref != control.attempt_ref
            or request.controller_request_sha256 != control.request_sha256
        ):
            raise GenericPackageHostError("browser transport control belongs to another request")
        control.checkpoint_deadline()
        public_ref = None
        external_task_ref = None
        if self._execution_binding is not None:
            public_ref, external_task_ref = self._execution_binding(request.execution_id)
        elif self._public_execution_ref is not None:
            public_ref = self._public_execution_ref(request.execution_id)
        if public_ref is not None:
            with self._lock:
                self._execution_refs[public_ref] = request.execution_id
        host_payload: dict[str, object] = {
            "kind": "attempt",
            "request": request.model_dump(mode="json"),
        }
        if public_ref is not None:
            host_payload["public_execution_ref"] = public_ref
        if external_task_ref is not None:
            host_payload["external_task_ref"] = external_task_ref
        if self._beichen_execution_binding is not None:
            beichen_controlled = self._beichen_execution_binding(request.execution_id)
            if type(beichen_controlled) is not bool:
                raise GenericPackageHostError("browser transport trusted task binding is invalid")
            host_payload["beichen_controlled"] = beichen_controlled
        payload = self._request(host_payload, timeout_ms=request.timeout_ms)
        state = payload.get("state")
        if state == "absent":
            return None
        if state != "completed":
            raise GenericPackageHostError("browser service returned an invalid attempt state")
        response = payload.get("response")
        metadata = payload.get("attachments", [])
        if not isinstance(response, Mapping) or not isinstance(metadata, list):
            raise GenericPackageHostError("browser service returned an invalid response")
        result = self._tool_result(request, dict(response), metadata)
        attachments = tuple(
            self._read_attachment(request, item, control=control)
            for item in metadata
        )
        return GenericPackageTransportResponse(result=result, attachments=attachments)

    def acknowledge_artifacts(
        self,
        ack: GenericPackageArtifactAck,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageArtifactAckReceipt:
        if ack.attempt_ref != control.attempt_ref:
            raise GenericPackageHostError("browser artifact ACK belongs to another Attempt")
        payload = self._request(
            {
                "kind": "ack",
                "execution_id": control.execution_id,
                "ack": ack.model_dump(mode="json"),
            },
            timeout_ms=control.remaining_timeout_ms(),
        )
        if payload.get("acknowledged") is not True:
            raise GenericPackageHostError("browser artifact ACK was not accepted")
        return GenericPackageArtifactAckReceipt.create(
            ack_sha256=ack.ack_sha256,
            attempt_ref=ack.attempt_ref,
            receipt_ref=f"browser-ack-{ack.attempt_ref}",
            acknowledged=True,
        )

    def release_public_execution(self, public_ref: str) -> bool:
        with self._lock:
            execution_id = self._execution_refs.get(public_ref)
        if execution_id is None:
            return False
        self._request(
            {
                "kind": "release_execution",
                "execution_id": execution_id,
            },
            timeout_ms=120_000,
        )
        with self._lock:
            if self._execution_refs.get(public_ref) == execution_id:
                self._execution_refs.pop(public_ref, None)
        return True

    def _read_attachment(
        self,
        request: GenericPackageTransportRequest,
        metadata: object,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageBinaryAttachment:
        if not isinstance(metadata, Mapping):
            raise GenericPackageHostError("browser attachment metadata is invalid")
        attachment_ref = metadata.get("attachment_ref")
        media_type = metadata.get("media_type")
        sha256 = metadata.get("sha256")
        size_bytes = metadata.get("size_bytes")
        if (
            not isinstance(attachment_ref, str)
            or not isinstance(media_type, str)
            or not isinstance(sha256, str)
            or isinstance(size_bytes, bool)
            or not isinstance(size_bytes, int)
            or size_bytes <= 0
        ):
            raise GenericPackageHostError("browser attachment metadata is invalid")
        chunks: list[bytes] = []
        offset = 0
        while offset < size_bytes:
            control.raise_if_cancelled()
            length = min(_ATTACHMENT_CHUNK_BYTES, size_bytes - offset)
            payload = self._request(
                {
                    "kind": "attachment_chunk",
                    "execution_id": request.execution_id,
                    "attempt_ref": request.attempt_ref,
                    "attachment_ref": attachment_ref,
                    "offset": offset,
                    "length": length,
                },
                timeout_ms=control.remaining_timeout_ms(),
            )
            encoded = payload.get("data_base64")
            if not isinstance(encoded, str):
                raise GenericPackageHostError("browser attachment chunk is invalid")
            try:
                chunk = base64.b64decode(encoded, validate=True)
            except ValueError as error:
                raise GenericPackageHostError("browser attachment chunk is invalid") from error
            if len(chunk) != length:
                raise GenericPackageHostError("browser attachment chunk length changed")
            chunks.append(chunk)
            offset += len(chunk)
        return GenericPackageBinaryAttachment(
            attachment_ref=attachment_ref,
            media_type=media_type,
            sha256=sha256,
            data=b"".join(chunks),
        )

    def _request(self, payload: dict[str, object], *, timeout_ms: int) -> dict[str, object]:
        try:
            return self._gateway.request(
                parent_request_id=BROWSER_SERVICE_HOST_ROUTE,
                operation=BROWSER_SERVICE_HOST_OPERATION,
                payload=payload,
                timeout_seconds=max(0.001, min(600.0, timeout_ms / 1000.0)),
            )
        except SidecarHostGatewayError as error:
            raise GenericPackageHostError(error.code) from error

    @staticmethod
    def _tool_result(
        request: GenericPackageTransportRequest,
        response: dict[str, object],
        attachments: list[object],
    ) -> ToolPackageV2HostResult:
        outcome = response.get("outcome")
        if not isinstance(outcome, Mapping):
            raise GenericPackageHostError("browser command response is invalid")
        status = outcome.get("status")
        if status not in {"succeeded", "failed"}:
            raise GenericPackageHostError("browser command response status is invalid")
        measured_at = time.time_ns() // 1_000_000
        artifact_bytes = 0
        for item in attachments:
            if not isinstance(item, Mapping) or not isinstance(item.get("size_bytes"), int):
                raise GenericPackageHostError("browser attachment metadata is invalid")
            artifact_bytes += int(item["size_bytes"])
        usage = MeasuredBudgetVector.known_zero(
            tool_cost_units=1,
            page_reads=int(request.handler_ref in {
                "browser_service.capture",
                "browser_service.dom_source_fragment",
                "browser_service.extract",
                "browser_service.find",
                "browser_service.observe",
            }),
            site_rate_units=int(request.handler_ref in {
                "browser_service.navigate",
                "browser_service.open",
                "browser_service.refresh",
            }),
            artifact_bytes=artifact_bytes,
        )
        receipt_ref = f"browser-receipt-{request.attempt_ref}"
        if status == "failed":
            package_status = "failed"
            disposition = "browser_operation_failed"
            executed: bool | None = True
            effect: bool | None = False
            effect_ref = None
            outcome_known = True
            responsibility_receipt_ref = None
            measurement_responsibility_receipt_ref = None
            retry_after_unix_ms = None
            error = SidecarBrowserServiceTransport._outer_failure_error(
                outcome,
                response,
                request,
            )
            retryable = error["retryable"]
            if retryable:
                retry_after_unix_ms = measured_at + 1_000
        else:
            (
                domain_disposition,
                domain_outcome_known,
                receipt_ref,
            ) = SidecarBrowserServiceTransport._domain_result_context(outcome)
            if domain_disposition == "succeeded":
                package_status = "succeeded"
                disposition = "applied"
                executed = True
                effect = request.handler_ref in _EFFECT_HANDLERS
                effect_ref = (
                    f"browser-effect-{request.attempt_ref}" if effect else None
                )
                outcome_known = domain_outcome_known
                responsibility_receipt_ref = None
                measurement_responsibility_receipt_ref = None
                retryable = False
                retry_after_unix_ms = None
                error = None
            elif domain_disposition == "cancelled":
                package_status = "cancelled"
                disposition = domain_disposition
                executed = True
                effect = False
                effect_ref = None
                outcome_known = domain_outcome_known
                responsibility_receipt_ref = None
                measurement_responsibility_receipt_ref = None
                retryable = False
                retry_after_unix_ms = None
                error = None
            elif domain_disposition == _OUTCOME_UNKNOWN_DISPOSITION:
                package_status = "outcome_unknown"
                disposition = domain_disposition
                executed = None
                effect = None
                effect_ref = None
                outcome_known = domain_outcome_known
                responsibility_receipt_ref = receipt_ref
                measurement_responsibility_receipt_ref = receipt_ref
                retryable = True
                retry_after_unix_ms = measured_at + 1_000
                usage = MeasuredBudgetVector.unknown_all()
                error = {
                    "code": "browser_service.outcome_unknown",
                    "message": "Browser service could not determine the operation outcome.",
                    "retryable": True,
                    "details": {
                        "browser_disposition": domain_disposition,
                        "browser_response": response,
                    },
                    "cause_ref": receipt_ref,
                }
            else:
                package_status = "failed"
                disposition = domain_disposition
                executed = True
                effect = False
                effect_ref = None
                outcome_known = domain_outcome_known
                responsibility_receipt_ref = None
                measurement_responsibility_receipt_ref = None
                retryable = False
                retry_after_unix_ms = None
                error = {
                    "code": f"browser_service.{domain_disposition}",
                    "message": f"Browser service returned {domain_disposition}.",
                    "retryable": False,
                    "details": {
                        "browser_disposition": domain_disposition,
                        "browser_response": response,
                    },
                    "cause_ref": receipt_ref,
                }
                recovery = SidecarBrowserServiceTransport._browser_recovery(
                    f"browser_service.{domain_disposition}", request
                )
                if recovery:
                    error["message"] = recovery.pop("message")
                    error["details"].update(recovery)
        source_sha = canonical_sha256(response)
        authority_ref = {
            BROWSER_SERVICE_PACKAGE_ID: BROWSER_SERVICE_HOST_AUTHORITY_REF,
            BEICHEN_TARGET_PACKAGE_ID: BEICHEN_TARGET_HOST_AUTHORITY_REF,
        }.get(request.package_id)
        if authority_ref is None:
            raise GenericPackageHostError("unsupported package on the desktop tool route")
        provenance_values = {
            "schema_version": "1.0",
            "authority_ref": authority_ref,
            "source_kind": MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
            "source_receipt_ref": receipt_ref,
            "source_receipt_sha256": source_sha,
            "attempt_ref": request.attempt_ref,
            "generation": request.generation,
            "method_ref": "browser-service-host-result-v2",
            "measured_at_unix_ms": measured_at,
            "cumulative": True,
        }
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            **provenance_values,
        )
        try:
            return ToolPackageV2HostResult(
                attempt_ref=request.attempt_ref,
                result_ref=f"browser-result-{request.attempt_ref}",
                status=package_status,
                disposition=disposition,
                executed=executed,
                effect=effect,
                effect_ref=effect_ref,
                outcome_known=outcome_known,
                receipt_ref=receipt_ref,
                responsibility_receipt_ref=responsibility_receipt_ref,
                measurement_responsibility_receipt_ref=(
                    measurement_responsibility_receipt_ref
                ),
                retryable=retryable,
                retry_after_unix_ms=retry_after_unix_ms,
                result=response,
                cumulative_usage=usage,
                measurement_provenance=(provenance,),
                error=error,
                completed_at_unix_ms=measured_at,
            )
        except ValidationError as validation_error:
            raise GenericPackageHostError("browser command result is invalid") from validation_error

    @staticmethod
    def _domain_result_context(
        outcome: Mapping[str, object],
    ) -> tuple[str, bool, str]:
        data = outcome.get("data")
        context = data.get("context") if isinstance(data, Mapping) else None
        if not isinstance(context, Mapping):
            raise GenericPackageHostError("browser command result context is invalid")
        disposition = context.get("disposition")
        outcome_known = context.get("outcome_known")
        receipt_ref = context.get("receipt_ref")
        if (
            not isinstance(disposition, str)
            or disposition not in _BROWSER_SERVICE_DISPOSITIONS
            or type(outcome_known) is not bool
            or outcome_known != (disposition != _OUTCOME_UNKNOWN_DISPOSITION)
            or not isinstance(receipt_ref, str)
            or not receipt_ref
        ):
            raise GenericPackageHostError("browser command result context is invalid")
        return disposition, outcome_known, receipt_ref

    @staticmethod
    def _outer_failure_error(
        outcome: Mapping[str, object],
        response: dict[str, object],
        request: GenericPackageTransportRequest,
    ) -> dict[str, object]:
        raw_error = outcome.get("error")
        if not isinstance(raw_error, Mapping):
            raise GenericPackageHostError("browser command failure is invalid")
        code = raw_error.get("code")
        if not isinstance(code, str) or not code:
            raise GenericPackageHostError("browser command failure is invalid")
        if "retryable" in raw_error:
            retryable = raw_error["retryable"]
            if type(retryable) is not bool:
                raise GenericPackageHostError("browser command failure is invalid")
        else:
            retryability = raw_error.get("retryability")
            if retryability is None:
                retryable = False
            elif retryability == "automatic":
                retryable = True
            elif retryability in {"never", "manual", "after_condition"}:
                retryable = False
            else:
                raise GenericPackageHostError("browser command failure is invalid")
        message = raw_error.get("message")
        if not isinstance(message, str) or not message:
            message = raw_error.get("message_key")
        error = {
            "code": code,
            "message": (
                message
                if isinstance(message, str) and message
                else "Browser operation failed."
            ),
            "retryable": retryable,
            "details": {"browser_response": response},
        }
        recovery = SidecarBrowserServiceTransport._browser_recovery(code, request)
        if recovery:
            error["message"] = recovery.pop("message")
            error["details"].update(recovery)
        safe_params = raw_error.get("safe_params")
        if isinstance(safe_params, Mapping):
            error["details"]["host_safe_params"] = dict(safe_params)
        return error

    @staticmethod
    def _browser_recovery(
        code: str,
        request: GenericPackageTransportRequest,
    ) -> dict[str, object]:
        recoveries = {
            "browser_service.user_authorization_required": (
                "site_policy",
                "An explicit site policy requires authorization. No approval popup is pending; review Browser menu > Agent site permissions.",
                "browser.service.site_policy_settings",
            ),
            "browser_service.site_policy_denied": (
                "site_policy",
                "An explicit site policy blocks this operation. Review Browser menu > Agent site permissions; do not repeat tool confirmations.",
                "browser.service.site_policy_settings",
            ),
            "browser_service.tool_user_authorization_required": (
                "personal_browser_availability",
                "The personal browser is unavailable in this desktop mode, not awaiting a site approval popup.",
                "browser.service.personal_browser_settings",
            ),
            "browser_service.authentication_required": (
                "formal_identity",
                "Browser tools require the active authenticated formal device identity.",
                "identity.formal_authentication",
            ),
            "browser_service.recipe_not_configured": (
                "managed_recipe_configuration",
                "No trusted recipe is configured for this reference. Do not invent one or request site authorization; use observe/find for page reading.",
                "browser.service.browser_observe",
            ),
            "browser_service.network_policy_denied": (
                "network_policy",
                "The destination is blocked by the network safety policy. Site permission changes cannot bypass this restriction.",
                "browser.service.review_network_destination",
            ),
            "browser_service.financial_policy_denied": (
                "financial_hard_policy",
                "Financial destinations and unclassified nonlocal IP URLs are forbidden for AI and manual browsing. Site permissions and confirmations cannot override this restriction.",
                "browser.service.choose_nonfinancial_destination",
            ),
            "browser_service.lease_expired": (
                "lease",
                "The lease is no longer usable. Acquire a new lease before reopening the required page.",
                "browser.service.browser_acquire",
            ),
            "browser_service.stale_generation": (
                "page_generation",
                "The page or element generation is stale. Read status and resolve fresh references before retrying.",
                "browser.service.browser_status",
            ),
        }
        recovery = recoveries.get(code)
        if recovery is None:
            return {}
        layer, message, action = recovery
        details: dict[str, object] = {
            "authorization_layer": layer,
            "message": message,
            "suggested_actions": [action],
            "handler_ref": request.handler_ref,
        }
        destination = request.arguments.get("destination")
        if (
            isinstance(destination, str)
            and len(destination) <= 8192
            and destination.isascii()
            and not any(ord(character) < 32 or ord(character) == 127 for character in destination)
        ):
            try:
                parsed = urlsplit(destination)
                if (
                    parsed.scheme in {"http", "https"}
                    and parsed.hostname is not None
                    and parsed.username is None
                    and parsed.password is None
                ):
                    hostname = parsed.hostname.lower()
                    if ":" in hostname:
                        hostname = f"[{hostname}]"
                    port = parsed.port
                    authority = hostname
                    if port is not None and (parsed.scheme, port) not in {("http", 80), ("https", 443)}:
                        authority = f"{authority}:{port}"
                    origin = f"{parsed.scheme}://{authority}"
                    if len(origin) <= 256:
                        details["requested_origin"] = origin
            except ValueError:
                pass
        return details


__all__ = [
    "BROWSER_SERVICE_HOST_OPERATION",
    "BROWSER_SERVICE_HOST_ROUTE",
    "SidecarBrowserServiceTransport",
]
