from __future__ import annotations

import base64
import threading
import time
from collections.abc import Callable, Mapping
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from typing import TYPE_CHECKING
from urllib.parse import urlsplit
from weakref import ReferenceType, ref as weak_ref

from pydantic import ValidationError

from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from .contracts import canonical_sha256
from .generated_digests import create_with_digests
from .managed_package_declarations import (
    BEICHEN_TARGET_HOST_AUTHORITY_REF,
    BEICHEN_TARGET_PACKAGE_ID,
    BROWSER_SERVICE_HANDLER_REFS,
    BROWSER_SERVICE_HOST_AUTHORITY_REF,
    BROWSER_SERVICE_PACKAGE_DIGEST,
    BROWSER_SERVICE_PACKAGE_ID,
    BROWSER_SERVICE_PACKAGE_VERSION,
)
from .measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
)
from .tool_artifacts import GenericPackageArtifactAck, GenericPackageArtifactAckReceipt
from .tools.execution_context import ToolExecutionControl
from .tools.descriptors import ToolSourceKind
from .tools.generic_package_host import (
    GenericPackageBinaryAttachment,
    GenericPackageHostError,
    GenericPackageTransportRequest,
    GenericPackageTransportResponse,
)
from .tools.package_adapter import ToolPackageV2HostResult

if TYPE_CHECKING:
    from .agent_runtime.contracts import InteractiveBinding


BROWSER_SERVICE_HOST_ROUTE = "llm-workbench-browser-service"
CONVERSATION_BROWSER_HOST_ROUTE = "llm-workbench-conversation-browser"
BROWSER_SERVICE_HOST_OPERATION = "llm.workbench.tool_packages.call"
_ATTACHMENT_CHUNK_BYTES = 384 * 1024
_MAX_CONVERSATION_ATTEMPTS = 512
_CONVERSATION_RECEIPT_SECONDS = 600.0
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
_UNSETTLED_BROWSER_CODES = frozenset({
    "browser_service.operation_in_progress",
    "browser_service.previous_attempt_outcome_unknown",
})
_CONVERSATION_TAB_LIMIT_CODE = "browser_service.chat_quota_reached"

_CONVERSATION_BROWSER_HANDLERS = {
    "tool-package:" + canonical_sha256([
        BROWSER_SERVICE_PACKAGE_ID, BROWSER_SERVICE_PACKAGE_VERSION,
        BROWSER_SERVICE_PACKAGE_DIGEST, handler,
    ]): handler
    for handler in BROWSER_SERVICE_HANDLER_REFS
    if handler != "browser_service.extract"
}
_CONVERSATION_BROWSER_MUTATIONS = frozenset({
    "browser_service.open", "browser_service.navigate", "browser_service.refresh",
    "browser_service.act",
})
_CONVERSATION_BROWSER_ACQUIRE_INTENTS = ("structured_reading", "visual_verification")
_CONVERSATION_BROWSER_SCOPE_FIELDS = frozenset({
    "owner_person_id", "subject_id", "workspace_id", "identity_epoch",
    "project_id", "conversation_id", "owner_epoch",
})
_RESERVED_CONVERSATION_BROWSER_ARGUMENTS = _CONVERSATION_BROWSER_SCOPE_FIELDS | {
    "conversation_scope", "beichen_controlled", "public_execution_ref", "external_task_ref",
    "caller", "context", "browser_instance_id",
}


def is_conversation_browser_ref(descriptor_ref: str) -> bool:
    return descriptor_ref in _CONVERSATION_BROWSER_HANDLERS


def is_workbench_browser_descriptor(descriptor) -> bool:
    origin = descriptor.origin
    return (origin.package_id, origin.package_version, origin.package_digest) == (
        BROWSER_SERVICE_PACKAGE_ID, BROWSER_SERVICE_PACKAGE_VERSION, BROWSER_SERVICE_PACKAGE_DIGEST)


@dataclass(frozen=True, slots=True)
class BrowserVisibility:
    revision: int
    alerts: str = ""


_sequence_browser_attempt: ContextVar[tuple[str, int] | None] = ContextVar('sequence_browser_attempt', default=None)


@contextmanager
def bind_sequence_browser_attempt(execution_id: str, revision: int | None):
    mark = _sequence_browser_attempt.set(None if revision is None else (execution_id, revision))
    try:
        yield
    finally:
        _sequence_browser_attempt.reset(mark)


def is_conversation_browser_capture(descriptor_ref: str) -> bool:
    return _CONVERSATION_BROWSER_HANDLERS.get(descriptor_ref) == "browser_service.capture"


def conversation_browser_descriptor(descriptor) -> bool:
    handler = _CONVERSATION_BROWSER_HANDLERS.get(descriptor.descriptor_ref)
    origin = descriptor.origin
    return handler is not None and (
        origin.source_kind, origin.package_id, origin.package_version,
        origin.package_digest, origin.package_handler_ref, origin.package_host_operation,
        origin.execution_authority_ref,
    ) == (
        ToolSourceKind.TOOL_PACKAGE, BROWSER_SERVICE_PACKAGE_ID, BROWSER_SERVICE_PACKAGE_VERSION,
        BROWSER_SERVICE_PACKAGE_DIGEST, handler, BROWSER_SERVICE_HOST_OPERATION,
        BROWSER_SERVICE_HOST_AUTHORITY_REF,
    )


def conversation_browser_acquire_intents(descriptor) -> tuple[str, ...]:
    if (not conversation_browser_descriptor(descriptor)
            or descriptor.origin.package_handler_ref != "browser_service.acquire"):
        return ()
    return _CONVERSATION_BROWSER_ACQUIRE_INTENTS


def conversation_browser_policy(descriptor_ref: str, arguments: dict):
    """Only the conversation capability; BrowserService makes the final site decision."""
    from core.conversation_framework.contracts import ToolCapability

    handler = _CONVERSATION_BROWSER_HANDLERS.get(descriptor_ref)
    if handler is None:
        return None
    if not isinstance(arguments, dict) or arguments.keys() & _RESERVED_CONVERSATION_BROWSER_ARGUMENTS:
        return ToolCapability("denied")
    preview = {"browser_scope": "conversation_sidebar", "operation": handler}
    if handler == "browser_service.acquire":
        if arguments.get("intent") not in _CONVERSATION_BROWSER_ACQUIRE_INTENTS:
            return ToolCapability("denied")
    elif handler in ("browser_service.open", "browser_service.navigate"):
        destination = arguments.get("destination")
        if (not isinstance(destination, str) or len(destination) > 8192
                or any(character.isspace() or ord(character) < 32 or ord(character) == 127
                       for character in destination)):
            return ToolCapability("denied")
        try:
            target = urlsplit(destination)
            if (target.scheme not in ("http", "https") or not target.hostname
                    or target.username is not None or target.password is not None):
                return ToolCapability("denied")
            preview["destination_host"] = target.hostname[:256]
            preview["destination_scheme"] = target.scheme
            preview["destination_port"] = target.port
        except ValueError:
            return ToolCapability("denied")
    elif handler == "browser_service.act":
        action = arguments.get("action")
        kind = action.get("kind") if isinstance(action, dict) else None
        if not isinstance(kind, str) or len(kind) > 32:
            return ToolCapability("denied")
        preview["action"] = kind
        page = arguments.get("page")
        if isinstance(page, dict) and isinstance(page.get("page_ref"), str):
            preview["page_ref"] = page["page_ref"][:128]
        for key in ("x_px", "y_px", "key"):
            value = action.get(key)
            if type(value) is int or isinstance(value, str) and len(value) <= 32:
                preview[key] = value
        element = action.get("element")
        if isinstance(element, dict) and isinstance(element.get("element_ref"), str):
            preview["element_ref"] = element["element_ref"][:128]
        if isinstance(action.get("text"), str):
            preview["text_characters"] = len(action["text"])
    return ToolCapability(
        "approvable" if handler in _CONVERSATION_BROWSER_MUTATIONS else "covered",
        preview=preview, effect_revision=BROWSER_SERVICE_PACKAGE_DIGEST,
    )


@dataclass(frozen=True, slots=True)
class _ConversationDispatch:
    binding: InteractiveBinding
    execution_id: str
    handler_ref: str
    arguments_sha256: str


@dataclass(frozen=True, slots=True)
class _ConversationAttempt:
    binding: ReferenceType[InteractiveBinding]
    controls: tuple
    handler: tuple
    expires_at: float


def _control_identity(control: ToolExecutionControl) -> tuple:
    return (control.generation, control.step_id, control.request_sha256, control.current_owner_epoch)


def _handler_identity(request) -> tuple:
    return (request.package_id, request.package_version, request.package_digest,
            request.handler_ref, request.idempotency_key)


_conversation_dispatch: ContextVar[_ConversationDispatch | None] = ContextVar(
    "conversation_browser_dispatch", default=None,
)


def run_conversation_browser_effect(effect, turn, call, *, record, authorize_dispatch):
    """Arm the private binding only inside the kernel's exact one-use dispatch."""
    from .agent_runtime.contracts import InteractiveBinding

    handler = _CONVERSATION_BROWSER_HANDLERS.get(call.descriptor_ref)
    if handler is None:
        raise GenericPackageHostError("unsupported conversation browser descriptor")
    dispatch = _ConversationDispatch(
        turn.binding, turn.spec.execution_id, handler, canonical_sha256(call.arguments),
    )
    mark = _conversation_dispatch.set(None)
    issued = False

    def authorize():
        nonlocal issued
        if (issued or type(dispatch.binding) is not InteractiveBinding
                or call.descriptor_ref not in dispatch.binding.tool_refs
                or authorize_dispatch() is not True):
            return False
        issued = True
        _conversation_dispatch.set(dispatch)
        return True

    try:
        with bind_sequence_browser_attempt(turn.spec.execution_id, getattr(turn, 'browser_sequence_revision', None)):
            return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _conversation_dispatch.reset(mark)


class SidecarBrowserServiceTransport:
    """One authenticated bridge from the V2 tool host to Desktop BrowserService."""

    def __init__(
        self,
        gateway: SidecarHostGateway,
        *,
        public_execution_ref: Callable[[str], str] | None = None,
        execution_binding: Callable[[str], tuple[str, str | None]] | None = None,
        beichen_execution_binding: Callable[[str], bool] | None = None,
        interactive_scope: Callable[[InteractiveBinding], dict] | None = None,
        sequence_required: bool = False,
    ) -> None:
        if not callable(getattr(gateway, "request", None)):
            raise TypeError("browser service transport requires the sidecar host gateway")
        self._gateway = gateway
        self._public_execution_ref = public_execution_ref
        self._execution_binding = execution_binding
        self._beichen_execution_binding = beichen_execution_binding
        self._interactive_scope = interactive_scope
        self._sequence_required = sequence_required
        self._execution_refs: dict[str, str] = {}
        self._conversation_attempts: dict[tuple[str, str], _ConversationAttempt] = {}
        self._lock = threading.Lock()

    def sequence_visibility(self, binding=None, *, engineering=False):
        payload = {"kind": "sequence_visibility"}
        if engineering:
            if binding is None:
                return None
            payload["kind_group"] = "engineering"
        try:
            if binding is not None:
                payload["conversation_scope"] = self._conversation_scope(binding)
            result = self._request(payload, timeout_ms=900)
        except (RuntimeError, ValueError):
            return None
        if type(result) is not dict or set(result) - {"state", "availability_revision", "monitoring_alerts"}:
            return None
        revision, alerts = result.get("availability_revision"), result.get("monitoring_alerts", "")
        if (result.get("state") == "current" and type(revision) is int and 0 <= revision <= 2**53 - 1
                and type(alerts) is str and len(alerts) <= 1800):
            return BrowserVisibility(revision, alerts)
        return None

    def observe_engineering(self, binding, fact) -> None:
        self._observe_group(binding, fact, "sequence_engineering_observation")

    def observe_workbench_control(self, binding, fact) -> None:
        self._observe_group(binding, fact, "sequence_workbench_control_observation")

    def _observe_group(self, binding, fact, kind) -> None:
        try:
            payload = {"kind": kind, "conversation_scope": self._conversation_scope(binding),
                       "observation": fact}
            self._request(payload, timeout_ms=150)
        except (OSError, RuntimeError, ValueError):
            pass  # Optional observation is never an execution receipt or grant.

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
        host_payload: dict[str, object] = {
            "kind": "attempt",
            "request": request.model_dump(mode="json"),
        }
        binding = None
        if request.execution_id.startswith("interactive-"):
            if ((request.package_id, request.package_version, request.package_digest,
                    request.host_operation) != (BROWSER_SERVICE_PACKAGE_ID,
                    BROWSER_SERVICE_PACKAGE_VERSION, BROWSER_SERVICE_PACKAGE_DIGEST,
                    BROWSER_SERVICE_HOST_OPERATION) or request.current_owner_epoch is None
                or request.current_owner_epoch != control.current_owner_epoch
            ):
                raise GenericPackageHostError("conversation browser dispatch does not match")
            if request.operation == "execute":
                dispatch = _conversation_dispatch.get()
                if (dispatch is None or dispatch.handler_ref != request.handler_ref
                        or request.arguments.keys() & _RESERVED_CONVERSATION_BROWSER_ARGUMENTS
                        or canonical_sha256(request.arguments) != dispatch.arguments_sha256):
                    raise GenericPackageHostError("conversation browser dispatch does not match")
                if dispatch.execution_id != request.execution_id:
                    raise GenericPackageHostError("conversation browser authority unavailable")
                binding = dispatch.binding
                host_payload["conversation_scope"] = self._conversation_scope(binding)
                self._remember_conversation_attempt(control, request, binding)
            else:
                binding = self._observed_conversation_binding(control, request)
                if binding is None:
                    return None
                host_payload["conversation_scope"] = self._conversation_scope(binding)
        else:
            self._add_task_binding(host_payload, request.execution_id)
        if (self._sequence_required and request.operation == "execute"
                and request.package_id == BROWSER_SERVICE_PACKAGE_ID):
            visible = _sequence_browser_attempt.get()
            if visible is None or visible[0] != request.execution_id:
                raise GenericPackageHostError("llm.workbench.browser_sequence_unavailable")
            host_payload["sequence_visibility_revision"] = visible[1]
        payload = self._request(host_payload, timeout_ms=request.timeout_ms)
        state = payload.get("state")
        if state == "absent":
            return None
        not_dispatched = state == "rejected_before_dispatch"
        if state != "completed" and not (not_dispatched and binding is not None):
            raise GenericPackageHostError("browser service returned an invalid attempt state")
        response = payload.get("response")
        metadata = payload.get("attachments", [])
        if not isinstance(response, Mapping) or not isinstance(metadata, list):
            raise GenericPackageHostError("browser service returned an invalid response")
        result = self._tool_result(request, dict(response), metadata, not_dispatched=not_dispatched)
        attachments = tuple(
            self._read_attachment(request, item, control=control, binding=binding)
            for item in metadata
        )
        return GenericPackageTransportResponse(result=result, attachments=attachments)

    def _add_task_binding(self, host_payload: dict[str, object], execution_id: str) -> None:
        public_ref = None
        external_task_ref = None
        if self._execution_binding is not None:
            public_ref, external_task_ref = self._execution_binding(execution_id)
        elif self._public_execution_ref is not None:
            public_ref = self._public_execution_ref(execution_id)
        if public_ref is not None:
            with self._lock:
                self._execution_refs[public_ref] = execution_id
            host_payload["public_execution_ref"] = public_ref
        if external_task_ref is not None:
            host_payload["external_task_ref"] = external_task_ref
        if self._beichen_execution_binding is not None:
            beichen_controlled = self._beichen_execution_binding(execution_id)
            if type(beichen_controlled) is not bool:
                raise GenericPackageHostError("browser transport trusted task binding is invalid")
            host_payload["beichen_controlled"] = beichen_controlled

    def _conversation_scope(self, binding: InteractiveBinding) -> dict:
        if self._interactive_scope is None:
            raise GenericPackageHostError("conversation browser authority unavailable")
        scope = self._interactive_scope(binding)
        if not isinstance(scope, dict) or scope.keys() != _CONVERSATION_BROWSER_SCOPE_FIELDS:
            raise GenericPackageHostError("invalid conversation browser authority")
        return scope

    def _remember_conversation_attempt(self, control, request, binding) -> None:
        key = control.execution_id, control.attempt_ref
        now = time.monotonic()
        with self._lock:
            self._conversation_attempts = {
                k: v for k, v in self._conversation_attempts.items()
                if v.expires_at > now and v.binding() is not None
            }
            if key in self._conversation_attempts:
                raise GenericPackageHostError("conversation browser cannot replay an Attempt")
            if len(self._conversation_attempts) >= _MAX_CONVERSATION_ATTEMPTS:
                raise GenericPackageHostError("conversation browser receipt capacity")
            self._conversation_attempts[key] = _ConversationAttempt(
                weak_ref(binding), _control_identity(control), _handler_identity(request),
                now + _CONVERSATION_RECEIPT_SECONDS,
            )

    def _observed_conversation_binding(self, control, request) -> InteractiveBinding | None:
        with self._lock:
            previous = self._conversation_attempts.get((control.execution_id, control.attempt_ref))
        if previous is None or time.monotonic() >= previous.expires_at:
            return None
        if (previous.controls != _control_identity(control) or previous.handler != _handler_identity(request)):
            raise GenericPackageHostError("conversation browser receipt belongs to another Attempt")
        return previous.binding()

    def _attachment_payload(self, execution_id: str, *, binding=None, **fields) -> dict[str, object]:
        payload = {"execution_id": execution_id, **fields}
        if execution_id.startswith("interactive-"):
            if binding is None:
                raise GenericPackageHostError("conversation browser attachment authority unavailable")
            payload["conversation_scope"] = self._conversation_scope(binding)
        return payload

    def acknowledge_artifacts(
        self,
        ack: GenericPackageArtifactAck,
        *,
        control: ToolExecutionControl,
    ) -> GenericPackageArtifactAckReceipt:
        if ack.attempt_ref != control.attempt_ref:
            raise GenericPackageHostError("browser artifact ACK belongs to another Attempt")
        binding = (self._observed_conversation_binding(control, ack)
                   if control.execution_id.startswith("interactive-") else None)
        payload = self._request(
            self._attachment_payload(
                control.execution_id, binding=binding, kind="ack", ack=ack.model_dump(mode="json"),
            ),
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
        binding: InteractiveBinding | None,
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
                self._attachment_payload(
                    request.execution_id, binding=binding, kind="attachment_chunk", attempt_ref=request.attempt_ref,
                    attachment_ref=attachment_ref, offset=offset, length=length,
                ),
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
                parent_request_id=(
                    CONVERSATION_BROWSER_HOST_ROUTE if "conversation_scope" in payload
                    else BROWSER_SERVICE_HOST_ROUTE
                ),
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
        *,
        not_dispatched: bool = False,
    ) -> ToolPackageV2HostResult:
        outcome = response.get("outcome")
        if not isinstance(outcome, Mapping):
            raise GenericPackageHostError("browser command response is invalid")
        status = outcome.get("status")
        if status not in {"succeeded", "failed"}:
            raise GenericPackageHostError("browser command response status is invalid")
        if not_dispatched and (status != "failed" or attachments):
            raise GenericPackageHostError("browser preflight receipt is invalid")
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
            disposition = (
                "chat_quota_reached" if error["code"] == _CONVERSATION_TAB_LIMIT_CODE
                else "browser_operation_failed"
            )
            retryable = error["retryable"]
            if retryable:
                retry_after_unix_ms = measured_at + 1_000
            if not_dispatched:
                executed = False
                disposition = "browser_rejected_before_dispatch"
                usage = MeasuredBudgetVector.known_zero()
                retryable = error["retryable"] = False
                retry_after_unix_ms = None
                error["details"]["recovery_layer"] = "browser_preflight"
            elif error["code"] in _UNSETTLED_BROWSER_CODES:
                package_status = disposition = _OUTCOME_UNKNOWN_DISPOSITION
                executed = effect = None
                outcome_known = False
                responsibility_receipt_ref = measurement_responsibility_receipt_ref = receipt_ref
                usage = MeasuredBudgetVector.unknown_all()
                retryable = error["retryable"] = False
                retry_after_unix_ms = None
                error["message"] = "The browser operation is not settled. Check this attempt; do not start it again."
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
        if code == _CONVERSATION_TAB_LIMIT_CODE:
            return {
                "recovery_layer": "conversation_tab_quota",
                "message": (
                    "The conversation browser is full. No new tab was opened and no existing tab was closed. "
                    "Use browser_status and browser_close only for an unneeded page in your own lease. "
                    "Otherwise wait for capacity or ask the user what to do. Do not switch browser pools or keep retrying."
                ),
                "suggested_actions": ["browser.service.browser_status", "browser.service.browser_close"],
                "handler_ref": request.handler_ref,
            }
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
    "CONVERSATION_BROWSER_HOST_ROUTE",
    "SidecarBrowserServiceTransport",
    "conversation_browser_descriptor",
    "conversation_browser_policy",
    "is_conversation_browser_ref",
    "is_conversation_browser_capture",
    "run_conversation_browser_effect",
]
