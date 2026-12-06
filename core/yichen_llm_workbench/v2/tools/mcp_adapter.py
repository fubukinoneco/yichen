from __future__ import annotations

from typing import Literal, Protocol

from pydantic import Field, JsonValue, model_validator

from ..contracts import WorkbenchV2Contract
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
    _tool_json_ready,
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
from .registry import RuntimeToolMutationDenied


MCP_ADAPTER_SCHEMA_VERSION: Literal["1.0"] = "1.0"


class ManagedMCPToolSpec(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = MCP_ADAPTER_SCHEMA_VERSION
    server_ref: str = Field(min_length=1, max_length=192)
    server_configuration_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    managed_tool_ref: str = Field(min_length=1, max_length=192)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=4_096)
    input_schema: dict[str, JsonValue]
    output_schema: dict[str, JsonValue]
    execution_authority_ref: str = Field(min_length=1, max_length=192)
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
    required_capability_refs: tuple[str, ...] = ()
    timeout_ms: int = Field(ge=1, le=3_600_000)
    healthy: bool
    checked_at_unix_ms: int = Field(ge=0)
    spec_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_spec(self) -> "ManagedMCPToolSpec":
        for values in (
            self.permission_refs,
            self.managed_asset_refs,
            self.required_capability_refs,
        ):
            if tuple(sorted(set(values))) != values:
                raise ValueError("MCP spec sets must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"spec_sha256"})
        if canonical_sha256(unsigned) != self.spec_sha256:
            raise ValueError("managed MCP spec digest does not match")
        return self

    @classmethod
    def create(cls, **values: object) -> "ManagedMCPToolSpec":
        payload = {"schema_version": MCP_ADAPTER_SCHEMA_VERSION, **values}
        payload["spec_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class ManagedMCPDescriptorAdapter:
    def adapt(self, spec: ManagedMCPToolSpec) -> UnifiedToolDescriptor:
        descriptor_ref = "mcp-tool:" + canonical_sha256(
            [
                spec.server_ref,
                spec.server_configuration_sha256,
                spec.managed_tool_ref,
            ]
        )
        origin = ToolOriginDescriptor.create(
            source_kind=ToolSourceKind.MCP,
            origin_ref=spec.managed_tool_ref,
            origin_authority_ref=spec.server_ref,
            execution_authority_ref=spec.execution_authority_ref,
            package_id=None,
            package_version=None,
            package_digest=None,
            package_handler_ref=None,
            package_host_operation=None,
            mcp_server_ref=spec.server_ref,
            mcp_configuration_sha256=spec.server_configuration_sha256,
            skill_ref=None,
            delegated_descriptor_ref=None,
            managed_asset_refs=spec.managed_asset_refs,
        )
        security = ToolSecurityDescriptor.create(
            authorization_policy_ref=spec.authorization_policy_ref,
            permission_authority_ref=spec.permission_authority_ref,
            permission_refs=spec.permission_refs,
            sandbox_policy_ref=spec.sandbox_policy_ref,
            network_policy_ref=spec.network_policy_ref,
            credential_authority_ref=spec.credential_authority_ref,
            secret_material_visible_to_model=False,
        )
        health = ToolHealthSnapshot.create(
            state=(
                ToolAvailabilityState.AVAILABLE
                if spec.healthy
                else ToolAvailabilityState.DORMANT
            ),
            health_revision=1,
            checked_at_unix_ms=spec.checked_at_unix_ms,
            reason_code=None if spec.healthy else "managed_mcp_route_unhealthy",
        )
        return UnifiedToolDescriptor.create(
            descriptor_ref=descriptor_ref,
            descriptor_version=1,
            display_name=spec.display_name,
            description=spec.description,
            origin=origin,
            input_schema=_tool_json_ready(spec.input_schema),
            output_schema=_tool_json_ready(spec.output_schema),
            security=security,
            effect_class=ToolEffectClass.EXTERNAL_EFFECT,
            idempotency_semantics=ToolIdempotencySemantics.QUERY_BEFORE_RETRY,
            concurrency_class_ref="mcp-server:"
            + canonical_sha256(spec.server_ref),
            cost_class_ref="mcp-tool:"
            + canonical_sha256(spec.managed_tool_ref),
            rate_scope_ref="mcp-config:"
            + spec.server_configuration_sha256,
            retry_policy_ref="workbench:v2:query-before-retry",
            timeout_ms=spec.timeout_ms,
            cancellation_semantics=ToolCancellationSemantics.HOST_MANAGED,
            output_projector_ref="workbench:v2:deterministic-envelope",
            output_projector_revision=1,
            required_capability_refs=spec.required_capability_refs,
            provided_capability_refs=(),
            progressive_disclosure_tags=(
                "mcp:" + canonical_sha256(spec.server_ref),
            ),
            health=health,
        )

    @staticmethod
    def reject_runtime_connect(*_args: object, **_kwargs: object) -> None:
        raise RuntimeToolMutationDenied(
            "MCP routes are management-time configuration only"
        )


class ManagedMCPHost(Protocol):
    def query_managed_tool(
        self,
        *,
        server_ref: str,
        configuration_sha256: str,
        managed_tool_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolBackendOutcome | None: ...

    def execute_managed_tool(
        self,
        *,
        server_ref: str,
        configuration_sha256: str,
        managed_tool_ref: str,
        request: ToolBackendRequest,
        control: ToolExecutionControl,
    ) -> ToolBackendOutcome: ...

    def reconcile_managed_tool(
        self,
        *,
        server_ref: str,
        configuration_sha256: str,
        managed_tool_ref: str,
        attempt_ref: str,
        idempotency_key: str,
        control: ToolExecutionControl,
    ) -> ToolBackendOutcome | None: ...


class ManagedMCPExecutionBackend(ToolExecutionBackend):
    def __init__(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        host: ManagedMCPHost,
    ) -> None:
        if descriptor.origin.source_kind is not ToolSourceKind.MCP:
            raise ValueError("descriptor is not a managed MCP tool")
        required = (
            "query_managed_tool",
            "execute_managed_tool",
            "reconcile_managed_tool",
        )
        gaps = tuple(
            name
            for name in required
            if not callable(getattr(host, name, None))
        )
        if gaps:
            raise ToolGatewayDormantError(
                "managed MCP host lacks v2 Attempt protocol: "
                + ", ".join(gaps)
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
        outcome = self._host.query_managed_tool(
            **self._identity(request),
            control=control,
        )
        return self._validate_attempt(request, outcome)

    def execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome:
        context.assert_request(request)
        control = context.execution_control()
        control.assert_request(request)
        identity = self._identity(request)
        outcome = self._host.execute_managed_tool(
            server_ref=identity["server_ref"],
            configuration_sha256=identity["configuration_sha256"],
            managed_tool_ref=identity["managed_tool_ref"],
            request=request,
            control=control,
        )
        validated = self._validate_attempt(request, outcome)
        assert validated is not None
        return validated

    def reconcile(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        control = context.execution_control()
        control.assert_request(request)
        outcome = self._host.reconcile_managed_tool(
            **self._identity(request),
            control=control,
        )
        return self._validate_attempt(request, outcome)

    def _identity(self, request: ToolBackendRequest) -> dict[str, str]:
        origin = self._descriptor.origin
        assert origin.mcp_server_ref is not None
        assert origin.mcp_configuration_sha256 is not None
        return {
            "server_ref": origin.mcp_server_ref,
            "configuration_sha256": origin.mcp_configuration_sha256,
            "managed_tool_ref": origin.origin_ref,
            "attempt_ref": request.attempt_ref,
            "idempotency_key": request.idempotency_key,
        }

    @staticmethod
    def _validate_attempt(
        request: ToolBackendRequest,
        outcome: ToolBackendOutcome | None,
    ) -> ToolBackendOutcome | None:
        if outcome is not None and outcome.attempt_ref != request.attempt_ref:
            raise ValueError("managed MCP host closed another Attempt")
        return outcome


__all__ = [
    "MCP_ADAPTER_SCHEMA_VERSION",
    "ManagedMCPDescriptorAdapter",
    "ManagedMCPExecutionBackend",
    "ManagedMCPHost",
    "ManagedMCPToolSpec",
]
