"""Private native-host docking for caller-owned tools, outside public Task JSON."""
from __future__ import annotations

import json
import re
import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Literal

from pydantic import Field, model_serializer

from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from ..tool_package import ToolPackageManifest
from .budget import ToolAttemptReservationProfile
from .contracts import TaskOriginKind, WorkbenchV2Contract, canonical_json_bytes, canonical_sha256
from .management_catalog import ManagedToolPackageEntry
from .managed_runtime import (
    ManagedRuntimeMaterializer,
    ManagedRuntimeVerificationState,
    ToolPackageRuntimeBinding,
)
from .standard_port_contracts import (StandardTaskSubmitRequest, StandardTaskCancelResponse,
    StandardControlTaskCancelResponse)
from .standard_task_port import parse_standard_task_request
from .task_runtime_attachments import NATIVE_TASK_DRAFT_OPERATION, TrustedTaskToolAttachment
from .task_tool_images import BoundToolImage
from .tools.execution_context import ToolExecutionControl
from .tools.generic_package_host import (
    GenericPackageHostError,
    GenericPackageTransportRequest,
    GenericPackageTransportResponse,
    build_tool_package_runtime_registration,
)
from .tools.package_adapter import ToolPackageV2HostResult


PRIVATE_TOOL_HOST_ROUTE_PREFIX = "llm-workbench-private-tools:"
PRIVATE_TOOL_HOST_OPERATION = "llm.workbench.private_tools.call"
PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION = "llm.workbench.private_tool.rejected_before_adoption"
_REF = r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$"
_MAX_LOAN_IMAGE_BYTES = 32 * 1024 * 1024
_DATABASE_MODULE = "yichen.resource_manager.database"
_DATABASE_OCR_READ = (_DATABASE_MODULE, "db_ocr_read", NATIVE_TASK_DRAFT_OPERATION)


def is_native_database_ocr_scope(registration, task_type):
    return (registration.get("module_id"), registration.get("declaration_ref"), task_type) == (
        _DATABASE_MODULE, "declaration:resource-database-ocr:v1", "yichen.resource_database.ocr")


class PrivateToolLoanNotAdopted(GenericPackageHostError):
    """Positive pre-admission proof, correlated by the private request frame."""


class PrivateTaskToolLoanRegistry:
    """Process-local references, not another task owner or persistent catalog."""

    def __init__(self):
        self._lock = threading.RLock()
        self._active = {}
        self._released = {}
        self._pending_cancellations = {}

    def register(self, loan_id, attachment):
        if type(attachment) is not TrustedTaskToolAttachment or not attachment.adopted:
            raise ValueError("private registry requires the original adopted attachment")
        expected = (attachment.caller, attachment.adopted_public_execution_ref())
        with self._lock:
            released = self._released.get(loan_id)
            if released == expected:
                return
            if loan_id in self._active or released is not None:
                raise ValueError("private loan reference is already registered")
            self._active[loan_id] = attachment

    def observe_native_release(self, loan_id, attachment):
        """Only the original transport's exact positive release ACK calls this."""
        execution_ref = attachment.adopted_public_execution_ref()
        if execution_ref is None:
            return
        receipt = (attachment.caller, execution_ref)
        with self._lock:
            prior = self._released.get(loan_id)
            current = self._active.get(loan_id)
            if (prior is not None and prior != receipt) or (current is not None and current is not attachment):
                raise ValueError("private native release belongs to another attachment")
            self._active.pop(loan_id, None)
            self._pending_cancellations.pop(loan_id, None)
            self._released[loan_id] = receipt

    def reconcile(self, *, caller, loan_id, public_execution_ref):
        with self._lock:
            released = self._released.get(loan_id)
            attachment = self._active.get(loan_id)
        if released is not None:
            if released != (caller, public_execution_ref):
                raise ValueError("retirement receipt belongs to another caller or execution")
            return True
        if attachment is None:
            raise ValueError("private retirement reference is unavailable")
        retired = attachment.reconcile_retirement(caller=caller,
            public_execution_ref=public_execution_ref)
        if retired:
            with self._lock:
                if self._active.get(loan_id) is attachment:
                    self._active.pop(loan_id)
                    self._released[loan_id] = (caller, public_execution_ref)
        return retired

    def observe_cancellation(self, result, *, gateway):
        accepted = isinstance(result, (StandardTaskCancelResponse, StandardControlTaskCancelResponse)) \
            and result.error is None and result.disposition.value in {"cancelling", "already_cancelling"}
        if isinstance(result, StandardControlTaskCancelResponse):
            accepted = accepted and result.receipt is not None
        if accepted:
            with self._lock:
                active = tuple(self._active.items())
            for loan_id, attachment in active:
                try:
                    binding = attachment.host_cancellation_binding(result.execution_ref)
                except (ValueError, RuntimeError):
                    continue
                if binding is None:
                    continue
                with self._lock:
                    prior = self._pending_cancellations.get(loan_id)
                    if prior is not None:
                        if prior["root"] != binding["root"]:
                            continue
                        binding = {**binding, "root_cancelled": prior["root_cancelled"] or binding["root_cancelled"],
                            "execution_ids": sorted(set(prior["execution_ids"]) | set(binding["execution_ids"]))}
                    self._pending_cancellations[loan_id] = binding
        self.retry_cancellations(gateway=gateway)

    def retry_cancellations(self, *, gateway):
        with self._lock:
            pending = tuple(self._pending_cancellations.items())
        for loan_id, binding in pending:
            with self._lock:
                attachment = self._active.get(loan_id)
            if attachment is None or attachment.released:
                with self._lock:
                    self._pending_cancellations.pop(loan_id, None)
                continue
            try:
                reply = gateway.request(parent_request_id=PRIVATE_TOOL_HOST_ROUTE_PREFIX + loan_id,
                    operation=PRIVATE_TOOL_HOST_OPERATION, payload={"kind": "cancelled", "loan_id": loan_id, **binding},
                    timeout_seconds=1.0)
                if reply != {"cancelled": True, "loan_id": loan_id}:
                    continue
            except Exception:
                # The original cancel already returned its own receipt. Keep
                # this exact private fact for later observation/maintenance.
                continue
            with self._lock:
                if self._pending_cancellations.get(loan_id) == binding:
                    self._pending_cancellations.pop(loan_id)


class NativeTaskPackageDeclaration(WorkbenchV2Contract):
    entry: ManagedToolPackageEntry
    manifest: ToolPackageManifest
    binding: ToolPackageRuntimeBinding
    profiles: tuple[ToolAttemptReservationProfile, ...] = Field(min_length=1, max_length=4096)


class NativeImageDeliveryBinding(WorkbenchV2Contract):
    package_id: str = Field(pattern=_REF)
    package_version: int = Field(ge=1)
    package_digest: str = Field(pattern=r"^[0-9a-f]{64}$")
    handler_ref: str = Field(pattern=_REF)
    host_operation: str = Field(pattern=_REF)
    max_result_bytes: int = Field(ge=1_024, le=1_048_576)

    @property
    def identity(self):
        return self.package_id, self.package_version, self.package_digest, self.handler_ref, self.host_operation


class NativeTaskToolLoan(WorkbenchV2Contract):
    """Authenticated native-envelope data, never itself an authorization grant."""

    schema_version: Literal["1.0"] = "1.0"
    loan_id: str = Field(pattern=_REF)
    declaration_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    packages: tuple[NativeTaskPackageDeclaration, ...] = Field(min_length=1, max_length=4096)
    image_delivery_bindings: tuple[NativeImageDeliveryBinding, ...] = Field(default=(), max_length=256)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if not self.image_delivery_bindings:
            data.pop("image_delivery_bindings", None)
        return data


class PrivateTaskToolRetirementResponse(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    loan_id: str = Field(pattern=_REF)
    execution_ref: str = Field(pattern=_REF)
    released: bool


@dataclass(frozen=True, slots=True)
class _ImageReservation:
    attachment_ref: str
    sha256: str
    media_type: str
    size_bytes: int
    result_sha256: str

    @property
    def identity(self):
        return self.attachment_ref, self.sha256, self.media_type


class SidecarTaskToolTransport:
    def __init__(
        self,
        gateway: SidecarHostGateway,
        *,
        loan_id: str,
        execution_binding: Callable[[str], Mapping[str, object]],
        image_bindings: tuple[NativeImageDeliveryBinding, ...] = (),
        resource_database_ocr: bool = False,
    ) -> None:
        self._gateway = gateway
        self._loan_id = loan_id
        self._execution_binding = execution_binding
        self._image_bindings = {grant.identity: grant for grant in image_bindings}
        self._resource_database_ocr = resource_database_ocr
        self._image_lock = threading.Lock()
        self._pending_images: dict[tuple[str, str], BoundToolImage] = {}
        self._active_images: dict[tuple[str, str], _ImageReservation] = {}
        self._image_receipts: dict[tuple[str, str], tuple[dict[str, str], _ImageReservation]] = {}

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
            raise GenericPackageHostError("private tool control belongs to another request")
        control.checkpoint_deadline()
        root = self._execution_binding(request.execution_id)
        payload = self._request({
            "kind": "attempt",
            "loan_id": self._loan_id,
            "root": dict(root),
            "request": request.model_dump(mode="json"),
        }, timeout_ms=request.timeout_ms)
        if payload == {"state": "absent"} and request.operation != "execute":
            return None
        image_receipted = "image_delivery_state" in payload
        fields = {"state", "response", "attachments"}
        if (
            set(payload) not in (fields, fields | {"image_delivery_state"})
            or payload.get("state") != "completed"
            or not isinstance(payload.get("response"), dict)
            or type(payload.get("attachments")) is not list
            or (image_receipted and (payload["image_delivery_state"] != "receipted" or payload["attachments"]))
        ):
            raise GenericPackageHostError("private tool host returned an invalid attempt state")
        # Keep the entire original receipt, including no-effect disposition and
        # Unknown responsibility. A queue ACK is not a ToolPackageV2HostResult.
        result = ToolPackageV2HostResult.model_validate_json(json.dumps(payload["response"]))
        if result.attempt_ref != request.attempt_ref:
            raise GenericPackageHostError("private tool result belongs to another Attempt")
        attachments = payload["attachments"]
        grant = self._image_bindings.get((
            request.package_id, request.package_version, request.package_digest, request.handler_ref, request.host_operation,
        ))
        image_key = request.execution_id, request.attempt_ref
        if attachments or image_receipted:
            if (grant is None or len(attachments) > 1 or result.status != "succeeded"
                    or result.outcome_known is not True or result.executed is not True
                    or type(result.result) is not dict
                    or len(canonical_json_bytes(result.result)) > grant.max_result_bytes):
                raise GenericPackageHostError("private tool result has no native image delivery grant")
            selected = result.result.get("inline_attachment_refs")
            if (type(selected) is not list or len(selected) != 1 or type(selected[0]) is not str
                    or re.fullmatch(_REF, selected[0]) is None):
                raise GenericPackageHostError("private tool image was not selected by the original result")
            result_sha256 = canonical_sha256(result.model_dump(mode="json"))
            if image_receipted:
                with self._image_lock:
                    prior = self._image_receipts.get(image_key)
                if prior is None and request.operation == "execute":
                    raise GenericPackageHostError("private tool image is missing from the original execution")
                if (prior is not None and (prior[1].attachment_ref != selected[0]
                                           or prior[1].result_sha256 != result_sha256)):
                    raise GenericPackageHostError("private tool replay differs from its original result")
            else:
                image = BoundToolImage.from_host(attachments[0], request, ocr_transcription=(
                    request.operation == "execute" and self._resource_database_ocr
                    and (grant.package_id, grant.handler_ref, grant.host_operation) == _DATABASE_OCR_READ))
                if selected[0] != image.attachment_ref:
                    raise GenericPackageHostError("private tool image was not selected by the original result")
                if request.operation == "execute":
                    self._stage_image(image_key, image, result_sha256)
        elif (grant is not None and type(result.result) is dict
              and result.result.get("inline_attachment_refs") not in (None, [])):
            raise GenericPackageHostError("private tool image bytes are unavailable for a selected reference")
        return GenericPackageTransportResponse(result=result)

    def _stage_image(self, key, image, result_sha256):
        reservation = _ImageReservation(image.attachment_ref, image.sha256, image.media_type,
                                        len(image.data), result_sha256)
        with self._image_lock:
            if (prior := self._image_receipts.get(key)) is not None:
                if prior[1] != reservation:
                    raise GenericPackageHostError("private tool replay differs from its receipted image")
                return
            if (prior := self._active_images.get(key)) is not None:
                if prior != reservation:
                    raise GenericPackageHostError("private tool replay differs from its in-flight image")
                return
            if sum(old.size_bytes for old in self._active_images.values()) + reservation.size_bytes > _MAX_LOAN_IMAGE_BYTES:
                raise GenericPackageHostError("private tool loan has too many outstanding image bytes")
            self._active_images[key] = reservation
            self._pending_images[key] = image

    def take_image(self, execution_id, attempt_ref):
        self._execution_binding(execution_id)
        with self._image_lock:
            return self._pending_images.pop((execution_id, attempt_ref), None)

    def record_image_receipt(self, receipt):
        execution_id = receipt["execution_id"]
        key = execution_id, receipt["tool_attempt_ref"]
        identity = receipt["attachment_ref"], receipt["sha256"], receipt["media_type"]
        with self._image_lock:
            prior = self._image_receipts.get(key)
            if prior is not None:
                if prior[0] != receipt:
                    raise GenericPackageHostError("private tool image receipt conflicts with the original")
                return
            active = self._active_images.get(key)
            if active is None or active.identity != identity or key in self._pending_images:
                raise GenericPackageHostError("private tool image receipt differs from the original pending input")
        payload = self._request({"kind": "vision_input_receipts", "loan_id": self._loan_id,
                                 "root": dict(self._execution_binding(execution_id)),
                                 "execution_id": execution_id, "receipts": [receipt]}, timeout_ms=5_000)
        if payload != {"accepted": True, "loan_id": self._loan_id}:
            raise GenericPackageHostError("native tool owner did not confirm vision receipt")
        with self._image_lock:
            prior = self._image_receipts.get(key)
            if prior is not None and prior[0] != receipt:
                raise GenericPackageHostError("private tool image receipt conflicts with the original")
            if (settled := self._active_images.pop(key, None)) is not None:
                self._image_receipts[key] = dict(receipt), settled

    def acknowledge_artifacts(self, ack, *, control):
        raise GenericPackageHostError(
            "private tool files remain caller-owned; this route does not return binary attachments"
        )

    def release(self, binding: Mapping[str, object]) -> None:
        payload = self._request({
            "kind": "release",
            "loan_id": self._loan_id,
            **dict(binding),
        }, timeout_ms=30_000)
        if payload != {"released": True, "loan_id": self._loan_id}:
            raise GenericPackageHostError("private tool host did not confirm loan release")
        with self._image_lock:
            self._pending_images.clear()
            self._active_images.clear()
            self._image_receipts.clear()

    def monitoring_alerts(self, execution_id: str) -> str:
        try:
            root = self._execution_binding(execution_id)
            payload = self._request({"kind": "sequence_monitoring", "loan_id": self._loan_id,
                                     "root": dict(root)}, timeout_ms=1200)
            alerts = payload.get("monitoring_alerts")
            if payload.keys() == {"monitoring_alerts"} and type(alerts) is str and len(alerts) <= 1800:
                return alerts
        except Exception:
            pass
        return ""

    def _request(self, payload, *, timeout_ms):
        try:
            return self._gateway.request(
                parent_request_id=PRIVATE_TOOL_HOST_ROUTE_PREFIX + self._loan_id,
                operation=PRIVATE_TOOL_HOST_OPERATION,
                payload=payload,
                timeout_seconds=max(0.001, min(600.0, timeout_ms / 1000.0)),
            )
        except SidecarHostGatewayError as error:
            raise GenericPackageHostError(error.code) from error


def build_sidecar_task_tool_attachment(*, gateway, native_loan, caller, request, on_released=None,
                                       sequence_skill_pin=None, resource_database_ocr=False):
    """The native composition root supplies both the caller and its borrowed tools."""
    if type(native_loan) is not NativeTaskToolLoan or caller.remote_provenance is not None:
        raise ValueError("private tool loans require the local trusted host envelope")
    loan = {}
    transport = SidecarTaskToolTransport(
        gateway,
        loan_id=native_loan.loan_id,
        execution_binding=lambda execution_id: loan["attachment"].host_execution_binding(execution_id),
        image_bindings=native_loan.image_delivery_bindings,
        resource_database_ocr=(resource_database_ocr is True and caller.origin.origin_kind is TaskOriginKind.MODULE
                               and caller.origin.owner.owner_namespace == "desktop.module"),
    )
    try:
        if type(request) is not StandardTaskSubmitRequest:
            request = parse_standard_task_request(request)
        if type(request) is not StandardTaskSubmitRequest:
            raise ValueError("private tools require a Task submit request")
        if any(package.binding.delivery_profile != "json_only" for package in native_loan.packages):
            raise ValueError("private tool transport requires explicit JSON-only delivery")
        grants = native_loan.image_delivery_bindings
        if grants:
            origin = caller.origin
            if (origin.origin_kind, origin.owner.owner_namespace) not in {
                (TaskOriginKind.MODULE, "desktop.module"), (TaskOriginKind.COMPONENT, "desktop.component"),
            }:
                raise ValueError("tool image delivery requires a native owner-scoped loan")
            declared = {(package.manifest.package_id, package.manifest.package_version, package.manifest.package_digest,
                         tool.handler_ref, tool.host_operation): tool.max_result_bytes
                        for package in native_loan.packages for tool in package.manifest.tools}
            if (len({grant.identity for grant in grants}) != len(grants)
                    or any(declared.get(grant.identity) != grant.max_result_bytes for grant in grants)):
                raise ValueError("tool image delivery grant differs from the frozen handlers")
        registrations = tuple(build_tool_package_runtime_registration(
            entry_ref=package.entry.entry_ref,
            manifest=package.manifest,
            binding=package.binding,
            profiles=package.profiles,
            transport=transport,
            verification_state=ManagedRuntimeVerificationState.UNTESTED,
        ) for package in native_loan.packages)
        bundle = ManagedRuntimeMaterializer(
            tool_package_registrations=registrations,
        ).materialize_task_tool_packages(declarations=tuple(
            package.entry for package in native_loan.packages))
        selection = None
        if sequence_skill_pin is not None:
            from .sequence_skill_transport import InstalledTaskSkill, request_material

            def request_skill(execution_id, kind, **fields):
                attachment = loan["attachment"]
                root = attachment.host_skill_execution(execution_id, kind)
                result = request_material(gateway, PRIVATE_TOOL_HOST_ROUTE_PREFIX + native_loan.loan_id,
                    PRIVATE_TOOL_HOST_OPERATION, {"kind": "sequence_skill_" + kind,
                        "loan_id": native_loan.loan_id, "root": root, "execution_id": execution_id, **fields})
                if kind != "terminal":
                    attachment.host_skill_execution(execution_id, kind)
                return result

            selection = InstalledTaskSkill(sequence_skill_pin, request_skill)
        def release():
            attachment = loan["attachment"]
            transport.release(attachment.host_release_binding())
            if on_released is not None:
                on_released(native_loan.loan_id, attachment)

        attachment = TrustedTaskToolAttachment.create(
            caller=caller,
            task_port_ref=request.task_port_ref,
            caller_idempotency_key=request.caller_idempotency_key,
            declaration_sha256=(canonical_sha256({
                "declaration_sha256": native_loan.declaration_sha256,
                "image_delivery_bindings": [item.model_dump(mode="json")
                    for item in sorted(grants, key=lambda item: item.identity)],
            }) if grants else native_loan.declaration_sha256),
            bundle=bundle,
            release=release,
            sequence_skill=selection,
            take_image=transport.take_image if grants else None,
            record_image_receipt=transport.record_image_receipt if grants else None,
            monitor_alerts=(transport.monitoring_alerts if caller.origin.origin_kind is TaskOriginKind.MODULE
                and any(tool.host_operation == "sequence.mcp.execute" for package in native_loan.packages
                        for tool in package.manifest.tools) else None),
        )
    except Exception as error:
        # No call into task admission has happened yet. Report this positive
        # proof even when parsing/materialization fails before an attachment exists.
        try:
            transport.release({"reason": "unadmitted", "root": None})
        except Exception as cleanup_error:
            raise PrivateToolLoanNotAdopted(PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION) from cleanup_error
        raise PrivateToolLoanNotAdopted(PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION) from error
    loan["attachment"] = attachment
    return attachment
