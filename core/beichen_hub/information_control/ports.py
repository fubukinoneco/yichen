from __future__ import annotations

from collections.abc import Mapping
from typing import Protocol, runtime_checkable

from .contracts import (
    ChannelActor,
    ChannelPath,
    GovernanceProjection,
    IdentityProjection,
    InformationCategory,
    InformationContractModel,
    InformationDirection,
    NonEmptyString,
    ProjectionEvidence,
    ProjectionStatus,
)


class IdentityProjectionRequest(InformationContractModel):
    run_id: NonEmptyString
    path: ChannelPath
    actor: ChannelActor

    @property
    def stable_key(self) -> tuple[str, str, str]:
        return (
            self.path.ingress_domain.value,
            self.path.stable_endpoint,
            self.actor.channel_account_id,
        )


class GovernanceProjectionRequest(InformationContractModel):
    run_id: NonEmptyString
    path: ChannelPath
    actor: ChannelActor
    identity: IdentityProjection
    category: InformationCategory
    direction: InformationDirection

    @property
    def stable_principal_key(self) -> str:
        if (
            self.identity.status == ProjectionStatus.RESOLVED
            and self.identity.canonical_subject_id is not None
        ):
            return f"subject:{self.identity.canonical_subject_id}"
        domain, endpoint, account = (
            self.path.ingress_domain.value,
            self.path.stable_endpoint,
            self.actor.channel_account_id,
        )
        return f"channel:{domain}:{endpoint}:{account}"


@runtime_checkable
class IdentityProjectionPort(Protocol):
    def resolve_identity(
        self, request: IdentityProjectionRequest
    ) -> IdentityProjection: ...


@runtime_checkable
class GovernanceProjectionPort(Protocol):
    def project_governance(
        self, request: GovernanceProjectionRequest
    ) -> GovernanceProjection: ...


def _port_evidence(provider: str, evidence_id: str) -> tuple[ProjectionEvidence, ...]:
    return (ProjectionEvidence(provider=provider, evidence_id=evidence_id),)


class NoOpIdentityProjectionPort:
    def resolve_identity(self, request: IdentityProjectionRequest) -> IdentityProjection:
        del request
        return IdentityProjection(
            status=ProjectionStatus.UNAVAILABLE,
            revision="noop-identity:v1",
            evidence=_port_evidence("beichen.identity.noop", "provider-unavailable"),
        )


class NoOpGovernanceProjectionPort:
    def project_governance(
        self, request: GovernanceProjectionRequest
    ) -> GovernanceProjection:
        del request
        return GovernanceProjection(
            status=ProjectionStatus.UNAVAILABLE,
            revision="noop-governance:v1",
            evidence=_port_evidence(
                "beichen.governance.noop", "provider-unavailable"
            ),
        )


class LegacyFakeIdentityProjectionPort:
    """Explicit test bindings keyed only by channel account identity."""

    def __init__(
        self,
        bindings: Mapping[tuple[str, str, str], IdentityProjection] | None = None,
        *,
        revision: str = "legacy-identity-fake:v1",
    ) -> None:
        self._bindings = dict(bindings or {})
        self._revision = revision

    def resolve_identity(self, request: IdentityProjectionRequest) -> IdentityProjection:
        projection = self._bindings.get(request.stable_key)
        if projection is not None:
            return projection
        return IdentityProjection(
            status=ProjectionStatus.UNRESOLVED,
            revision=self._revision,
            evidence=_port_evidence(
                "beichen.identity.legacy_fake",
                "no-stable-account-binding",
            ),
        )


class LegacyFakeGovernanceProjectionPort:
    """Explicit test bindings; no display name or channel role grants authority."""

    def __init__(
        self,
        bindings: Mapping[str, GovernanceProjection] | None = None,
        *,
        revision: str = "legacy-governance-fake:v1",
    ) -> None:
        self._bindings = dict(bindings or {})
        self._revision = revision

    def project_governance(
        self, request: GovernanceProjectionRequest
    ) -> GovernanceProjection:
        projection = self._bindings.get(request.stable_principal_key)
        if projection is not None:
            return projection
        return GovernanceProjection(
            status=ProjectionStatus.UNRESOLVED,
            revision=self._revision,
            evidence=_port_evidence(
                "beichen.governance.legacy_fake",
                "no-stable-principal-binding",
            ),
        )
