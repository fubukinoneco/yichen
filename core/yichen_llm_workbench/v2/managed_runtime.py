from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping
from dataclasses import dataclass
from enum import StrEnum
from types import MappingProxyType
from typing import Any, Literal, Protocol, TYPE_CHECKING

from pydantic import Field, model_serializer, model_validator

from ..tool_package import ToolPackageManifest
from .budget import ToolAttemptReservationProfile
from .contracts import WorkbenchV2Contract, canonical_sha256
from .identity_contracts import SHA256_PATTERN
from .management_catalog import (
    ManagedCatalogAuthority,
    ManagedCatalogSnapshot,
    ManagedMCPEntry,
    ManagedSkillEntry,
    ManagedToolPackageEntry,
)
from .tools.descriptors import (
    ToolAvailabilityState,
    UnifiedToolDescriptor,
)
from .tools.execution_gateway import (
    ToolBackendIdentityAuthority,
    ToolExecutionBackend,
)
from .tools.mcp_adapter import (
    ManagedMCPDescriptorAdapter,
    ManagedMCPExecutionBackend,
    ManagedMCPHost,
    ManagedMCPToolSpec,
)
from .tools.package_adapter import (
    ToolPackageDescriptorAdapter,
    ToolPackageExecutionBackend,
    ToolPackageManagementBinding,
    V2ToolPackageHost,
    package_host_v2_protocol_gaps,
)

if TYPE_CHECKING:
    from .production_config import ManagedNonWebToolBundle


MANAGED_RUNTIME_SCHEMA_VERSION: Literal["1.0"] = "1.0"
_REF_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$"


class ManagedRuntimeError(RuntimeError):
    pass


class ManagedRuntimeVerificationState(StrEnum):
    """Evidence state is independent from current runtime reachability."""

    UNTESTED = "untested"
    VERIFIED = "verified"
    FAILED = "failed"
    NOT_APPLICABLE = "not_applicable"


class ToolPackageRuntimeHandlerBinding(WorkbenchV2Contract):
    handler_ref: str = Field(pattern=_REF_PATTERN)
    host_operation: str = Field(pattern=_REF_PATTERN)


class ToolPackageRuntimeBinding(WorkbenchV2Contract):
    """Host-reported facts bound by one managed Tool Package catalog entry."""

    schema_version: Literal["1.0"] = MANAGED_RUNTIME_SCHEMA_VERSION
    binding_ref: str = Field(pattern=_REF_PATTERN)
    package_id: str = Field(pattern=_REF_PATTERN)
    package_version: int = Field(ge=1, strict=True)
    package_digest: str = Field(pattern=SHA256_PATTERN)
    host_authority_ref: str = Field(pattern=_REF_PATTERN)
    permission_authority_ref: str = Field(pattern=_REF_PATTERN)
    permission_refs: tuple[str, ...] = Field(default=(), max_length=4_096)
    authorization_policy_ref: str = Field(pattern=_REF_PATTERN)
    sandbox_policy_ref: str = Field(pattern=_REF_PATTERN)
    network_policy_ref: str = Field(pattern=_REF_PATTERN)
    credential_authority_ref: str | None = Field(
        default=None,
        pattern=_REF_PATTERN,
    )
    managed_asset_refs: tuple[str, ...] = Field(default=(), max_length=4_096)
    handler_bindings: tuple[ToolPackageRuntimeHandlerBinding, ...] = Field(
        min_length=1,
        max_length=4_096,
    )
    v2_attempt_protocol: bool
    request_bound_control: bool
    stable_idempotency: bool
    measured_usage: bool
    measurement_provenance: bool
    canonical_binary_ingest: bool
    artifact_commit_ack: bool
    caller_identity_binding: bool
    checked_at_unix_ms: int = Field(ge=0, strict=True)
    binding_sha256: str = Field(pattern=SHA256_PATTERN)
    delivery_profile: Literal["canonical_binary", "json_only"] = "canonical_binary"

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if self.delivery_profile == "canonical_binary":
            data.pop("delivery_profile", None)
        return data

    @model_validator(mode="after")
    def validate_binding(self) -> "ToolPackageRuntimeBinding":
        for refs in (self.permission_refs, self.managed_asset_refs):
            if refs != tuple(sorted(set(refs))):
                raise ValueError("Tool Package runtime refs must be sorted and unique")
        handlers = tuple(item.handler_ref for item in self.handler_bindings)
        if handlers != tuple(sorted(set(handlers))):
            raise ValueError("Tool Package runtime handlers must be sorted and unique")
        if self.delivery_profile == "json_only" and (
            self.canonical_binary_ingest or self.artifact_commit_ack
        ):
            raise ValueError("JSON-only delivery cannot declare binary ingest or artifact ACK")
        unsigned = self.model_dump(mode="json", exclude={"binding_sha256"})
        if canonical_sha256(unsigned) != self.binding_sha256:
            raise ValueError("Tool Package runtime binding digest does not match")
        return self

    @classmethod
    def create(cls, **values: object) -> "ToolPackageRuntimeBinding":
        return _create_self_digested(
            cls,
            digest_field="binding_sha256",
            values={"schema_version": MANAGED_RUNTIME_SCHEMA_VERSION, **values},
        )

    @property
    def executable(self) -> bool:
        common_protocol = all(
            (
                self.v2_attempt_protocol,
                self.request_bound_control,
                self.stable_idempotency,
                self.measured_usage,
                self.measurement_provenance,
                self.caller_identity_binding,
            )
        )
        if self.delivery_profile == "json_only":
            return common_protocol and not (
                self.canonical_binary_ingest or self.artifact_commit_ack
            )
        return common_protocol and self.canonical_binary_ingest and self.artifact_commit_ack

    def descriptor_binding(self) -> ToolPackageManagementBinding:
        return ToolPackageManagementBinding(
            host_authority_ref=self.host_authority_ref,
            permission_authority_ref=self.permission_authority_ref,
            permission_refs=self.permission_refs,
            authorization_policy_ref=self.authorization_policy_ref,
            sandbox_policy_ref=self.sandbox_policy_ref,
            network_policy_ref=self.network_policy_ref,
            credential_authority_ref=self.credential_authority_ref,
            managed_asset_refs=self.managed_asset_refs,
            v2_attempt_protocol_available=self.executable,
            checked_at_unix_ms=self.checked_at_unix_ms,
        )


class ToolPackageRuntimeHost(V2ToolPackageHost, Protocol):
    def describe_tool_package_runtime(
        self,
        *,
        package_id: str,
        package_version: int,
        package_digest: str,
    ) -> ToolPackageRuntimeBinding | Mapping[str, Any]: ...


@dataclass(frozen=True, slots=True)
class ToolPackageRuntimeRegistration:
    entry_ref: str
    manifest: ToolPackageManifest
    profiles: tuple[ToolAttemptReservationProfile, ...]
    host: ToolPackageRuntimeHost
    verification_state: ManagedRuntimeVerificationState

    def __post_init__(self) -> None:
        if type(self.verification_state) is not ManagedRuntimeVerificationState:
            raise ManagedRuntimeError(
                "Tool Package runtime verification state is invalid"
            )


class ManagedMCPRuntimeProfileBinding(WorkbenchV2Contract):
    managed_tool_ref: str = Field(pattern=_REF_PATTERN)
    profile_ref: str = Field(pattern=_REF_PATTERN)
    profile_sha256: str = Field(pattern=SHA256_PATTERN)


class ManagedMCPRuntimeBinding(WorkbenchV2Contract):
    """Host-reported facts for one exact managed MCP configuration."""

    schema_version: Literal["1.0"] = MANAGED_RUNTIME_SCHEMA_VERSION
    server_ref: str = Field(pattern=_REF_PATTERN)
    managed_connection_ref: str = Field(pattern=_REF_PATTERN)
    credential_ref: str | None = Field(default=None, pattern=_REF_PATTERN)
    configuration_ref: str = Field(pattern=_REF_PATTERN)
    execution_authority_ref: str = Field(pattern=_REF_PATTERN)
    permission_authority_ref: str = Field(pattern=_REF_PATTERN)
    permission_refs: tuple[str, ...] = Field(default=(), max_length=4_096)
    authorization_policy_ref: str = Field(pattern=_REF_PATTERN)
    sandbox_policy_ref: str = Field(pattern=_REF_PATTERN)
    network_policy_ref: str = Field(pattern=_REF_PATTERN)
    managed_asset_refs: tuple[str, ...] = Field(default=(), max_length=4_096)
    profile_bindings: tuple[ManagedMCPRuntimeProfileBinding, ...] = Field(
        min_length=1,
        max_length=4_096,
    )
    v2_attempt_protocol: bool
    request_bound_control: bool
    stable_idempotency: bool
    measured_usage: bool
    measurement_provenance: bool
    caller_identity_binding: bool
    checked_at_unix_ms: int = Field(ge=0, strict=True)
    configuration_sha256: str = Field(pattern=SHA256_PATTERN)
    runtime_binding_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_binding(self) -> "ManagedMCPRuntimeBinding":
        for refs in (self.permission_refs, self.managed_asset_refs):
            if refs != tuple(sorted(set(refs))):
                raise ValueError("managed MCP runtime refs must be sorted and unique")
        tools = tuple(item.managed_tool_ref for item in self.profile_bindings)
        if tools != tuple(sorted(set(tools))):
            raise ValueError("managed MCP runtime profiles must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"runtime_binding_sha256"})
        if canonical_sha256(unsigned) != self.runtime_binding_sha256:
            raise ValueError("managed MCP runtime binding digest does not match")
        return self

    @classmethod
    def create(cls, **values: object) -> "ManagedMCPRuntimeBinding":
        return _create_self_digested(
            cls,
            digest_field="runtime_binding_sha256",
            values={"schema_version": MANAGED_RUNTIME_SCHEMA_VERSION, **values},
        )

    @property
    def executable(self) -> bool:
        return all(
            (
                self.v2_attempt_protocol,
                self.request_bound_control,
                self.stable_idempotency,
                self.measured_usage,
                self.measurement_provenance,
                self.caller_identity_binding,
            )
        )


class ManagedMCPRuntimeHost(ManagedMCPHost, Protocol):
    def describe_managed_mcp_runtime(
        self,
        *,
        server_ref: str,
        managed_connection_ref: str,
        configuration_ref: str,
    ) -> ManagedMCPRuntimeBinding | Mapping[str, Any]: ...


@dataclass(frozen=True, slots=True)
class ManagedMCPRuntimeRegistration:
    entry_ref: str
    profiles: tuple[ToolAttemptReservationProfile, ...]
    host: ManagedMCPRuntimeHost
    verification_state: ManagedRuntimeVerificationState

    def __post_init__(self) -> None:
        if type(self.verification_state) is not ManagedRuntimeVerificationState:
            raise ManagedRuntimeError("managed MCP verification state is invalid")


class ManagedRuntimeEntryProjection(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = MANAGED_RUNTIME_SCHEMA_VERSION
    entry_ref: str = Field(pattern=_REF_PATTERN)
    entry_kind: Literal["tool_package", "skill", "mcp"]
    desired_enabled: bool
    runtime_state: ToolAvailabilityState
    verification_state: ManagedRuntimeVerificationState
    reason_code: str | None = Field(default=None, pattern=_REF_PATTERN)
    descriptor_refs: tuple[str, ...] = Field(default=(), max_length=4_096)
    task_authorizable_descriptor_refs: tuple[str, ...] = Field(
        default=(),
        max_length=4_096,
    )
    asset_refs: tuple[str, ...] = Field(default=(), max_length=4_096)
    projection_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_projection(self) -> "ManagedRuntimeEntryProjection":
        for refs in (
            self.descriptor_refs,
            self.task_authorizable_descriptor_refs,
            self.asset_refs,
        ):
            if refs != tuple(sorted(set(refs))):
                raise ValueError("managed runtime projection refs must be sorted and unique")
        if not set(self.task_authorizable_descriptor_refs) <= set(
            self.descriptor_refs
        ):
            raise ValueError("task-authorizable tools must belong to the runtime entry")
        if self.runtime_state is ToolAvailabilityState.AVAILABLE:
            if self.reason_code is not None:
                raise ValueError("available managed runtime entry cannot have a reason")
        elif self.reason_code is None:
            raise ValueError("dormant managed runtime entry requires a reason")
        if self.runtime_state is not ToolAvailabilityState.AVAILABLE and (
            self.task_authorizable_descriptor_refs
        ):
            raise ValueError("non-available managed runtime entry cannot authorize tools")
        if (
            self.runtime_state is ToolAvailabilityState.AVAILABLE
            and self.verification_state is ManagedRuntimeVerificationState.FAILED
        ):
            raise ValueError("failed verification cannot be projected as available")
        if (
            self.runtime_state is ToolAvailabilityState.AVAILABLE
            and self.entry_kind in {"tool_package", "mcp"}
            and self.verification_state
            is ManagedRuntimeVerificationState.NOT_APPLICABLE
        ):
            raise ValueError("executable runtime verification cannot be not-applicable")
        if self.entry_kind == "skill" and self.verification_state not in {
            ManagedRuntimeVerificationState.NOT_APPLICABLE,
            ManagedRuntimeVerificationState.FAILED,
        }:
            raise ValueError("Skill runtime projection has no execution verification")
        unsigned = self.model_dump(mode="json", exclude={"projection_sha256"})
        if canonical_sha256(unsigned) != self.projection_sha256:
            raise ValueError("managed runtime entry projection digest does not match")
        return self

    @classmethod
    def create(cls, **values: object) -> "ManagedRuntimeEntryProjection":
        return _create_self_digested(
            cls,
            digest_field="projection_sha256",
            values={"schema_version": MANAGED_RUNTIME_SCHEMA_VERSION, **values},
        )


class ManagedSkillRuntimeAsset(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = MANAGED_RUNTIME_SCHEMA_VERSION
    entry_ref: str = Field(pattern=_REF_PATTERN)
    skill_ref: str = Field(pattern=_REF_PATTERN)
    content_asset_ref: str = Field(min_length=1, max_length=192)
    content_sha256: str = Field(pattern=SHA256_PATTERN)
    content_bytes: int = Field(ge=1, strict=True)
    content_utf8: str = Field(min_length=1)

    @model_validator(mode="after")
    def validate_content(self) -> "ManagedSkillRuntimeAsset":
        encoded = self.content_utf8.encode("utf-8")
        if (
            len(encoded) != self.content_bytes
            or hashlib.sha256(encoded).hexdigest() != self.content_sha256
        ):
            raise ValueError("managed Skill runtime content does not match its asset")
        return self


class ManagedRuntimeSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = MANAGED_RUNTIME_SCHEMA_VERSION
    catalog_revision: int = Field(ge=1, strict=True)
    catalog_sha256: str = Field(pattern=SHA256_PATTERN)
    entries: tuple[ManagedRuntimeEntryProjection, ...] = Field(
        default=(),
        max_length=4_096,
    )
    task_authorizable_descriptor_refs: tuple[str, ...] = Field(
        default=(),
        max_length=4_096,
    )
    runtime_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_snapshot(self) -> "ManagedRuntimeSnapshot":
        refs = tuple(item.entry_ref for item in self.entries)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("managed runtime entries must be sorted and unique")
        expected = tuple(
            sorted(
                {
                    ref
                    for item in self.entries
                    for ref in item.task_authorizable_descriptor_refs
                }
            )
        )
        if self.task_authorizable_descriptor_refs != expected:
            raise ValueError("managed runtime authorizable refs do not match entries")
        unsigned = self.model_dump(mode="json", exclude={"runtime_sha256"})
        if canonical_sha256(unsigned) != self.runtime_sha256:
            raise ValueError("managed runtime snapshot digest does not match")
        return self

    @classmethod
    def create(cls, **values: object) -> "ManagedRuntimeSnapshot":
        return _create_self_digested(
            cls,
            digest_field="runtime_sha256",
            values={"schema_version": MANAGED_RUNTIME_SCHEMA_VERSION, **values},
        )


@dataclass(frozen=True, slots=True)
class ManagedRuntimeMaterialization:
    catalog: ManagedCatalogSnapshot
    snapshot: ManagedRuntimeSnapshot
    bundle: "ManagedNonWebToolBundle"
    skill_assets: tuple[ManagedSkillRuntimeAsset, ...]


def _create_self_digested(
    model_type: type[WorkbenchV2Contract],
    *,
    digest_field: str,
    values: dict[str, object],
):
    unknown = set(values) - (set(model_type.model_fields) - {digest_field})
    if unknown:
        raise ManagedRuntimeError(
            "self-digested runtime contract contains unknown fields"
        )
    draft = model_type.model_construct(
        **values,
        **{digest_field: "0" * 64},
    )
    payload = draft.model_dump(mode="json", round_trip=True)
    unsigned = {key: value for key, value in payload.items() if key != digest_field}
    payload[digest_field] = canonical_sha256(unsigned)
    return model_type.model_validate_json(
        json.dumps(
            payload,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        )
    )


@dataclass(frozen=True, slots=True)
class _RunnableComponents:
    descriptors: tuple[UnifiedToolDescriptor, ...]
    profiles: tuple[ToolAttemptReservationProfile, ...]
    backends: Mapping[str, ToolExecutionBackend]
    verification_state: ManagedRuntimeVerificationState


class _Dormant(RuntimeError):
    def __init__(
        self,
        reason_code: str,
        *,
        verification_state: ManagedRuntimeVerificationState = (
            ManagedRuntimeVerificationState.FAILED
        ),
    ) -> None:
        self.reason_code = reason_code
        self.verification_state = verification_state
        super().__init__(reason_code)


class _ExactRuntimeBackendIdentityAuthority(ToolBackendIdentityAuthority):
    def __init__(
        self,
        *,
        authority_ref: str,
        bindings: Mapping[str, tuple[UnifiedToolDescriptor, ToolExecutionBackend]],
    ) -> None:
        self.authority_ref = authority_ref
        self._bindings = MappingProxyType(dict(bindings))

    def verify_backend_identity(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        backend: object,
    ) -> bool:
        expected = self._bindings.get(descriptor.descriptor_ref)
        return bool(
            expected is not None
            and expected[0] == descriptor
            and expected[1] is backend
            and descriptor.origin.execution_authority_ref == self.authority_ref
            and getattr(backend, "descriptor_ref", None) == descriptor.descriptor_ref
        )


class ManagedRuntimeMaterializer:
    """Read-only bridge from desired catalog state to one sealed runtime input."""

    def __init__(
        self,
        *,
        tool_package_registrations: tuple[ToolPackageRuntimeRegistration, ...] = (),
        mcp_registrations: tuple[ManagedMCPRuntimeRegistration, ...] = (),
    ) -> None:
        self._package_registrations = _index_registrations(
            tool_package_registrations,
            label="Tool Package",
        )
        self._mcp_registrations = _index_registrations(
            mcp_registrations,
            label="MCP",
        )

    def materialize(
        self,
        *,
        catalog_authority: ManagedCatalogAuthority,
    ) -> ManagedRuntimeMaterialization:
        if not isinstance(catalog_authority, ManagedCatalogAuthority):
            raise ManagedRuntimeError("managed runtime requires catalog authority")
        catalog = catalog_authority.load_snapshot()
        self._reject_registration_kind_collisions(catalog.entries)

        projections: list[ManagedRuntimeEntryProjection] = []
        descriptors: dict[str, UnifiedToolDescriptor] = {}
        profiles: dict[str, ToolAttemptReservationProfile] = {}
        backends: dict[str, ToolExecutionBackend] = {}

        for entry in catalog.entries:
            if isinstance(entry, (ManagedSkillEntry, ManagedMCPEntry)):
                # Historical metadata remains readable. No production
                # constructor can turn it into a second Sequence authority.
                projections.append(_projection(entry=entry, state=ToolAvailabilityState.DORMANT,
                    verification_state=ManagedRuntimeVerificationState.NOT_APPLICABLE,
                    reason_code='managed_catalog_shared_sequence_required'))
                continue
            if not entry.desired_enabled:
                projections.append(
                    _projection(
                        entry=entry,
                        state=ToolAvailabilityState.DORMANT,
                        verification_state=(
                            ManagedRuntimeVerificationState.NOT_APPLICABLE
                        ),
                        reason_code="managed_catalog_desired_disabled",
                    )
                )
                continue
            try:
                components = self._materialize_package(entry)
            except _Dormant as dormant:
                projections.append(
                    _projection(
                        entry=entry,
                        state=ToolAvailabilityState.DORMANT,
                        verification_state=dormant.verification_state,
                        reason_code=dormant.reason_code,
                    )
                )
                continue
            self._merge_components(
                components=components,
                descriptors=descriptors,
                profiles=profiles,
                backends=backends,
            )
            refs = tuple(item.descriptor_ref for item in components.descriptors)
            projections.append(
                _projection(
                    entry=entry,
                    state=ToolAvailabilityState.AVAILABLE,
                    verification_state=components.verification_state,
                    descriptor_refs=refs,
                    task_authorizable_descriptor_refs=refs,
                )
            )

        bundle = _tool_bundle(descriptors, profiles, backends)
        runtime_snapshot = ManagedRuntimeSnapshot.create(
            catalog_revision=catalog.catalog_revision,
            catalog_sha256=catalog.catalog_sha256,
            entries=tuple(projections),
            task_authorizable_descriptor_refs=tuple(sorted(descriptors)),
        )
        return ManagedRuntimeMaterialization(
            catalog=catalog,
            snapshot=runtime_snapshot,
            bundle=bundle,
            skill_assets=(),
        )

    def materialize_task_tool_packages(
        self,
        *,
        declarations: tuple[ManagedToolPackageEntry, ...],
    ) -> ManagedNonWebToolBundle:
        """Materialize a host-owned loan without reading or writing the catalog.

        This is the same package handshake, profile binding and backend factory
        as persistent packages. The trusted caller must bind the returned bundle
        to a task attachment; this method neither grants tasks nor registers it
        in the common registry.
        """
        if (
            type(declarations) is not tuple
            or not declarations
            or any(type(item) is not ManagedToolPackageEntry for item in declarations)
            or self._mcp_registrations
        ):
            raise ManagedRuntimeError("task tool loan requires exact package declarations")
        refs = tuple(item.entry_ref for item in declarations)
        if (
            len(set(refs)) != len(refs)
            or set(refs) != set(self._package_registrations)
            or any(not item.desired_enabled for item in declarations)
        ):
            raise ManagedRuntimeError("task tool loan registrations do not match declarations")
        descriptors: dict[str, UnifiedToolDescriptor] = {}
        profiles: dict[str, ToolAttemptReservationProfile] = {}
        backends: dict[str, ToolExecutionBackend] = {}
        for entry in declarations:
            try:
                components = self._materialize_package(entry)
            except _Dormant as dormant:
                raise ManagedRuntimeError(dormant.reason_code) from dormant
            self._merge_components(
                components=components,
                descriptors=descriptors,
                profiles=profiles,
                backends=backends,
            )
        return _tool_bundle(descriptors, profiles, backends)

    def materialize_interactive_mcp(self, *, declarations: tuple[ManagedMCPEntry, ...],
                                    allowed_descriptor_refs: frozenset[str] | None = None) -> ManagedNonWebToolBundle:
        """Verify exact local conversation MCP registrations without mutating the shared catalog."""
        if (type(declarations) is not tuple or not declarations or self._package_registrations
                or any(type(item) is not ManagedMCPEntry or not item.desired_enabled for item in declarations)):
            raise ManagedRuntimeError("interactive MCP requires exact declarations")
        refs = tuple(item.entry_ref for item in declarations)
        if len(set(refs)) != len(refs) or set(refs) != set(self._mcp_registrations):
            raise ManagedRuntimeError("interactive MCP registrations do not match declarations")
        descriptors: dict[str, UnifiedToolDescriptor] = {}
        profiles: dict[str, ToolAttemptReservationProfile] = {}
        backends: dict[str, ToolExecutionBackend] = {}
        for entry in declarations:
            try:
                components = self._materialize_mcp(entry)
            except _Dormant as dormant:
                raise ManagedRuntimeError(dormant.reason_code) from dormant
            self._merge_components(components=components, descriptors=descriptors, profiles=profiles, backends=backends)
        if allowed_descriptor_refs is not None:
            descriptors = {ref: value for ref, value in descriptors.items() if ref in allowed_descriptor_refs}
            profiles = {ref: profiles[ref] for ref in descriptors}
            backends = {ref: backends[ref] for ref in descriptors}
        return _tool_bundle(descriptors, profiles, backends)

    def _reject_registration_kind_collisions(
        self,
        entries: tuple[object, ...],
    ) -> None:
        by_ref = {getattr(entry, "entry_ref", None): entry for entry in entries}
        for entry_ref in self._package_registrations:
            selected = by_ref.get(entry_ref)
            if selected is not None and not isinstance(
                selected,
                ManagedToolPackageEntry,
            ):
                raise ManagedRuntimeError(
                    "Tool Package registration collides with another catalog kind"
                )
        for entry_ref in self._mcp_registrations:
            selected = by_ref.get(entry_ref)
            if selected is not None and not isinstance(selected, ManagedMCPEntry):
                raise ManagedRuntimeError(
                    "MCP registration collides with another catalog kind"
                )

    def _materialize_package(
        self,
        entry: ManagedToolPackageEntry,
    ) -> _RunnableComponents:
        if all(
            item.binding_kind == "non_executable"
            for item in entry.profile_bindings
        ):
            raise _Dormant(
                "tool_package_non_executable_declaration",
                verification_state=(
                    ManagedRuntimeVerificationState.NOT_APPLICABLE
                ),
            )
        if any(
            item.binding_kind != "attempt_profile"
            for item in entry.profile_bindings
        ):
            raise _Dormant("tool_package_profile_declaration_invalid")
        registration = self._package_registrations.get(entry.entry_ref)
        if registration is None:
            raise _Dormant(
                "tool_package_runtime_registration_absent",
                verification_state=ManagedRuntimeVerificationState.UNTESTED,
            )
        if (
            registration.verification_state
            is ManagedRuntimeVerificationState.FAILED
        ):
            raise _Dormant("tool_package_runtime_verification_failed")
        if (
            registration.verification_state
            is ManagedRuntimeVerificationState.NOT_APPLICABLE
        ):
            raise _Dormant("tool_package_runtime_verification_invalid")
        manifest = registration.manifest
        if (
            manifest.package_id != entry.package_id
            or manifest.package_version != entry.package_version
            or manifest.package_digest != entry.package_digest
        ):
            raise _Dormant("tool_package_manifest_identity_mismatch")
        describe = getattr(registration.host, "describe_tool_package_runtime", None)
        if not callable(describe) or package_host_v2_protocol_gaps(registration.host):
            raise _Dormant("tool_package_host_v2_protocol_absent")
        try:
            raw = describe(
                package_id=entry.package_id,
                package_version=entry.package_version,
                package_digest=entry.package_digest,
            )
            binding = (
                raw
                if isinstance(raw, ToolPackageRuntimeBinding)
                else ToolPackageRuntimeBinding.model_validate(dict(raw))
            )
        except Exception as error:
            raise _Dormant("tool_package_runtime_handshake_invalid") from error
        if (
            binding.binding_ref != entry.binding_ref
            or binding.binding_sha256 != entry.binding_sha256
            or binding.package_id != entry.package_id
            or binding.package_version != entry.package_version
            or binding.package_digest != entry.package_digest
        ):
            raise _Dormant("tool_package_runtime_binding_mismatch")
        expected_handlers = tuple(
            sorted(
                (tool.handler_ref, tool.host_operation)
                for tool in manifest.tools
            )
        )
        actual_handlers = tuple(
            (item.handler_ref, item.host_operation)
            for item in binding.handler_bindings
        )
        if actual_handlers != expected_handlers or not binding.executable:
            raise _Dormant("tool_package_runtime_handshake_incomplete")
        try:
            descriptors = ToolPackageDescriptorAdapter().adapt(
                manifest,
                binding.descriptor_binding(),
            )
            profiles = _bind_package_profiles(
                entry=entry,
                descriptors=descriptors,
                profiles=registration.profiles,
            )
            backends = {
                descriptor.descriptor_ref: ToolPackageExecutionBackend(
                    descriptor=descriptor,
                    host=registration.host,
                )
                for descriptor in descriptors
            }
        except Exception as error:
            raise _Dormant("tool_package_runtime_components_invalid") from error
        return _RunnableComponents(
            descriptors=descriptors,
            profiles=profiles,
            backends=backends,
            verification_state=registration.verification_state,
        )

    def _materialize_mcp(self, entry: ManagedMCPEntry) -> _RunnableComponents:
        registration = self._mcp_registrations.get(entry.entry_ref)
        if registration is None:
            raise _Dormant(
                "managed_mcp_runtime_registration_absent",
                verification_state=ManagedRuntimeVerificationState.UNTESTED,
            )
        if (
            registration.verification_state
            is ManagedRuntimeVerificationState.FAILED
        ):
            raise _Dormant("managed_mcp_runtime_verification_failed")
        if (
            registration.verification_state
            is ManagedRuntimeVerificationState.NOT_APPLICABLE
        ):
            raise _Dormant("managed_mcp_runtime_verification_invalid")
        describe = getattr(registration.host, "describe_managed_mcp_runtime", None)
        required = (
            "query_managed_tool",
            "execute_managed_tool",
            "reconcile_managed_tool",
        )
        if not callable(describe) or any(
            not callable(getattr(registration.host, name, None)) for name in required
        ):
            raise _Dormant("managed_mcp_host_v2_protocol_absent")
        try:
            raw = describe(
                server_ref=entry.server_ref,
                managed_connection_ref=entry.managed_connection_ref,
                configuration_ref=entry.configuration_ref,
            )
            binding = (
                raw
                if isinstance(raw, ManagedMCPRuntimeBinding)
                else ManagedMCPRuntimeBinding.model_validate(dict(raw))
            )
        except Exception as error:
            raise _Dormant("managed_mcp_runtime_handshake_invalid") from error
        if (
            binding.server_ref != entry.server_ref
            or binding.managed_connection_ref != entry.managed_connection_ref
            or binding.credential_ref != entry.credential_ref
            or binding.configuration_ref != entry.configuration_ref
            or binding.configuration_sha256 != entry.configuration_sha256
            or not binding.executable
        ):
            raise _Dormant("managed_mcp_runtime_binding_mismatch")
        declared_refs = tuple(tool.managed_tool_ref for tool in entry.tools)
        if declared_refs != tuple(
            item.managed_tool_ref for item in binding.profile_bindings
        ):
            raise _Dormant("managed_mcp_runtime_profile_binding_incomplete")
        try:
            descriptors = tuple(
                sorted(
                    (
                        ManagedMCPDescriptorAdapter().adapt(
                            ManagedMCPToolSpec.create(
                                server_ref=entry.server_ref,
                                server_configuration_sha256=(
                                    entry.configuration_sha256
                                ),
                                managed_tool_ref=tool.managed_tool_ref,
                                display_name=tool.display_name,
                                description=tool.description,
                                input_schema=tool.input_schema,
                                output_schema=tool.output_schema,
                                execution_authority_ref=(
                                    binding.execution_authority_ref
                                ),
                                permission_authority_ref=(
                                    binding.permission_authority_ref
                                ),
                                permission_refs=binding.permission_refs,
                                authorization_policy_ref=(
                                    binding.authorization_policy_ref
                                ),
                                sandbox_policy_ref=binding.sandbox_policy_ref,
                                network_policy_ref=binding.network_policy_ref,
                                credential_authority_ref=entry.credential_ref,
                                managed_asset_refs=binding.managed_asset_refs,
                                required_capability_refs=(
                                    tool.required_capability_refs
                                ),
                                timeout_ms=tool.timeout_ms,
                                healthy=True,
                                checked_at_unix_ms=binding.checked_at_unix_ms,
                            )
                        )
                        for tool in entry.tools
                    ),
                    key=lambda item: item.descriptor_ref,
                )
            )
            profiles = _bind_mcp_profiles(
                binding=binding,
                descriptors=descriptors,
                profiles=registration.profiles,
            )
            backends = {
                descriptor.descriptor_ref: ManagedMCPExecutionBackend(
                    descriptor=descriptor,
                    host=registration.host,
                )
                for descriptor in descriptors
            }
        except Exception as error:
            raise _Dormant("managed_mcp_runtime_components_invalid") from error
        return _RunnableComponents(
            descriptors=descriptors,
            profiles=profiles,
            backends=backends,
            verification_state=registration.verification_state,
        )

    @staticmethod
    def _merge_components(
        *,
        components: _RunnableComponents,
        descriptors: dict[str, UnifiedToolDescriptor],
        profiles: dict[str, ToolAttemptReservationProfile],
        backends: dict[str, ToolExecutionBackend],
    ) -> None:
        for descriptor, profile in zip(
            components.descriptors,
            components.profiles,
            strict=True,
        ):
            ref = descriptor.descriptor_ref
            if ref in descriptors or ref in profiles or ref in backends:
                raise ManagedRuntimeError("managed runtime descriptor collision")
            descriptors[ref] = descriptor
            profiles[ref] = profile
            backends[ref] = components.backends[ref]


def _index_registrations(
    registrations: tuple[object, ...],
    *,
    label: str,
) -> Mapping[str, Any]:
    by_ref: dict[str, object] = {}
    for registration in registrations:
        entry_ref = getattr(registration, "entry_ref", None)
        if not isinstance(entry_ref, str) or not entry_ref:
            raise ManagedRuntimeError(f"{label} runtime registration is invalid")
        if entry_ref in by_ref:
            raise ManagedRuntimeError(f"duplicate {label} runtime registration")
        by_ref[entry_ref] = registration
    return MappingProxyType(by_ref)


def _projection(
    *,
    entry: ManagedToolPackageEntry | ManagedSkillEntry | ManagedMCPEntry,
    state: ToolAvailabilityState,
    verification_state: ManagedRuntimeVerificationState,
    reason_code: str | None = None,
    descriptor_refs: tuple[str, ...] = (),
    task_authorizable_descriptor_refs: tuple[str, ...] = (),
    asset_refs: tuple[str, ...] = (),
) -> ManagedRuntimeEntryProjection:
    return ManagedRuntimeEntryProjection.create(
        entry_ref=entry.entry_ref,
        entry_kind=entry.entry_kind,
        desired_enabled=entry.desired_enabled,
        runtime_state=state,
        verification_state=verification_state,
        reason_code=reason_code,
        descriptor_refs=tuple(sorted(descriptor_refs)),
        task_authorizable_descriptor_refs=tuple(
            sorted(task_authorizable_descriptor_refs)
        ),
        asset_refs=tuple(sorted(asset_refs)),
    )


def _bind_package_profiles(
    *,
    entry: ManagedToolPackageEntry,
    descriptors: tuple[UnifiedToolDescriptor, ...],
    profiles: tuple[ToolAttemptReservationProfile, ...],
) -> tuple[ToolAttemptReservationProfile, ...]:
    by_descriptor = {item.descriptor_ref: item for item in profiles}
    catalog_by_handler = {
        item.handler_ref: item for item in entry.profile_bindings
    }
    if len(by_descriptor) != len(profiles) or len(descriptors) != len(profiles):
        raise ManagedRuntimeError("Tool Package profiles do not exactly cover handlers")
    ordered: list[ToolAttemptReservationProfile] = []
    seen_handlers: set[str] = set()
    for descriptor in descriptors:
        handler_ref = descriptor.origin.package_handler_ref
        assert handler_ref is not None
        profile = by_descriptor.get(descriptor.descriptor_ref)
        binding = catalog_by_handler.get(handler_ref)
        if (
            profile is None
            or binding is None
            or binding.binding_kind != "attempt_profile"
            or binding.profile_ref != profile.profile_ref
            or binding.profile_sha256 != profile.profile_sha256
            or not _profile_matches_descriptor(profile, descriptor)
        ):
            raise ManagedRuntimeError("Tool Package profile binding is not exact")
        seen_handlers.add(handler_ref)
        ordered.append(profile)
    if seen_handlers != set(catalog_by_handler):
        raise ManagedRuntimeError("Tool Package profile declarations are incomplete")
    return tuple(ordered)


def _bind_mcp_profiles(
    *,
    binding: ManagedMCPRuntimeBinding,
    descriptors: tuple[UnifiedToolDescriptor, ...],
    profiles: tuple[ToolAttemptReservationProfile, ...],
) -> tuple[ToolAttemptReservationProfile, ...]:
    by_descriptor = {item.descriptor_ref: item for item in profiles}
    binding_by_tool = {
        item.managed_tool_ref: item for item in binding.profile_bindings
    }
    if len(by_descriptor) != len(profiles) or len(descriptors) != len(profiles):
        raise ManagedRuntimeError("managed MCP profiles do not exactly cover tools")
    ordered: list[ToolAttemptReservationProfile] = []
    seen: set[str] = set()
    for descriptor in descriptors:
        managed_tool_ref = descriptor.origin.origin_ref
        profile = by_descriptor.get(descriptor.descriptor_ref)
        profile_binding = binding_by_tool.get(managed_tool_ref)
        if (
            profile is None
            or profile_binding is None
            or profile_binding.profile_ref != profile.profile_ref
            or profile_binding.profile_sha256 != profile.profile_sha256
            or not _profile_matches_descriptor(profile, descriptor)
        ):
            raise ManagedRuntimeError("managed MCP profile binding is not exact")
        seen.add(managed_tool_ref)
        ordered.append(profile)
    if seen != set(binding_by_tool):
        raise ManagedRuntimeError("managed MCP profile declarations are incomplete")
    return tuple(ordered)


def _profile_matches_descriptor(
    profile: ToolAttemptReservationProfile,
    descriptor: UnifiedToolDescriptor,
) -> bool:
    return bool(
        profile.descriptor_ref == descriptor.descriptor_ref
        and profile.descriptor_sha256 == descriptor.descriptor_sha256
        and profile.cost_class_ref == descriptor.cost_class_ref
        and profile.rate_scope_ref == descriptor.rate_scope_ref
        and profile.retry_policy_ref == descriptor.retry_policy_ref
        and profile.timeout_ms == descriptor.timeout_ms
    )


def _tool_bundle(
    descriptors: Mapping[str, UnifiedToolDescriptor],
    profiles: Mapping[str, ToolAttemptReservationProfile],
    backends: Mapping[str, ToolExecutionBackend],
) -> ManagedNonWebToolBundle:
    from .production_config import ManagedNonWebToolBundle

    ordered = tuple(descriptors[ref] for ref in sorted(descriptors))
    return ManagedNonWebToolBundle(
        descriptors=ordered,
        attempt_reservation_profiles=tuple(profiles[item.descriptor_ref] for item in ordered),
        backends=backends,
        backend_identity_authorities=_build_identity_authorities(descriptors, backends),
    )


def _build_identity_authorities(
    descriptors: Mapping[str, UnifiedToolDescriptor],
    backends: Mapping[str, ToolExecutionBackend],
) -> Mapping[str, ToolBackendIdentityAuthority]:
    grouped: dict[
        str,
        dict[str, tuple[UnifiedToolDescriptor, ToolExecutionBackend]],
    ] = {}
    for descriptor_ref, descriptor in descriptors.items():
        authority_ref = descriptor.origin.execution_authority_ref
        grouped.setdefault(authority_ref, {})[descriptor_ref] = (
            descriptor,
            backends[descriptor_ref],
        )
    return {
        authority_ref: _ExactRuntimeBackendIdentityAuthority(
            authority_ref=authority_ref,
            bindings=bindings,
        )
        for authority_ref, bindings in grouped.items()
    }


__all__ = [
    "MANAGED_RUNTIME_SCHEMA_VERSION",
    "ManagedMCPRuntimeBinding",
    "ManagedMCPRuntimeHost",
    "ManagedMCPRuntimeProfileBinding",
    "ManagedMCPRuntimeRegistration",
    "ManagedRuntimeEntryProjection",
    "ManagedRuntimeError",
    "ManagedRuntimeMaterialization",
    "ManagedRuntimeMaterializer",
    "ManagedRuntimeSnapshot",
    "ManagedRuntimeVerificationState",
    "ManagedSkillRuntimeAsset",
    "ToolPackageRuntimeBinding",
    "ToolPackageRuntimeHandlerBinding",
    "ToolPackageRuntimeHost",
    "ToolPackageRuntimeRegistration",
]
