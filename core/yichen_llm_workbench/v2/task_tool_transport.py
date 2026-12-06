"""Private native-host docking for caller-owned tools, outside public Task JSON."""
from __future__ import annotations

import json
import threading
from collections.abc import Callable, Mapping
from typing import Literal

from pydantic import Field

from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from ..tool_package import ToolPackageManifest
from .budget import ToolAttemptReservationProfile
from .contracts import TaskOriginKind, WorkbenchV2Contract
from .management_catalog import ManagedToolPackageEntry
from .managed_runtime import (
    ManagedRuntimeMaterializer,
    ManagedRuntimeVerificationState,
    ToolPackageRuntimeBinding,
)
from .standard_port_contracts import (StandardTaskSubmitRequest, StandardTaskCancelResponse,
    StandardControlTaskCancelResponse)
from .standard_task_port import parse_standard_task_request
from .task_runtime_attachments import TrustedTaskToolAttachment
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


class NativeTaskToolLoan(WorkbenchV2Contract):
    """Authenticated native-envelope data, never itself an authorization grant."""

    schema_version: Literal["1.0"] = "1.0"
    loan_id: str = Field(pattern=_REF)
    declaration_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    packages: tuple[NativeTaskPackageDeclaration, ...] = Field(min_length=1, max_length=4096)


class PrivateTaskToolRetirementResponse(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    loan_id: str = Field(pattern=_REF)
    execution_ref: str = Field(pattern=_REF)
    released: bool


class SidecarTaskToolTransport:
    def __init__(
        self,
        gateway: SidecarHostGateway,
        *,
        loan_id: str,
        execution_binding: Callable[[str], Mapping[str, object]],
    ) -> None:
        self._gateway = gateway
        self._loan_id = loan_id
        self._execution_binding = execution_binding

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
        if (
            set(payload) != {"state", "response", "attachments"}
            or payload.get("state") != "completed"
            or not isinstance(payload.get("response"), dict)
            or payload.get("attachments") != []
        ):
            raise GenericPackageHostError("private tool host returned an invalid attempt state")
        # Keep the entire original receipt, including no-effect disposition and
        # Unknown responsibility. A queue ACK is not a ToolPackageV2HostResult.
        result = ToolPackageV2HostResult.model_validate_json(json.dumps(payload["response"]))
        if result.attempt_ref != request.attempt_ref:
            raise GenericPackageHostError("private tool result belongs to another Attempt")
        return GenericPackageTransportResponse(result=result)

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
                                       sequence_skill_pin=None):
    """The native composition root supplies both the caller and its borrowed tools."""
    if type(native_loan) is not NativeTaskToolLoan or caller.remote_provenance is not None:
        raise ValueError("private tool loans require the local trusted host envelope")
    loan = {}
    transport = SidecarTaskToolTransport(
        gateway,
        loan_id=native_loan.loan_id,
        execution_binding=lambda execution_id: loan["attachment"].host_execution_binding(execution_id),
    )
    try:
        if type(request) is not StandardTaskSubmitRequest:
            request = parse_standard_task_request(request)
        if type(request) is not StandardTaskSubmitRequest:
            raise ValueError("private tools require a Task submit request")
        if any(package.binding.delivery_profile != "json_only" for package in native_loan.packages):
            raise ValueError("private tool transport requires explicit JSON-only delivery")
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
            declaration_sha256=native_loan.declaration_sha256,
            bundle=bundle,
            release=release,
            sequence_skill=selection,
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
