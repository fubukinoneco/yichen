from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Literal, Protocol

from pydantic import BaseModel, ConfigDict, Field, JsonValue, model_serializer, model_validator

from ...tool_package import ToolPackageManifest, ToolPackageTool
from ..artifacts import ArtifactEncoding
from ..contracts import (
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
)
from ..measurements import MeasuredBudgetVector, MeasurementProvenance
from ..tool_artifacts import CanonicalArtifactCommitReadback
from .bundled_tool_labels import BUNDLED_TOOL_LABELS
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
    canonical_tool_sha256 as canonical_sha256,
)
from .execution_gateway import (
    ToolBackendOutcome,
    ToolBackendRequest,
    ToolExecutionBackend,
    ToolGatewayDormantError,
)
from .execution_context import (
    ToolBackendExecutionContext,
    ToolExecutionControl,
)


PACKAGE_ADAPTER_SCHEMA_VERSION: Literal["1.0"] = "1.0"


class ToolPackageAdapterError(RuntimeError):
    code = "llm.workbench.v2.tool_package_adapter_error"


class ToolPackageHostDormantError(ToolGatewayDormantError):
    code = "llm.workbench.v2.tool_package_host_dormant"


class ToolPackageManagementBinding(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    host_authority_ref: str = Field(min_length=1, max_length=192)
    permission_authority_ref: str = Field(min_length=1, max_length=192)
    permission_refs: tuple[str, ...] = ()
    authorization_policy_ref: str = Field(min_length=1, max_length=192)
    sandbox_policy_ref: str = Field(min_length=1, max_length=192)
    network_policy_ref: str = Field(min_length=1, max_length=192)
    credential_authority_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    managed_asset_refs: tuple[str, ...] = ()
    v2_attempt_protocol_available: bool
    checked_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_sets(self) -> "ToolPackageManagementBinding":
        if tuple(sorted(set(self.permission_refs))) != self.permission_refs:
            raise ValueError("package permissions must be sorted and unique")
        if tuple(sorted(set(self.managed_asset_refs))) != self.managed_asset_refs:
            raise ValueError("package assets must be sorted and unique")
        return self


class ToolPackageDescriptorAdapter:
    """Management-time manifest adapter preserving package/host authority."""

    def adapt(
        self,
        manifest: ToolPackageManifest,
        binding: ToolPackageManagementBinding,
    ) -> tuple[UnifiedToolDescriptor, ...]:
        health = ToolHealthSnapshot.create(
            state=(
                ToolAvailabilityState.AVAILABLE
                if binding.v2_attempt_protocol_available
                else ToolAvailabilityState.DORMANT
            ),
            health_revision=1,
            checked_at_unix_ms=binding.checked_at_unix_ms,
            reason_code=(
                None
                if binding.v2_attempt_protocol_available
                else "tool_package_host_v2_protocol_absent"
            ),
        )
        descriptors = [
            self._adapt_tool(
                manifest=manifest,
                tool=tool,
                binding=binding,
                health=health,
            )
            for tool in manifest.tools
        ]
        return tuple(sorted(descriptors, key=lambda item: item.descriptor_ref))

    @staticmethod
    def _adapt_tool(
        *,
        manifest: ToolPackageManifest,
        tool: ToolPackageTool,
        binding: ToolPackageManagementBinding,
        health: ToolHealthSnapshot,
    ) -> UnifiedToolDescriptor:
        if tool.host_operation is None:
            raise ToolPackageAdapterError(
                "v2 Tool Package execution requires a managed host operation"
            )
        descriptor_ref = "tool-package:" + canonical_sha256(
            [
                manifest.package_id,
                manifest.package_version,
                manifest.package_digest,
                tool.handler_ref,
            ]
        )
        origin = ToolOriginDescriptor.create(
            source_kind=ToolSourceKind.TOOL_PACKAGE,
            origin_ref=f"tool-package:{manifest.package_id}",
            origin_authority_ref=f"module:{manifest.owner_module}",
            execution_authority_ref=binding.host_authority_ref,
            package_id=manifest.package_id,
            package_version=manifest.package_version,
            package_digest=manifest.package_digest,
            package_handler_ref=tool.handler_ref,
            package_host_operation=tool.host_operation,
            mcp_server_ref=None,
            mcp_configuration_sha256=None,
            skill_ref=None,
            delegated_descriptor_ref=None,
            managed_asset_refs=binding.managed_asset_refs,
        )
        security = ToolSecurityDescriptor.create(
            authorization_policy_ref=binding.authorization_policy_ref,
            permission_authority_ref=binding.permission_authority_ref,
            permission_refs=binding.permission_refs,
            sandbox_policy_ref=binding.sandbox_policy_ref,
            network_policy_ref=binding.network_policy_ref,
            credential_authority_ref=binding.credential_authority_ref,
            secret_material_visible_to_model=False,
        )
        disclosure_tags = [f"package:{manifest.package_id}"]
        if tool.exposure_scope is not None:
            disclosure_tags.append(f"scope:{tool.exposure_scope}")
        display_name, description = BUNDLED_TOOL_LABELS.get(
            (manifest.package_id, tool.handler_ref), (tool.name, tool.description)
        )
        return UnifiedToolDescriptor.create(
            descriptor_ref=descriptor_ref,
            descriptor_version=1,
            display_name=display_name,
            description=description,
            origin=origin,
            input_schema=tool.argument_schema,
            output_schema={"type": ["object", "array", "string", "number", "boolean", "null"]},
            security=security,
            effect_class=ToolEffectClass.EXTERNAL_EFFECT,
            idempotency_semantics=ToolIdempotencySemantics.QUERY_BEFORE_RETRY,
            concurrency_class_ref=f"package:{manifest.package_id}",
            cost_class_ref="package-cost:"
            + canonical_sha256(
                [manifest.package_digest, tool.handler_ref]
            ),
            rate_scope_ref=binding.host_authority_ref,
            retry_policy_ref="workbench:v2:query-before-retry",
            timeout_ms=tool.timeout_ms,
            cancellation_semantics=ToolCancellationSemantics.HOST_MANAGED,
            output_projector_ref="workbench:v2:deterministic-envelope",
            output_projector_revision=1,
            required_capability_refs=tuple(tool.required_capabilities),
            provided_capability_refs=(),
            progressive_disclosure_tags=tuple(sorted(disclosure_tags)),
            health=health,
        )


class ToolPackageV2HostResult(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    attempt_ref: str = Field(min_length=1, max_length=192)
    result_ref: str = Field(min_length=1, max_length=192)
    status: Literal[
        "succeeded",
        "failed",
        "cancelled",
        "outcome_unknown",
    ]
    disposition: str = Field(min_length=1, max_length=192)
    executed: bool | None
    effect: bool | None
    effect_ref: str | None = Field(default=None, min_length=1, max_length=192)
    outcome_known: bool
    receipt_ref: str | None = Field(default=None, min_length=1, max_length=192)
    responsibility_receipt_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    measurement_responsibility_receipt_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    retryable: bool
    retry_after_unix_ms: int | None = Field(default=None, ge=0)
    result: JsonValue
    cumulative_usage: MeasuredBudgetVector
    measurement_provenance: tuple[MeasurementProvenance, ...] = Field(
        min_length=1,
        max_length=16,
    )
    error: ErrorEnvelope | None
    completed_at_unix_ms: int = Field(ge=0)
    canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = Field(default=(), max_length=16)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if not self.canonical_artifact_commits:
            data.pop("canonical_artifact_commits", None)
        return data


class V2ToolPackageHost(Protocol):
    def query_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult | Mapping[str, Any] | None: ...

    def execute_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        host_operation: str,
        attempt_ref: str,
        idempotency_key: str,
        effect_receipt_ref: str,
        arguments: Mapping[str, JsonValue],
        timeout_ms: int,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult | Mapping[str, Any]: ...

    def reconcile_tool_attempt(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
        handler_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolPackageV2HostResult | Mapping[str, Any] | None: ...


REQUIRED_V2_HOST_METHODS = (
    "query_tool_attempt",
    "execute_tool_attempt",
    "reconcile_tool_attempt",
)


def package_host_v2_protocol_gaps(host: object) -> tuple[str, ...]:
    return tuple(
        name for name in REQUIRED_V2_HOST_METHODS if not callable(getattr(host, name, None))
    )


class ToolPackageExecutionBackend(ToolExecutionBackend):
    """Strict v2 host adapter; the legacy HostToolPackageGateway is dormant."""

    def __init__(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        host: V2ToolPackageHost,
    ) -> None:
        origin = descriptor.origin
        if origin.source_kind is not ToolSourceKind.TOOL_PACKAGE:
            raise ToolPackageAdapterError("descriptor is not a Tool Package")
        gaps = package_host_v2_protocol_gaps(host)
        if gaps:
            raise ToolPackageHostDormantError(
                "package host lacks v2 Attempt protocol: " + ", ".join(gaps)
            )
        self.descriptor_ref = descriptor.descriptor_ref
        self._descriptor = descriptor
        self._host = host

    def query(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        control = context.execution_control()
        control.assert_request(request)
        raw = self._host.query_tool_attempt(
            **self._identity(request),
            control=control,
        )
        return None if raw is None else self._map(request, raw)

    def execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome:
        context.assert_request(request)
        control = context.execution_control()
        control.assert_request(request)
        origin = self._descriptor.origin
        assert origin.package_host_operation is not None
        if control.current_owner_epoch is not None:
            execute_current = getattr(self._host, "execute_current_tool_attempt", None)
            if not callable(execute_current):
                raise ToolPackageHostDormantError("package host has no current-task dispatch protocol")
            raw = execute_current(
                **self._identity(request), host_operation=origin.package_host_operation,
                arguments=request.arguments, timeout_ms=control.remaining_timeout_ms(),
                control=control,
            )
            return self._map(request, raw)
        raw = self._host.execute_tool_attempt(
            **self._identity(request),
            host_operation=origin.package_host_operation,
            effect_receipt_ref=request.effect_receipt_ref,
            arguments=request.arguments,
            timeout_ms=control.remaining_timeout_ms(),
            control=control,
        )
        return self._map(request, raw)

    def reconcile(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        control = context.execution_control()
        control.assert_request(request)
        raw = self._host.reconcile_tool_attempt(
            **self._identity(request),
            control=control,
        )
        return None if raw is None else self._map(request, raw)

    def _identity(self, request: ToolBackendRequest) -> dict[str, Any]:
        origin = self._descriptor.origin
        assert origin.package_id is not None
        assert origin.package_version is not None
        assert origin.package_digest is not None
        assert origin.package_handler_ref is not None
        return {
            "package_id": origin.package_id,
            "package_version": origin.package_version,
            "package_digest": origin.package_digest,
            "handler_ref": origin.package_handler_ref,
            "attempt_ref": request.attempt_ref,
            "idempotency_key": request.idempotency_key,
        }

    def _map(
        self,
        request: ToolBackendRequest,
        raw: ToolPackageV2HostResult | Mapping[str, Any],
    ) -> ToolBackendOutcome:
        host = (
            raw
            if isinstance(raw, ToolPackageV2HostResult)
            else ToolPackageV2HostResult.model_validate(dict(raw))
        )
        if host.attempt_ref != request.attempt_ref:
            raise ToolPackageAdapterError("package host closed another Attempt")
        state, disposition = map_package_business_disposition(host)
        error = host.error
        if error is None and state in {
            ToolAttemptState.FAILED,
            ToolAttemptState.OUTCOME_UNKNOWN,
        }:
            unknown = state is ToolAttemptState.OUTCOME_UNKNOWN
            error = ErrorEnvelope(
                code="llm.tool_outcome_unknown" if unknown else "llm.tool_package.failed",
                message="package outcome requires reconciliation" if unknown else "package execution failed",
                retryable=host.retryable,
                details={"disposition": host.disposition},
                cause_ref=host.responsibility_receipt_ref if unknown else host.receipt_ref,
            )
        return ToolBackendOutcome.create(
            attempt_ref=host.attempt_ref,
            result_ref=host.result_ref,
            state=state,
            disposition=disposition,
            executed=host.executed,
            effect=host.effect,
            effect_ref=host.effect_ref,
            outcome_known=host.outcome_known,
            retryable=host.retryable,
            retry_after_unix_ms=host.retry_after_unix_ms,
            receipt_ref=host.receipt_ref,
            responsibility_receipt_ref=host.responsibility_receipt_ref,
            measurement_responsibility_receipt_ref=(
                host.measurement_responsibility_receipt_ref
            ),
            payload=host.model_dump(mode="json")["result"],
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=host.cumulative_usage,
            measurement_provenance=host.measurement_provenance,
            error=error,
            completed_at_unix_ms=host.completed_at_unix_ms,
            canonical_artifact_commits=host.canonical_artifact_commits,
        )


def map_package_business_disposition(
    host: ToolPackageV2HostResult,
) -> tuple[ToolAttemptState, ToolExecutionDisposition]:
    """Map business disposition without confusing no effect with no cost."""

    if host.status == "outcome_unknown":
        return (
            ToolAttemptState.OUTCOME_UNKNOWN,
            ToolExecutionDisposition.OUTCOME_UNKNOWN,
        )
    if host.disposition in {"validation_failed", "revision_conflict"}:
        if host.executed is not True or host.effect is not False:
            raise ToolPackageAdapterError(
                "correctable package result must be executed/no-effect"
            )
        return (
            ToolAttemptState.FAILED,
            ToolExecutionDisposition.EXECUTED_NO_EFFECT,
        )
    if host.status == "succeeded" and host.disposition in {"applied", "replayed"}:
        if host.executed is not True:
            raise ToolPackageAdapterError("successful package result was not executed")
        return (
            ToolAttemptState.SUCCEEDED,
            ToolExecutionDisposition.EXECUTED_WITH_EFFECT
            if host.effect
            else ToolExecutionDisposition.EXECUTED_NO_EFFECT,
        )
    if host.status == "cancelled":
        return (
            ToolAttemptState.CANCELLED,
            ToolExecutionDisposition.NOT_EXECUTED
            if host.executed is False
            else ToolExecutionDisposition.EXECUTED_WITH_EFFECT
            if host.effect
            else ToolExecutionDisposition.EXECUTED_NO_EFFECT,
        )
    if host.status == "failed":
        return (
            ToolAttemptState.FAILED,
            ToolExecutionDisposition.NOT_EXECUTED
            if host.executed is False
            else ToolExecutionDisposition.EXECUTED_WITH_EFFECT
            if host.effect
            else ToolExecutionDisposition.EXECUTED_NO_EFFECT,
        )
    raise ToolPackageAdapterError(
        f"unsupported Tool Package disposition: {host.status}/{host.disposition}"
    )


__all__ = [
    "PACKAGE_ADAPTER_SCHEMA_VERSION",
    "REQUIRED_V2_HOST_METHODS",
    "ToolPackageAdapterError",
    "ToolPackageDescriptorAdapter",
    "ToolPackageExecutionBackend",
    "ToolPackageHostDormantError",
    "ToolPackageManagementBinding",
    "ToolPackageV2HostResult",
    "V2ToolPackageHost",
    "map_package_business_disposition",
    "package_host_v2_protocol_gaps",
]
