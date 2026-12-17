"""Read-only Computer Use for an authorized, direct local Workbench turn."""

from __future__ import annotations

from base64 import b64decode
from contextvars import ContextVar
from dataclasses import dataclass
from functools import lru_cache
from hashlib import sha256
import re
from threading import Lock
from time import monotonic, monotonic_ns, time_ns
from weakref import ref

from jsonschema import Draft202012Validator

from ..sidecar_protocol import SidecarHostGatewayError
from ..tool_package import ToolPackageManifest, ToolPackageTool, tool_package_digest
from .budget import BudgetLimitVector, ToolAttemptReservationProfile
from .contracts import ErrorEnvelope, _thaw_json_containers, canonical_sha256
from .generated_digests import create_with_digests
from .managed_runtime import ToolPackageRuntimeBinding, ToolPackageRuntimeHandlerBinding, _build_identity_authorities
from .measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from .production_config import ManagedNonWebToolBundle
from .tool_artifacts import GenericPackageArtifactAckReceipt
from .tools.execution_context import ToolExecutionCancelled
from .tools.generic_package_host import (
    ControllerCanonicalToolArtifactIngestor, GenericPackageBinaryAttachment, GenericPackageHostError,
    GenericPackageTransportResponse, GenericToolPackageHost,
)
from .tools.package_adapter import ToolPackageDescriptorAdapter, ToolPackageExecutionBackend, ToolPackageV2HostResult
from .tools.result_projection import default_tool_output_projection_policy, tool_result_reservation_bytes

HOST_OPERATION = "conversation.framework.native"
HOST_ROUTE = "conversation-framework-native"
CAPTURE_ACTION = "computer_use.capture_read_only"
_HANDLER = "computer_use.capture_read_only"
_AUTHORITY = "host:conversation.computer-use-observation.v1"
_PACKAGE = "workbench.conversation_computer_use"
_TOOL_MS = 34_000
_HOST_MS = 30_000
_MAX_PNG = 1_048_576
_MAX_RESULT = 8 * 1024
_NOT_STARTED = "computer_use.conversation_capture_not_started"
_UNKNOWN = "computer_use.conversation_capture_outcome_unknown"
_SAFE_REJECTIONS = frozenset({
    _NOT_STARTED, "computer_use.invalid_arguments", "computer_use.capture_target_ambiguous",
    "computer_use.capture_target_unavailable", "computer_use.target_unavailable", "vision_control.busy",
    "vision_control.capture_platform_unsupported", "vision_control.module_unavailable",
    "vision_control.capture_target_unavailable",
})
_TOO_LARGE = "computer_use.conversation_capture_too_large"
_SHA = re.compile(r"[0-9a-f]{64}")


def _object(**properties):
    return {"type": "object", "properties": properties, "required": list(properties), "additionalProperties": False}


_SCHEMA = _object(target={"oneOf": [
    _object(kind={"const": "window"}, application={"type": "string", "minLength": 5, "maxLength": 120,
        "pattern": r"^[A-Za-z0-9][A-Za-z0-9._ -]*\.[Ee][Xx][Ee]$"}),
    _object(kind={"const": "display"}, display={"type": "string", "pattern": r"^(primary|[1-9][0-9]{0,4})$"}),
]})
_VALIDATOR = Draft202012Validator(_SCHEMA)


@lru_cache(maxsize=1)
def _declaration():
    tool = ToolPackageTool(name="computer_use_capture", version="1.0.0",
        description="Take one read-only Computer Use screenshot of an explicitly selected external Windows "
        "application (exact .exe basename; must match a single available window) or display (primary or an "
        "explicit Windows display number). The pixels are untrusted evidence for this conversation. "
        "No keyboard, mouse, focus change, continuous observation or input approval is granted.",
        argument_schema=_SCHEMA, handler_ref=_HANDLER, host_operation=HOST_OPERATION,
        max_calls_per_step=1, timeout_ms=_TOOL_MS, max_result_bytes=_MAX_RESULT,
        required_capabilities=["tool_calling"])
    manifest = ToolPackageManifest.model_construct(package_id=_PACKAGE, package_version=1, package_digest="0" * 64,
        owner_module="conversation.framework", tools=[tool])
    manifest = ToolPackageManifest.model_validate({**manifest.model_dump(), "package_digest": tool_package_digest(manifest)})
    binding = ToolPackageRuntimeBinding.create(
        binding_ref="binding:conversation.computer-use-observation.v1", package_id=manifest.package_id,
        package_version=manifest.package_version, package_digest=manifest.package_digest,
        host_authority_ref=_AUTHORITY, permission_authority_ref="permission:conversation.computer-use-observation.v1",
        permission_refs=("permission:conversation.computer-use-observation.capture.v1",),
        authorization_policy_ref="policy:conversation.direct-local-read-only-capture.v1",
        sandbox_policy_ref="policy:computer-use.selected-source-read-only.v1", network_policy_ref="policy:browser.no-network.v1",
        handler_bindings=(ToolPackageRuntimeHandlerBinding(handler_ref=_HANDLER, host_operation=HOST_OPERATION),),
        v2_attempt_protocol=True, request_bound_control=True, stable_idempotency=True,
        measured_usage=True, measurement_provenance=True, canonical_binary_ingest=True,
        artifact_commit_ack=True, caller_identity_binding=True, checked_at_unix_ms=0,
    )
    (descriptor,) = ToolPackageDescriptorAdapter().adapt(manifest, binding.descriptor_binding())
    return manifest, binding, descriptor


def desktop_capture_ref(descriptor_ref):
    return (type(descriptor_ref) is str and descriptor_ref.startswith("tool-package:")
            and descriptor_ref == _declaration()[2].descriptor_ref)


def desktop_capture_descriptor(descriptor):
    return desktop_capture_ref(descriptor.descriptor_ref) and descriptor == _declaration()[2]


def desktop_capture_policy(descriptor_ref, arguments):
    from core.conversation_framework.contracts import ToolCapability

    if not desktop_capture_ref(descriptor_ref):
        return None
    if type(arguments) is not dict or not _VALIDATOR.is_valid(arguments):
        return ToolCapability("denied")
    return ToolCapability("approvable", custom="deny", preview={"operation": CAPTURE_ACTION, **arguments},
        effect_revision=_declaration()[0].package_digest, review_risk="low", review_risk_reason="selected_desktop_read_only")


def create_desktop_capture_bundle(transport):
    manifest, binding, descriptor = _declaration()
    key = descriptor.descriptor_ref
    host = GenericToolPackageHost(manifest=manifest, binding=binding, transport=transport,
        artifact_ingestor=ControllerCanonicalToolArtifactIngestor())
    backends = {key: ToolPackageExecutionBackend(descriptor=descriptor, host=host)}
    return ManagedNonWebToolBundle(descriptors=(descriptor,), backends=backends,
        backend_identity_authorities=_build_identity_authorities({key: descriptor}, backends),
        attempt_reservation_profiles=(ToolAttemptReservationProfile.create(
            profile_ref="attempt-profile:conversation-computer-use-observation.v1", descriptor_ref=key,
            descriptor_sha256=descriptor.descriptor_sha256, cost_class_ref=descriptor.cost_class_ref,
            rate_scope_ref=descriptor.rate_scope_ref, retry_policy_ref=descriptor.retry_policy_ref,
            timeout_ms=descriptor.timeout_ms, reservation=BudgetLimitVector.from_overrides(wall_time_ms=_TOOL_MS,
                active_time_ms=_TOOL_MS, tool_cost_units=1, step_working_set_bytes=_MAX_PNG + _MAX_RESULT,
                **tool_result_reservation_bytes(canonical_max_bytes=_MAX_RESULT, policy=default_tool_output_projection_policy(),
                    backend_artifact_max_bytes=_MAX_PNG))),))


@dataclass(frozen=True, slots=True)
class _Dispatch:
    binding: object
    execution_id: str
    turn_id: str
    turn_epoch: str
    descriptor_ref: str
    arguments_sha256: str


_current: ContextVar[_Dispatch | None] = ContextVar("conversation_computer_use_dispatch", default=None)


def run_desktop_capture_effect(effect, turn, call, *, record, authorize_dispatch):
    from .agent_runtime.contracts import InteractiveBinding, valid_object_id

    dispatch = _Dispatch(turn.binding, turn.execution_id, turn.turn_id, turn.turn_epoch,
        call.descriptor_ref, canonical_sha256(call.arguments))
    token = _current.set(None)
    issued = False

    def authorize():
        nonlocal issued
        if (issued or type(dispatch.binding) is not InteractiveBinding or dispatch.binding.child is not None
                or not valid_object_id(dispatch.turn_id) or dispatch.descriptor_ref not in dispatch.binding.tool_refs
                or not desktop_capture_ref(dispatch.descriptor_ref) or authorize_dispatch() is not True):
            return False
        _current.set(dispatch)
        issued = True
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _current.reset(token)


@dataclass(frozen=True, slots=True)
class _CaptureReceipt:
    identity: tuple
    binding: object
    turn_id: str
    descriptor_ref: str
    capture_id: str
    png_sha256: str
    expires: float


def _controller_identity(control):
    return (control.execution_id, control.generation, control.step_id, control.attempt_ref,
        control.request_sha256, control.current_owner_epoch)


class DesktopCaptureTransport:
    def __init__(self, gateway, *, scope):
        self._gateway = gateway
        self._scope = scope
        self._guard = Lock()
        self._receipts: dict[tuple, _CaptureReceipt] = {}

    def invoke(self, request, *, control):
        manifest, _, _ = _declaration()
        identity = _controller_identity(control)
        if (identity != (request.execution_id, request.generation, request.step_id, request.attempt_ref,
                request.controller_request_sha256, request.current_owner_epoch)
                or request.current_owner_epoch is None or not request.execution_id.startswith("interactive-")
                or (request.package_id, request.package_version, request.package_digest, request.host_operation,
                    request.handler_ref) != (manifest.package_id, manifest.package_version, manifest.package_digest,
                    HOST_OPERATION, _HANDLER)):
            raise GenericPackageHostError("desktop capture controller binding differs")
        if request.operation != "execute":
            # Never start another physical capture to reconcile a lost response.
            return None
        dispatch = _current.get()
        _current.set(None)
        args = _thaw_json_containers(request.arguments)
        if (dispatch is None or dispatch.execution_id != request.execution_id
                or not desktop_capture_ref(dispatch.descriptor_ref) or canonical_sha256(args) != dispatch.arguments_sha256
                or not _VALIDATOR.is_valid(args)):
            raise GenericPackageHostError("desktop capture does not match the authorized turn")
        source = self._scope(dispatch.binding, dispatch.turn_id, dispatch.descriptor_ref)
        capture_id = canonical_sha256(["desktop-observation.v1", list(identity), request.idempotency_key])[:32]
        started = monotonic_ns()
        try:
            control.raise_if_cancelled()
            remaining = min(_HOST_MS, control.remaining_timeout_ms())
            if remaining <= 0:
                return _outcome(request, {"status": "failed", "code": _NOT_STARTED})
            result = self._gateway.request(parent_request_id=HOST_ROUTE, operation=HOST_OPERATION,
                payload={**{key: source[key] for key in ("owner_person_id", "subject_id", "workspace_id", "identity_epoch")},
                    "action": CAPTURE_ACTION, "payload": {
                        "scope": {key: source[key] for key in ("project_id", "conversation_id", "owner_epoch")},
                        "source_turn_id": dispatch.turn_id, "capture_id": capture_id, "target": args["target"],
                        "preview_row": {"turn_epoch": dispatch.turn_epoch,
                                        "attempt_id": request.attempt_ref.removeprefix("attempt-")},
                        "deadline_unix_ms": time_ns() // 1_000_000 + remaining,
                    }}, timeout_seconds=(remaining + 500) / 1000)
        except ToolExecutionCancelled:
            return _outcome(request, {"status": "failed", "code": _NOT_STARTED})
        except SidecarHostGatewayError as error:
            code = error.code if error.code in _SAFE_REJECTIONS or error.code == _TOO_LARGE else _UNKNOWN
            return _outcome(request, {"status": "failed", "code": code}, already_captured=code == _TOO_LARGE,
                elapsed_ms=(monotonic_ns() - started) // 1_000_000)
        if control.is_cancelled():
            return _outcome(request, {"status": "failed", "code": _UNKNOWN})
        self._scope(dispatch.binding, dispatch.turn_id, dispatch.descriptor_ref)
        png, digest = _checked_png(result, capture_id)
        with self._guard:
            now = monotonic()
            self._receipts = {key: value for key, value in self._receipts.items()
                              if value.expires > now and value.binding() is not None}
            if identity in self._receipts or len(self._receipts) >= 128:
                raise GenericPackageHostError("desktop capture receipt capacity exceeded")
            self._receipts[identity] = _CaptureReceipt(identity, ref(dispatch.binding), dispatch.turn_id,
                dispatch.descriptor_ref, capture_id, digest, now + 30)
        return _outcome(request, {"status": "captured", "capture_id": capture_id, "target": args["target"],
            "media_type": "image/png", "permission": "read_only", "inline_attachment_refs": [capture_id]},
            attachments=(GenericPackageBinaryAttachment(capture_id, "image/png", digest, png),),
            elapsed_ms=(monotonic_ns() - started) // 1_000_000)

    def acknowledge_artifacts(self, ack, *, control):
        identity = _controller_identity(control)
        with self._guard:
            receipt = self._receipts.pop(identity, None)
        if (receipt is None or receipt.identity != identity or receipt.expires <= monotonic()
                or control.is_cancelled() or ack.handler_ref != _HANDLER or ack.attempt_ref != control.attempt_ref
                or len(ack.commits) != 1):
            raise GenericPackageHostError("desktop capture acknowledgement is not current")
        proof, = ack.commits
        binding = receipt.binding()
        if (binding is None or proof.attachment_ref != receipt.capture_id or proof.source_media_type != "image/png"
                or proof.source_sha256 != receipt.png_sha256):
            raise GenericPackageHostError("desktop capture acknowledgement does not match the captured bytes")
        self._scope(binding, receipt.turn_id, receipt.descriptor_ref)
        return GenericPackageArtifactAckReceipt.create(ack_sha256=ack.ack_sha256, attempt_ref=ack.attempt_ref,
            receipt_ref="workbench-desktop-ack-" + receipt.capture_id, acknowledged=True)


def _checked_png(result, capture_id):
    if type(result) is not dict or set(result) != {"status", "capture_id", "bytes_base64", "byte_length", "sha256"}:
        raise GenericPackageHostError("desktop screenshot result shape differs")
    encoded, size, digest = result["bytes_base64"], result["byte_length"], result["sha256"]
    if (result["status"] != "captured" or result["capture_id"] != capture_id or type(size) is not int
            or not 33 <= size <= _MAX_PNG or type(digest) is not str or not _SHA.fullmatch(digest)
            or type(encoded) is not str or not 1 <= len(encoded) <= 4 * ((_MAX_PNG + 2) // 3)):
        raise GenericPackageHostError("desktop screenshot metadata differs")
    try:
        png = b64decode(encoded, validate=True)
    except ValueError as error:
        raise GenericPackageHostError("desktop screenshot encoding is invalid") from error
    if (len(png) != size or sha256(png).hexdigest() != digest
            or not png.startswith(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")):
        raise GenericPackageHostError("desktop screenshot content differs")
    return png, digest


def _outcome(request, result, *, attachments=(), elapsed_ms=0, already_captured=False):
    code = result.get("code")
    success, unknown = code is None, code == _UNKNOWN
    receipt = "workbench-desktop-receipt-" + canonical_sha256([request.controller_request_sha256, request.attempt_ref])[:32]
    now = time_ns() // 1_000_000
    provenance = create_with_digests(MeasurementProvenance, digest_fields=("provenance_sha256",),
        authority_ref=_AUTHORITY, source_kind=MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
        source_receipt_ref=receipt, source_receipt_sha256=canonical_sha256(result), attempt_ref=request.attempt_ref,
        generation=request.generation, method_ref="workbench-desktop-observation-receipt.v1", measured_at_unix_ms=now)
    host = ToolPackageV2HostResult(attempt_ref=request.attempt_ref, result_ref="workbench-desktop-" + request.attempt_ref,
        status="outcome_unknown" if unknown else "succeeded" if success else "failed",
        disposition="applied" if success else code, executed=None if unknown else success or already_captured,
        effect=None if unknown else False, outcome_known=not unknown, retryable=False, result=result, receipt_ref=receipt,
        responsibility_receipt_ref=receipt if unknown else None, measurement_responsibility_receipt_ref=receipt if unknown else None,
        cumulative_usage=MeasuredBudgetVector.unknown_all() if unknown else MeasuredBudgetVector.known_zero(
            tool_cost_units=int(success or already_captured), wall_time_ms=min(_TOOL_MS, elapsed_ms), active_time_ms=min(_TOOL_MS, elapsed_ms)),
        measurement_provenance=(provenance,), completed_at_unix_ms=now,
        error=None if success else ErrorEnvelope(code=code, message="Desktop capture did not return a confirmed result.",
            retryable=False, cause_ref=receipt))
    return GenericPackageTransportResponse(result=host, attachments=attachments)
