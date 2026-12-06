from __future__ import annotations

import sys
import threading
import time
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType
from typing import Any, Callable, Literal, Self

from pydantic import Field, model_validator

from ...bootstrap_roots import WorkbenchRoots
from ...ocr import (
    DEEPSEEK_OCR_MODEL_ID,
    PP_OCR_MODEL_ID,
    OcrExecuteRequest,
    OcrExecutionPolicy,
    OcrExecutionResult,
    OcrModelDescriptor,
    OcrWorkerMaterializationLease,
    OcrWorkerDispatchState,
    WorkbenchOcrError,
    WorkbenchOcrRegistry,
    default_ocr_execution_policy,
)
from ...ocr_credentials import OcrContentCredentialStore
from ..artifacts import ArtifactEncoding
from ..generated_digests import create_with_digests
from ..budget import BudgetLimitVector, ToolAttemptReservationProfile
from ..furnace_client import FurnaceTransport
from ..furnace_ocr import FurnaceOcrRegistry
from ..contracts import (
    ArtifactRef,
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
    WorkbenchV2Contract,
    canonical_json_bytes,
)
from ..measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
)
from .descriptors import (
    ToolAvailabilityState,
    ToolCancellationSemantics,
    ToolEffectClass,
    ToolHealthSnapshot,
    ToolIdempotencySemantics,
    ToolOriginDescriptor,
    ToolSecurityDescriptor,
    ToolSourceKind,
    UnifiedToolDescriptor,
    canonical_tool_sha256,
)
from .execution_context import (
    TASK_ARTIFACT_ARGUMENT,
    TASK_ARTIFACT_SOURCE_CAPABILITY_REF,
    ToolBackendExecutionContext,
)
from .result_projection import (
    default_tool_output_projection_policy,
    tool_result_reservation_bytes,
)
from .tool_attempt_records import (
    ToolBackendOutcome,
    ToolBackendRequest,
)


PP_OCR_DESCRIPTOR_REF = "workbench.common.ocr.pp.v1"
DEEPSEEK_OCR_DESCRIPTOR_REF = "workbench.common.ocr.deepseek.v1"
OCR_EXECUTION_AUTHORITY_REF = "workbench.ocr.execution"
_OcrRegistry = WorkbenchOcrRegistry | FurnaceOcrRegistry
OCR_MANAGEMENT_AUTHORITY_REF = "workbench.ocr.management"
OCR_PERMISSION_REF = "workbench.ocr.read-task-artifact"
OCR_ASSET_SNAPSHOT_SCHEMA_VERSION: Literal["1.0"] = "1.0"

_SUPPORTED_IMAGE_MEDIA_TYPES = frozenset(
    {
        "image/bmp",
        "image/gif",
        "image/jpeg",
        "image/png",
        "image/tiff",
        "image/webp",
    }
)


class OcrToolAdapterError(RuntimeError):
    code = "llm.workbench.v2.ocr_tool_adapter_error"


class OcrToolAssetSnapshot(WorkbenchV2Contract):
    """Management-frozen PP-OCR capability and content identity."""

    schema_version: Literal["1.0"] = OCR_ASSET_SNAPSHOT_SCHEMA_VERSION
    model_id: Literal["pp-ocrv5-mobile-cpu"] = PP_OCR_MODEL_ID
    engine_version: str = Field(min_length=1, max_length=128)
    model_revision: str | None = Field(default=None, max_length=256)
    model_digest_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    dependency_digest_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    legacy_descriptor_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    policy_revision: int = Field(ge=1)
    timeout_ms: int = Field(ge=1, le=3_600_000)
    max_input_bytes: int = Field(ge=1)
    max_output_bytes: int = Field(ge=1)
    max_rss_bytes: int = Field(ge=1)
    checked_at_unix_ms: int = Field(ge=1)
    supports_images: Literal[True] = True
    supports_pdf: Literal[False] = False
    snapshot_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_snapshot(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"snapshot_sha256"})
        if canonical_tool_sha256(unsigned) != self.snapshot_sha256:
            raise ValueError("OCR asset snapshot digest does not match")
        return self

    @classmethod
    def from_probe(cls, probe: OcrModelDescriptor) -> Self:
        if (
            probe.model_id != PP_OCR_MODEL_ID
            or probe.availability != "available"
            or probe.engine_version is None
            or probe.model_digest_sha256 is None
            or probe.dependency_digest_sha256 is None
            or probe.supports_pdf
        ):
            raise OcrToolAdapterError(
                "PP-OCR probe is not an available image-only frozen snapshot"
            )
        values = {
            "schema_version": OCR_ASSET_SNAPSHOT_SCHEMA_VERSION,
            "model_id": PP_OCR_MODEL_ID,
            "engine_version": probe.engine_version,
            "model_revision": probe.model_revision,
            "model_digest_sha256": probe.model_digest_sha256,
            "dependency_digest_sha256": probe.dependency_digest_sha256,
            "legacy_descriptor_sha256": canonical_tool_sha256(
                probe.model_dump(mode="json")
            ),
            "policy_revision": probe.policy.policy_revision,
            "timeout_ms": probe.policy.timeout_ms,
            "max_input_bytes": probe.policy.max_input_bytes,
            "max_output_bytes": probe.policy.max_output_bytes,
            "max_rss_bytes": probe.policy.max_rss_bytes,
            "checked_at_unix_ms": probe.checked_at_unix_ms,
            "supports_images": True,
            "supports_pdf": False,
        }
        return cls(
            **values,
            snapshot_sha256=canonical_tool_sha256(values),
        )


def _source_artifact_schema() -> dict[str, Any]:
    return {
        "type": "object",
        "additionalProperties": False,
        "required": [TASK_ARTIFACT_ARGUMENT],
        "properties": {
            TASK_ARTIFACT_ARGUMENT: {
                "type": "object",
                "additionalProperties": False,
                "required": [
                    "artifact_ref",
                    "sha256",
                    "media_type",
                    "size_bytes",
                ],
                "properties": {
                    "artifact_ref": {"type": "string", "minLength": 1},
                    "sha256": {
                        "type": "string",
                        "pattern": "^[0-9a-f]{64}$",
                    },
                    "media_type": {"type": "string", "enum": sorted(_SUPPORTED_IMAGE_MEDIA_TYPES)},
                    "size_bytes": {"type": "integer", "minimum": 1},
                },
            }
        },
    }


def _output_schema() -> dict[str, Any]:
    return {
        "type": "object",
        "additionalProperties": True,
        "required": ["status", "model_id", "source_artifact"],
        "properties": {
            "status": {
                "type": "string",
                "enum": ["succeeded", "failed", "cancelled"],
            },
            "model_id": {"type": "string"},
            "source_artifact": {"type": "object"},
            "ocr_result": {"type": ["object", "null"]},
            "failure_code": {"type": ["string", "null"]},
        },
    }


def _tool_health(
    *,
    state: ToolAvailabilityState,
    checked_at_unix_ms: int,
    reason_code: str | None,
) -> ToolHealthSnapshot:
    return ToolHealthSnapshot.create(
        state=state,
        health_revision=1,
        checked_at_unix_ms=checked_at_unix_ms,
        reason_code=reason_code,
    )


def _descriptor(
    *,
    descriptor_ref: str,
    display_name: str,
    description: str,
    model_id: str,
    timeout_ms: int,
    health: ToolHealthSnapshot,
    managed_asset_refs: tuple[str, ...],
) -> UnifiedToolDescriptor:
    origin = ToolOriginDescriptor.create(
        source_kind=ToolSourceKind.COMMON,
        origin_ref=f"workbench.ocr.model.{model_id}",
        origin_authority_ref=OCR_MANAGEMENT_AUTHORITY_REF,
        execution_authority_ref=OCR_EXECUTION_AUTHORITY_REF,
        package_id=None,
        package_version=None,
        package_digest=None,
        package_handler_ref=None,
        package_host_operation=None,
        mcp_server_ref=None,
        mcp_configuration_sha256=None,
        skill_ref=None,
        delegated_descriptor_ref=None,
        managed_asset_refs=managed_asset_refs,
    )
    security = ToolSecurityDescriptor.create(
        authorization_policy_ref="workbench.tool.read-only-task-artifact.v1",
        permission_authority_ref=OCR_MANAGEMENT_AUTHORITY_REF,
        permission_refs=(OCR_PERMISSION_REF,),
        sandbox_policy_ref="workbench.ocr.local-worker.v1",
        network_policy_ref="workbench.network.offline.v1",
        credential_authority_ref=OCR_MANAGEMENT_AUTHORITY_REF,
        secret_material_visible_to_model=False,
    )
    return UnifiedToolDescriptor.create(
        descriptor_ref=descriptor_ref,
        descriptor_version=1,
        display_name=display_name,
        description=description,
        origin=origin,
        input_schema=_source_artifact_schema(),
        output_schema=_output_schema(),
        security=security,
        effect_class=ToolEffectClass.READ_ONLY,
        idempotency_semantics=ToolIdempotencySemantics.IDEMPOTENT,
        concurrency_class_ref="workbench.ocr.local-worker",
        cost_class_ref="workbench.ocr.local-cpu",
        rate_scope_ref="task-execution",
        retry_policy_ref="workbench.ocr.new-attempt-only.v1",
        timeout_ms=timeout_ms,
        cancellation_semantics=ToolCancellationSemantics.COOPERATIVE,
        output_projector_ref="workbench:v2:deterministic-envelope",
        output_projector_revision=1,
        required_capability_refs=(TASK_ARTIFACT_SOURCE_CAPABILITY_REF,),
        provided_capability_refs=("workbench.ocr.text-result.v1",),
        progressive_disclosure_tags=("ocr",),
        health=health,
    )


class PpOcrToolExecutionBackend:
    def __init__(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        snapshot: OcrToolAssetSnapshot | None,
        registry: _OcrRegistry,
        furnace_policy: OcrExecutionPolicy | None = None,
        wall_clock_ms: Callable[[], int] | None = None,
        monotonic_ns: Callable[[], int] | None = None,
    ) -> None:
        if (
            descriptor.descriptor_ref != PP_OCR_DESCRIPTOR_REF
            or descriptor.health.state is not ToolAvailabilityState.AVAILABLE
            or descriptor.effect_class is not ToolEffectClass.READ_ONLY
            or descriptor.cancellation_semantics
            is not ToolCancellationSemantics.COOPERATIVE
            or (snapshot is None) != (type(registry) is FurnaceOcrRegistry)
            or (snapshot is None) != (type(furnace_policy) is OcrExecutionPolicy)
            or (snapshot is not None and snapshot.model_id != PP_OCR_MODEL_ID)
            or (furnace_policy is not None and furnace_policy.timeout_ms != descriptor.timeout_ms)
        ):
            raise OcrToolAdapterError("PP-OCR backend lacks an available frozen descriptor")
        self.descriptor_ref = descriptor.descriptor_ref
        self._descriptor = descriptor
        self._snapshot = snapshot
        self._registry = registry
        self._furnace_policy = furnace_policy
        self._wall_clock_ms = wall_clock_ms or (lambda: time.time_ns() // 1_000_000)
        self._monotonic_ns = monotonic_ns or time.monotonic_ns

    def query(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        return None

    def reconcile(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        self._registry.reconcile_execution(
            request_id=self._ocr_request_id(request),
            attempt_fence_sha256=request.request_sha256,
        )
        return None

    def execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome:
        context.assert_request(request)
        source = self._source(request)
        started_ns = self._monotonic_ns()
        snapshot = self._snapshot
        route: dict[str, Any] = {}
        if snapshot is None:
            assert type(self._registry) is FurnaceOcrRegistry and self._furnace_policy is not None
            probe, owner_revision = self._registry.probe_for_execution(PP_OCR_MODEL_ID, policy=self._furnace_policy)
            if context.is_cancelled() or probe.availability != "available" or owner_revision is None:
                cancelled = context.is_cancelled()
                return self._known_outcome(
                    request=request, source=source, snapshot=None,
                    status="cancelled" if cancelled else "failed", result=None,
                    failure_code=("llm.workbench.ocr.cancelled" if cancelled else
                                  probe.reason_code or "llm.workbench.ocr.model_unavailable"),
                    executed=False, wall_time_ms=max(0, (self._monotonic_ns() - started_ns) // 1_000_000),
                )
            snapshot = OcrToolAssetSnapshot.from_probe(probe)
            route["owner_revision"] = owner_revision
        materialization = context.materialize_source(source)
        input_path = materialization.__enter__()
        lease = OcrWorkerMaterializationLease(
            lambda: materialization.__exit__(None, None, None)
        )
        try:
            ocr_request = self._ocr_request(
                request=request,
                source=source,
                snapshot=snapshot,
                input_path=input_path,
                timeout_ms=min(
                    snapshot.timeout_ms,
                    context.remaining_timeout_ms(),
                ),
            )
            try:
                result = self._registry.execute(
                    ocr_request.model_dump(mode="json"),
                    cancelled=context.cancellation,
                    frozen_only=True,
                    attempt_fence_sha256=request.request_sha256,
                    materialization_lease=lease,
                    **route,
                )
            except WorkbenchOcrError as error:
                if error.worker_dispatch_state is OcrWorkerDispatchState.UNKNOWN:
                    raise
                executed = (
                    error.worker_dispatch_state is OcrWorkerDispatchState.STARTED
                )
                status: Literal["failed", "cancelled"] = (
                    "cancelled"
                    if context.is_cancelled()
                    or error.code == "llm.workbench.ocr.cancelled"
                    else "failed"
                )
                return self._known_outcome(
                    request=request,
                    source=source,
                    snapshot=snapshot,
                    status=status,
                    result=None,
                    failure_code=error.code,
                    executed=executed,
                    wall_time_ms=max(
                        0,
                        (self._monotonic_ns() - started_ns) // 1_000_000,
                    ),
                )
            parsed = OcrExecutionResult.model_validate(result).model_dump(mode="json")
            return self._known_outcome(
                request=request,
                source=source,
                snapshot=snapshot,
                status="succeeded",
                result=parsed,
                failure_code=None,
                executed=True,
                wall_time_ms=parsed["wall_time_ms"],
            )
        finally:
            lease.release_from_adapter()

    def _source(self, request: ToolBackendRequest) -> ArtifactRef:
        if request.descriptor_ref != self.descriptor_ref or len(request.source_artifacts) != 1:
            raise OcrToolAdapterError("PP-OCR request lacks one frozen source artifact")
        try:
            selected = ArtifactRef.model_validate(
                dict(request.arguments[TASK_ARTIFACT_ARGUMENT])
            )
        except (KeyError, TypeError, ValueError) as error:
            raise OcrToolAdapterError("PP-OCR arguments lack a canonical source") from error
        source = request.source_artifacts[0]
        maximum = self._snapshot.max_input_bytes if self._snapshot is not None else self._furnace_policy.max_input_bytes
        if (
            selected != source
            or source.media_type not in _SUPPORTED_IMAGE_MEDIA_TYPES
            or source.size_bytes < 1
            or source.size_bytes > maximum
        ):
            raise OcrToolAdapterError("PP-OCR source escaped its frozen image fence")
        return source

    def _ocr_request(
        self,
        *,
        request: ToolBackendRequest,
        source: ArtifactRef,
        snapshot: OcrToolAssetSnapshot,
        input_path: str,
        timeout_ms: int,
    ) -> OcrExecuteRequest:
        return OcrExecuteRequest.model_validate({
            "request_id": self._ocr_request_id(request),
            "model_id": PP_OCR_MODEL_ID,
            "input_path": input_path,
            "source_sha256": source.sha256,
            "expected_engine_version": snapshot.engine_version,
            "expected_model_revision": snapshot.model_revision,
            "model_digest_sha256": snapshot.model_digest_sha256,
            "dependency_digest_sha256": snapshot.dependency_digest_sha256,
            "policy_revision": snapshot.policy_revision,
            "timeout_ms": timeout_ms,
            "max_input_bytes": snapshot.max_input_bytes,
            "max_output_bytes": snapshot.max_output_bytes,
            "max_rss_bytes": snapshot.max_rss_bytes,
            "continuation_hint": None,
        })

    @staticmethod
    def _ocr_request_id(request: ToolBackendRequest) -> str:
        return "ocr-" + request.request_sha256[:48]

    def _known_outcome(
        self,
        *,
        request: ToolBackendRequest,
        source: ArtifactRef,
        snapshot: OcrToolAssetSnapshot | None,
        status: Literal["succeeded", "failed", "cancelled"],
        result: dict[str, Any] | None,
        failure_code: str | None,
        executed: bool,
        wall_time_ms: int,
    ) -> ToolBackendOutcome:
        snapshot_sha256 = None if snapshot is None else snapshot.snapshot_sha256
        payload = {
            "schema_version": "1.0",
            "status": status,
            "model_id": PP_OCR_MODEL_ID,
            "asset_snapshot_sha256": snapshot_sha256,
            "source_artifact": source.model_dump(mode="json"),
            "ocr_result": result,
            "failure_code": failure_code,
        }
        completed_at = self._wall_clock_ms()
        receipt_material = {
            "schema_version": "1.0",
            "attempt_ref": request.attempt_ref,
            "backend_request_sha256": request.request_sha256,
            "asset_snapshot_sha256": snapshot_sha256,
            "source_sha256": source.sha256,
            "status": status,
            "executed": executed,
            "failure_code": failure_code,
            "completed_at_unix_ms": completed_at,
        }
        receipt_sha256 = canonical_tool_sha256(receipt_material)
        receipt_ref = f"ocr-receipt:{receipt_sha256}"
        measured_wall = max(0, wall_time_ms)
        payload_size = len(canonical_json_bytes(payload))
        # B09 owns canonical output persistence; this backend only returns payload.
        usage = MeasuredBudgetVector.known_zero(
            wall_time_ms=measured_wall,
            active_time_ms=measured_wall,
            tool_cost_units=1 if executed else 0,
            artifact_bytes=0,
            step_working_set_bytes=(source.size_bytes if snapshot is not None else 0) + payload_size,
        )
        provenance_values = {
            "schema_version": "1.0",
            "authority_ref": OCR_EXECUTION_AUTHORITY_REF,
            "source_kind": MeasurementSourceKind.TOOL_RECEIPT,
            "source_receipt_ref": receipt_ref,
            "source_receipt_sha256": receipt_sha256,
            "attempt_ref": request.attempt_ref,
            "generation": request.generation,
            "method_ref": "workbench.ocr.pp.local-receipt.v2",
            "measured_at_unix_ms": completed_at,
            "cumulative": True,
        }
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            **provenance_values,
        )
        state = {
            "succeeded": ToolAttemptState.SUCCEEDED,
            "failed": ToolAttemptState.FAILED,
            "cancelled": ToolAttemptState.CANCELLED,
        }[status]
        disposition = (
            ToolExecutionDisposition.EXECUTED_NO_EFFECT
            if executed
            else ToolExecutionDisposition.NOT_EXECUTED
        )
        error = (
            None
            if failure_code is None
            else ErrorEnvelope(
                code=failure_code,
                message="local PP-OCR execution did not complete successfully",
                retryable=False,
                details={
                    "descriptor_ref": self.descriptor_ref,
                    "asset_snapshot_sha256": snapshot_sha256,
                },
                cause_ref=None,
            )
        )
        return ToolBackendOutcome.create(
            attempt_ref=request.attempt_ref,
            result_ref=f"ocr-result:{canonical_tool_sha256(receipt_material)}",
            state=state,
            disposition=disposition,
            executed=executed,
            effect=False,
            effect_ref=None,
            outcome_known=True,
            retryable=False,
            retry_after_unix_ms=None,
            receipt_ref=receipt_ref,
            responsibility_receipt_ref=None,
            measurement_responsibility_receipt_ref=None,
            payload=payload,
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=usage,
            measurement_provenance=(provenance,),
            error=error,
            completed_at_unix_ms=completed_at,
        )


@dataclass(frozen=True, slots=True)
class _PpOcrProductionBinding:
    """The one production owner and runtime inputs trusted by this authority."""

    owner: object
    registry: _OcrRegistry
    credential_store: OcrContentCredentialStore | None
    backend: PpOcrToolExecutionBackend
    snapshot: OcrToolAssetSnapshot | None
    worker_program: str | None
    worker_script: Path | None
    worker_command: tuple[str, ...]
    furnace: FurnaceTransport | None


_OCR_PRODUCTION_OWNER_BINDING_CAPABILITY = object()


class PpOcrBackendIdentityAuthority:
    authority_ref = OCR_EXECUTION_AUTHORITY_REF

    __slots__ = (
        "_backend",
        "_descriptor",
        "_furnace_policy",
        "_production_binding",
        "_sealed",
        "_snapshot",
    )

    def __init__(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        snapshot: OcrToolAssetSnapshot | None,
        backend: PpOcrToolExecutionBackend,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        self._descriptor = descriptor
        self._snapshot = snapshot
        self._backend = backend
        self._furnace_policy = backend._furnace_policy
        self._production_binding: _PpOcrProductionBinding | None = None
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise OcrToolAdapterError("PP-OCR backend authority is sealed")
        object.__setattr__(self, name, value)

    def _bind_production_owner(
        self,
        *,
        owner: object,
        registry: _OcrRegistry,
        credential_store: OcrContentCredentialStore | None,
        worker_program: str | None,
        worker_script: Path | None,
        worker_command: tuple[str, ...],
        furnace: FurnaceTransport | None,
        _capability: object,
    ) -> None:
        if _capability is not _OCR_PRODUCTION_OWNER_BINDING_CAPABILITY:
            raise OcrToolAdapterError("PP-OCR production binding is not authorized")
        if self._production_binding is not None:
            raise OcrToolAdapterError("PP-OCR production binding cannot be rebound")
        physical_exact = (
            type(registry) is WorkbenchOcrRegistry and type(credential_store) is OcrContentCredentialStore
            if furnace is None else
            type(registry) is FurnaceOcrRegistry and registry.transport is furnace and credential_store is None
        )
        if (
            not physical_exact
            or self._backend._registry is not registry
            or self._backend._snapshot is not self._snapshot
            or tuple(worker_command) != worker_command
        ):
            raise OcrToolAdapterError("PP-OCR production binding is not exact")
        object.__setattr__(
            self,
            "_production_binding",
            _PpOcrProductionBinding(
                owner=owner,
                registry=registry,
                credential_store=credential_store,
                backend=self._backend,
                snapshot=self._snapshot,
                worker_program=worker_program,
                worker_script=worker_script,
                worker_command=worker_command,
                furnace=furnace,
            ),
        )

    def verify_backend_identity(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        backend: object,
    ) -> bool:
        if not (
            type(backend) is PpOcrToolExecutionBackend
            and backend is self._backend
            and descriptor == self._descriptor
            and backend._descriptor == descriptor
            and backend._snapshot is self._snapshot
            and backend._furnace_policy is self._furnace_policy
            and type(backend._registry) in {WorkbenchOcrRegistry, FurnaceOcrRegistry}
        ):
            return False
        binding = self._production_binding
        if binding is None:
            return type(backend._registry) is WorkbenchOcrRegistry
        owner = binding.owner
        return bool(
            type(owner) is ManagedOcrProductionOwner
            and binding.backend is backend
            and binding.snapshot is self._snapshot
            and owner._verify_authority_binding(
                authority=self,
                binding=binding,
            )
        )


@dataclass(frozen=True, slots=True)
class ManagedOcrToolComponents:
    descriptors: tuple[UnifiedToolDescriptor, ...]
    attempt_reservation_profiles: tuple[ToolAttemptReservationProfile, ...]
    backends: Mapping[str, PpOcrToolExecutionBackend]
    backend_identity_authorities: Mapping[str, PpOcrBackendIdentityAuthority]
    pp_asset_snapshot: OcrToolAssetSnapshot | None

    def __post_init__(self) -> None:
        if tuple(item.descriptor_ref for item in self.descriptors) != tuple(
            sorted(item.descriptor_ref for item in self.descriptors)
        ):
            raise OcrToolAdapterError("OCR management descriptors are not sorted")
        if tuple(
            item.descriptor_ref for item in self.attempt_reservation_profiles
        ) != tuple(item.descriptor_ref for item in self.descriptors):
            raise OcrToolAdapterError(
                "OCR Attempt profiles do not exactly cover the descriptor catalog"
            )
        for descriptor, profile in zip(
            self.descriptors,
            self.attempt_reservation_profiles,
            strict=True,
        ):
            if (
                profile.descriptor_sha256 != descriptor.descriptor_sha256
                or profile.cost_class_ref != descriptor.cost_class_ref
                or profile.rate_scope_ref != descriptor.rate_scope_ref
                or profile.retry_policy_ref != descriptor.retry_policy_ref
                or profile.timeout_ms != descriptor.timeout_ms
            ):
                raise OcrToolAdapterError(
                    "OCR Attempt profile differs from its descriptor"
                )
        runnable = tuple(
            item
            for item in self.descriptors
            if item.health.state is ToolAvailabilityState.AVAILABLE
        )
        if set(self.backends) != {item.descriptor_ref for item in runnable}:
            raise OcrToolAdapterError("OCR backend catalog differs from available descriptors")
        object.__setattr__(self, "backends", MappingProxyType(dict(self.backends)))
        object.__setattr__(
            self,
            "backend_identity_authorities",
            MappingProxyType(dict(self.backend_identity_authorities)),
        )

    def to_managed_non_web_tool_bundle(self):
        from ..production_config import ManagedNonWebToolBundle

        return ManagedNonWebToolBundle(
            descriptors=self.descriptors,
            attempt_reservation_profiles=self.attempt_reservation_profiles,
            backends=self.backends,
            backend_identity_authorities=self.backend_identity_authorities,
        )


@dataclass(frozen=True, slots=True)
class _ManagedOcrProductionProvenance:
    """Management-frozen facts which the production owner must never rebind."""

    roots: WorkbenchRoots
    credential_root: Path
    registry: _OcrRegistry
    components: ManagedOcrToolComponents
    credential_store: OcrContentCredentialStore | None
    worker_program: str | None
    worker_script: Path | None
    worker_command: tuple[str, ...]
    furnace: FurnaceTransport | None
    pp_backend: PpOcrToolExecutionBackend | None
    pp_authority: PpOcrBackendIdentityAuthority | None
    pp_asset_snapshot: OcrToolAssetSnapshot | None


def build_managed_ocr_tool_components(
    *,
    registry: _OcrRegistry,
    pp_policy: OcrExecutionPolicy,
    checked_at_unix_ms: int | None = None,
    prepare_pp: bool = True,
    wall_clock_ms: Callable[[], int] | None = None,
    monotonic_ns: Callable[[], int] | None = None,
    _frozen_pp_probe: OcrModelDescriptor | None = None,
) -> ManagedOcrToolComponents:
    """Register the managed tool without preparing model contents in the caller."""

    checked_at = checked_at_unix_ms or max(1, time.time_ns() // 1_000_000)
    delegated = type(registry) is FurnaceOcrRegistry
    if delegated:
        if prepare_pp or _frozen_pp_probe is not None:
            raise OcrToolAdapterError("only Furnace prepares a delegated OCR model")
        pp_probe = None
    elif _frozen_pp_probe is None:
        if prepare_pp:
            registry.prepare_model_now(PP_OCR_MODEL_ID)
        pp_probe = registry.probe(
            PP_OCR_MODEL_ID,
            policy=pp_policy,
            checked_at_unix_ms=checked_at,
        )
    else:
        if prepare_pp or _frozen_pp_probe.model_id != PP_OCR_MODEL_ID:
            raise OcrToolAdapterError("frozen PP-OCR management probe is invalid")
        pp_probe = _frozen_pp_probe
    snapshot = (
        OcrToolAssetSnapshot.from_probe(pp_probe)
        if pp_probe is not None and pp_probe.availability == "available" and not pp_probe.supports_pdf
        else None
    )
    runnable = delegated or snapshot is not None
    pp_reason = (pp_probe.reason_code if pp_probe is not None else None) or "llm.workbench.ocr.pp_v2_dormant"
    if pp_probe is not None:
        pp_policy = pp_probe.policy
    pp_health = _tool_health(
        state=(
            ToolAvailabilityState.AVAILABLE
            if runnable
            else ToolAvailabilityState.DORMANT
        ),
        checked_at_unix_ms=checked_at,
        reason_code=None if runnable else pp_reason,
    )
    pp_descriptor = _descriptor(
        descriptor_ref=PP_OCR_DESCRIPTOR_REF,
        display_name="图像文字识别（PP-OCR）",
        description=("识别当前任务步骤中一个标准图像产物内的文字。星核熔炉在执行前核验模型，未就绪时不运行。"
                     if delegated else "识别当前任务步骤中一个标准图像产物内的文字。"),
        model_id=PP_OCR_MODEL_ID,
        timeout_ms=pp_policy.timeout_ms,
        health=pp_health,
        managed_asset_refs=(
            (f"furnace-ocr-model:{PP_OCR_MODEL_ID}",) if delegated else
            (f"ocr-snapshot:{snapshot.snapshot_sha256}",) if snapshot is not None else ()
        ),
    )
    deepseek_policy = default_ocr_execution_policy(DEEPSEEK_OCR_MODEL_ID)
    deepseek_descriptor = _descriptor(
        descriptor_ref=DEEPSEEK_OCR_DESCRIPTOR_REF,
        display_name="图像文字识别（DeepSeek OCR）",
        description="托管的 DeepSeek OCR 候选；具备合格的 CUDA 快照前保持未激活。",
        model_id=DEEPSEEK_OCR_MODEL_ID,
        timeout_ms=deepseek_policy.timeout_ms,
        health=_tool_health(
            state=ToolAvailabilityState.DORMANT,
            checked_at_unix_ms=checked_at,
            reason_code="llm.workbench.ocr.deepseek_v2_dormant",
        ),
        managed_asset_refs=(),
    )
    policies_by_descriptor = {
        pp_descriptor.descriptor_ref: pp_policy,
        deepseek_descriptor.descriptor_ref: deepseek_policy,
    }
    profiles = tuple(
        ToolAttemptReservationProfile.create(
            profile_ref=f"budget-profile:{descriptor.descriptor_ref}.v2",
            descriptor_ref=descriptor.descriptor_ref,
            descriptor_sha256=descriptor.descriptor_sha256,
            cost_class_ref=descriptor.cost_class_ref,
            rate_scope_ref=descriptor.rate_scope_ref,
            retry_policy_ref=descriptor.retry_policy_ref,
            timeout_ms=descriptor.timeout_ms,
            reservation=BudgetLimitVector.from_overrides(
                wall_time_ms=policies_by_descriptor[
                    descriptor.descriptor_ref
                ].timeout_ms,
                active_time_ms=policies_by_descriptor[
                    descriptor.descriptor_ref
                ].timeout_ms,
                tool_cost_units=1,
                **tool_result_reservation_bytes(
                    canonical_max_bytes=(
                        policies_by_descriptor[descriptor.descriptor_ref].max_output_bytes
                        + 64 * 1024
                    ),
                    policy=default_tool_output_projection_policy(),
                ),
                step_working_set_bytes=(
                    policies_by_descriptor[
                        descriptor.descriptor_ref
                    ].max_input_bytes
                    + policies_by_descriptor[
                        descriptor.descriptor_ref
                    ].max_output_bytes
                    + 64 * 1024
                ),
            ),
        )
        for descriptor in sorted(
            (deepseek_descriptor, pp_descriptor),
            key=lambda item: item.descriptor_ref,
        )
    )
    backends: dict[str, PpOcrToolExecutionBackend] = {}
    authorities: dict[str, PpOcrBackendIdentityAuthority] = {}
    if runnable:
        backend = PpOcrToolExecutionBackend(
            descriptor=pp_descriptor,
            snapshot=snapshot,
            registry=registry,
            furnace_policy=pp_policy if delegated else None,
            wall_clock_ms=wall_clock_ms,
            monotonic_ns=monotonic_ns,
        )
        authority = PpOcrBackendIdentityAuthority(
            descriptor=pp_descriptor,
            snapshot=snapshot,
            backend=backend,
        )
        backends[pp_descriptor.descriptor_ref] = backend
        authorities[authority.authority_ref] = authority
    return ManagedOcrToolComponents(
        descriptors=tuple(sorted((deepseek_descriptor, pp_descriptor), key=lambda item: item.descriptor_ref)),
        attempt_reservation_profiles=profiles,
        backends=backends,
        backend_identity_authorities=authorities,
        pp_asset_snapshot=snapshot,
    )


class ManagedOcrProductionOwner:
    """Exact frozen OCR registry owner for one production assembly."""

    __slots__ = (
        "_closed",
        "_lock",
        "_opened",
        "_provenance",
        "_sealed",
    )

    def __init__(
        self,
        *,
        roots: WorkbenchRoots,
        credential_root: Path,
        registry: _OcrRegistry,
        components: ManagedOcrToolComponents,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        furnace = registry.transport if type(registry) is FurnaceOcrRegistry else None
        credential_store = getattr(registry, "_credentials", None)
        backend = components.backends.get(PP_OCR_DESCRIPTOR_REF)
        authority = components.backend_identity_authorities.get(
            OCR_EXECUTION_AUTHORITY_REF
        )
        if backend is None:
            if (
                authority is not None
                or components.pp_asset_snapshot is not None
                or components.backend_identity_authorities
            ):
                raise OcrToolAdapterError(
                    "dormant production PP-OCR components have a foreign authority"
                )
            pp_authority: PpOcrBackendIdentityAuthority | None = None
        else:
            if (
                type(backend) is not PpOcrToolExecutionBackend
                or type(authority) is not PpOcrBackendIdentityAuthority
                or (components.pp_asset_snapshot is None) != (furnace is not None)
            ):
                raise OcrToolAdapterError(
                    "available production PP-OCR components are not exact"
                )
            pp_authority = authority
        if furnace is None and type(credential_store) is not OcrContentCredentialStore:
            raise OcrToolAdapterError("production OCR credential store is foreign")
        object.__setattr__(
            self,
            "_provenance",
            _ManagedOcrProductionProvenance(
                roots=roots,
                credential_root=credential_root.resolve(),
                registry=registry,
                components=components,
                credential_store=credential_store,
                worker_program=getattr(registry, "worker_program", None),
                worker_script=getattr(registry, "worker_script", None),
                worker_command=tuple(getattr(registry, "worker_command", ())),
                furnace=furnace,
                pp_backend=backend,
                pp_authority=pp_authority,
                pp_asset_snapshot=components.pp_asset_snapshot,
            ),
        )
        object.__setattr__(self, "_opened", False)
        object.__setattr__(self, "_closed", False)
        object.__setattr__(self, "_lock", threading.RLock())
        self._verify_provenance(require_authority_binding=False)
        if backend is not None:
            assert pp_authority is not None
            provenance = self._provenance
            pp_authority._bind_production_owner(
                owner=self,
                registry=provenance.registry,
                credential_store=provenance.credential_store,
                worker_program=provenance.worker_program,
                worker_script=provenance.worker_script,
                worker_command=provenance.worker_command,
                furnace=provenance.furnace,
                _capability=_OCR_PRODUCTION_OWNER_BINDING_CAPABILITY,
            )
            self._verify_provenance(require_authority_binding=True)
        registry.seal_for_production()
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise OcrToolAdapterError("production OCR owner is sealed")
        object.__setattr__(self, name, value)

    @classmethod
    def prepare(
        cls,
        *,
        roots: WorkbenchRoots,
        credential_root: Path,
        pp_policy: OcrExecutionPolicy,
        checked_at_unix_ms: int,
        wall_clock_ms: Callable[[], int] | None = None,
        monotonic_ns: Callable[[], int] | None = None,
    ) -> "ManagedOcrProductionOwner":
        if type(roots) is not WorkbenchRoots:
            raise OcrToolAdapterError("production OCR roots are not trusted")
        cache = roots._channel_cache
        furnace = None if cache is None else cache.providers.furnace
        if furnace is None and getattr(sys, "frozen", False):
            raise OcrToolAdapterError("packaged OCR requires the authenticated Furnace transport")
        registry = (FurnaceOcrRegistry(furnace) if furnace is not None else WorkbenchOcrRegistry(
            roots.resource_root, ocr_runtime_root=roots.ocr_runtime_root,
            model_asset_root=roots.model_asset_root, credential_root=credential_root,
        ))
        try:
            probe = registry.freeze_model_for_management(
                PP_OCR_MODEL_ID,
                policy=pp_policy,
                checked_at_unix_ms=checked_at_unix_ms,
            ) if furnace is None else None
            components = build_managed_ocr_tool_components(
                registry=registry,
                pp_policy=pp_policy,
                checked_at_unix_ms=checked_at_unix_ms,
                prepare_pp=False,
                wall_clock_ms=wall_clock_ms,
                monotonic_ns=monotonic_ns,
                _frozen_pp_probe=probe,
            )
            if components.pp_asset_snapshot is not None:
                registry.update_snapshot_pins(
                    {
                        (
                            PP_OCR_MODEL_ID,
                            components.pp_asset_snapshot.model_digest_sha256,
                        )
                    }
                )
            return cls(
                roots=roots,
                credential_root=credential_root,
                registry=registry,
                components=components,
            )
        except BaseException as error:
            try:
                registry.stop()
            except Exception as cleanup_error:
                error.add_note(
                    "production OCR preparation cleanup failed: "
                    + type(cleanup_error).__name__
                )
            raise

    def open(self) -> None:
        with self._lock:
            if self._closed:
                raise OcrToolAdapterError("production OCR owner is already closed")
            self._verify_provenance()
            object.__setattr__(self, "_opened", True)

    def stop(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._verify_provenance()
            provenance = self._provenance
            provenance.registry.stop()
            if provenance.registry.active_worker_count != 0:
                raise OcrToolAdapterError(
                    "production OCR workers remained active after owner stop"
                )
            if provenance.credential_store is not None and provenance.credential_store.preparer_thread_active:
                raise OcrToolAdapterError(
                    "production OCR preparer remained live after owner stop"
                )
            self._verify_provenance()
            object.__setattr__(self, "_opened", False)
            object.__setattr__(self, "_closed", True)

    @property
    def registry(self) -> _OcrRegistry:
        return self._provenance.registry

    @property
    def components(self) -> ManagedOcrToolComponents:
        return self._provenance.components

    @property
    def opened(self) -> bool:
        with self._lock:
            return self._opened and not self._closed

    @property
    def closed(self) -> bool:
        with self._lock:
            return self._closed

    def _verify_provenance(
        self,
        *,
        require_authority_binding: bool = True,
    ) -> None:
        with self._lock:
            if not self._provenance_is_exact(
                require_authority_binding=require_authority_binding,
            ):
                raise OcrToolAdapterError(
                    "production OCR registry provenance is foreign or mutable"
                )

    def _verify_authority_binding(
        self,
        *,
        authority: PpOcrBackendIdentityAuthority,
        binding: _PpOcrProductionBinding,
    ) -> bool:
        with self._lock:
            provenance = self._provenance
            return bool(
                binding.owner is self
                and binding.registry is provenance.registry
                and binding.credential_store is provenance.credential_store
                and binding.backend is provenance.pp_backend
                and binding.snapshot is provenance.pp_asset_snapshot
                and binding.worker_program == provenance.worker_program
                and binding.worker_script == provenance.worker_script
                and binding.worker_command == provenance.worker_command
                and binding.furnace is provenance.furnace
                and authority is provenance.pp_authority
                and self._provenance_is_exact(require_authority_binding=True)
            )

    def _provenance_is_exact(
        self,
        *,
        require_authority_binding: bool = True,
    ) -> bool:
        provenance = self._provenance
        registry = provenance.registry
        roots = provenance.roots
        cache = roots._channel_cache
        authenticated_furnace = None if cache is None else cache.providers.furnace
        if provenance.furnace is not authenticated_furnace:
            return False
        credential_store = getattr(registry, "_credentials", None)
        expected_script = (
            roots.resource_root
            / "core"
            / "llm_core"
            / "ocr"
            / "worker.py"
        ).resolve()
        if authenticated_furnace is not None:
            if (type(registry) is not FurnaceOcrRegistry or registry.transport is not authenticated_furnace
                    or credential_store is not None or provenance.credential_store is not None
                    or provenance.worker_program is not None or provenance.worker_script is not None
                    or provenance.worker_command):
                return False
        elif (
            type(registry) is not WorkbenchOcrRegistry
            or registry.resource_root != roots.resource_root.resolve()
            or registry.ocr_runtime_root
            != (
                roots.ocr_runtime_root.resolve(strict=True)
                if roots.ocr_runtime_root is not None
                else None
            )
            or registry.model_asset_root
            != (
                roots.model_asset_root.resolve(strict=True)
                if roots.model_asset_root is not None
                else None
            )
            or type(credential_store) is not OcrContentCredentialStore
            or credential_store is not provenance.credential_store
            or credential_store.root != provenance.credential_root
            or credential_store.preparer_thread_active
            or registry.worker_program != provenance.worker_program
            or registry.worker_script != provenance.worker_script
            or tuple(registry.worker_command) != provenance.worker_command
            or (
                bool(getattr(sys, "frozen", False))
                and registry.worker_script is not None
            )
            or (
                not bool(getattr(sys, "frozen", False))
                and registry.worker_script != expected_script
            )
        ):
            return False
        backend = provenance.components.backends.get(PP_OCR_DESCRIPTOR_REF)
        authority = provenance.components.backend_identity_authorities.get(
            OCR_EXECUTION_AUTHORITY_REF
        )
        if backend is not provenance.pp_backend or authority is not provenance.pp_authority:
            return False
        if backend is None:
            return (
                authority is None
                and provenance.pp_asset_snapshot is None
            )
        if not (
            type(backend) is PpOcrToolExecutionBackend
            and type(authority) is PpOcrBackendIdentityAuthority
            and backend._registry is registry
            and backend._snapshot is provenance.pp_asset_snapshot
            and backend._descriptor.descriptor_ref == PP_OCR_DESCRIPTOR_REF
        ):
            return False
        if not require_authority_binding:
            return True
        binding = authority._production_binding
        return bool(
            binding is not None
            and binding.owner is self
            and binding.registry is registry
            and binding.credential_store is provenance.credential_store
            and binding.backend is backend
            and binding.snapshot is provenance.pp_asset_snapshot
            and binding.worker_program == provenance.worker_program
            and binding.worker_script == provenance.worker_script
            and binding.worker_command == provenance.worker_command
            and binding.furnace is provenance.furnace
        )

    def __reduce__(self):
        raise TypeError("production OCR owner cannot be serialized")


__all__ = [
    "DEEPSEEK_OCR_DESCRIPTOR_REF",
    "ManagedOcrToolComponents",
    "ManagedOcrProductionOwner",
    "OCR_EXECUTION_AUTHORITY_REF",
    "OcrToolAdapterError",
    "OcrToolAssetSnapshot",
    "PP_OCR_DESCRIPTOR_REF",
    "PpOcrBackendIdentityAuthority",
    "PpOcrToolExecutionBackend",
    "build_managed_ocr_tool_components",
]
