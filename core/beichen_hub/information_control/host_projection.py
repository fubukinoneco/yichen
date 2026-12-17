from __future__ import annotations

from typing import TYPE_CHECKING, Literal, Protocol

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator

from ..capabilities.provider import GovernanceCallerBinding
from ..governance.contracts import CORE_ADMIN_GROUP_ID, HardPermission
from .contracts import (
    GovernanceProjection,
    IdentityProjection,
    NonEmptyString,
    ProjectionEvidence,
    ProjectionStatus,
    SenderPersonProfile,
)
from .ports import GovernanceProjectionRequest, IdentityProjectionRequest
from .self_identity import is_beichen_self_identity

if TYPE_CHECKING:
    from ..contracts.schedule import ScheduleRegisteredAuthority


XINGSHI_IDENTITY_RESOLVE_OPERATION = "xingshi.identity.resolve"
BEICHEN_GOVERNANCE_PROJECT_OPERATION = "beichen.governance.project"
BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION = (
    "beichen.governance.authorize_current"
)
BEICHEN_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION = (
    "beichen.governance.authorize_beichen"
)
BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION = (
    "beichen.connector_ingress_host.governance_authorize_bound_owner"
)


class HostProjectionContractError(RuntimeError):
    """The trusted host returned a response outside the projection contract."""


def bound_owner_expectations(authority: ScheduleRegisteredAuthority, permission: HardPermission) -> dict[str, object]:
    """Expected facts the native owner compares, not identity selectors or a grant."""
    return {
        "owner_id": authority.owner_id,
        "native_principal_id": authority.native_principal_id,
        "workspace_id": authority.workspace_id,
        "person_id": authority.person_id,
        "permission_group_id": authority.permission_group_id,
        "minimum_governance_revision": authority.governance_revision,
        "permission": permission.value,
    }


class HostProjectionBridge(Protocol):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]: ...

    def request_beichen_service(
        self,
        permission: HardPermission,
    ) -> dict[str, object]: ...

    def request_bound_owner_authority(
        self,
        authority: ScheduleRegisteredAuthority,
        permission: HardPermission,
    ) -> dict[str, object]: ...


class _HostResponse(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)


class _ResolvedIdentityResponse(_HostResponse):
    status: Literal["resolved"]
    account_key: NonEmptyString
    record_id: NonEmptyString
    person_id: NonEmptyString
    permission_group_id: NonEmptyString
    revision: int = Field(ge=1)
    person_profile: SenderPersonProfile | None = None


class _ResolvedNativePersonResponse(_HostResponse):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)
    status: Literal["resolved"]
    resolution_basis: Literal[
        "verified_native_server_person_v1", "verified_native_pdi_person_v1"
    ]
    record_id: NonEmptyString
    person_id: NonEmptyString
    permission_group_id: NonEmptyString
    revision: int = Field(ge=1)
    person_profile: SenderPersonProfile


class _UnresolvedIdentityResponse(_HostResponse):
    status: Literal["unresolved"]


class _ConflictingIdentityResponse(_HostResponse):
    status: Literal["conflict"]
    candidate_person_ids: tuple[NonEmptyString, ...] = Field(min_length=2)
    revision: int = Field(ge=1)


class _UnavailableIdentityResponse(_HostResponse):
    status: Literal["unavailable"]


class _ResolvedGovernanceResponse(_HostResponse):
    status: Literal["resolved"]
    group_id: NonEmptyString
    group_name: NonEmptyString
    soft_prompt_description: str = Field(max_length=1_024)
    administrative_identity: bool
    governance_revision: int = Field(ge=1)


class _UnresolvedGovernanceResponse(_HostResponse):
    status: Literal["unresolved"]


class _ConflictingGovernanceResponse(_HostResponse):
    status: Literal["conflict"]


class _UnavailableGovernanceResponse(_HostResponse):
    status: Literal["unavailable"]


class _CurrentAuthorizationResponse(_HostResponse):
    allowed: bool
    person_id: NonEmptyString
    permission: NonEmptyString
    permission_group_id: NonEmptyString
    group_revision: int = Field(ge=1)
    governance_revision: int = Field(ge=1)


class _NativeReadOnlyAuthorizationResponse(_CurrentAuthorizationResponse):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)
    resolution_basis: Literal[
        "verified_native_server_person_v1", "verified_native_pdi_person_v1"
    ]
    allowed: Literal[False]

    @field_validator("allowed", mode="before")
    @classmethod
    def validate_read_only(cls, value):
        if value is not False:
            raise ValueError("native identity projection is read-only")
        return value


class _BeichenAuthorizationResponse(_HostResponse):
    allowed: bool
    principal_id: Literal["beichen"]
    permission: NonEmptyString
    permission_group_id: NonEmptyString
    group_revision: int = Field(ge=1)
    governance_revision: int = Field(ge=1)


def _evidence(
    provider: str,
    evidence_id: str,
    revision: str | None = None,
) -> tuple[ProjectionEvidence, ...]:
    return (
        ProjectionEvidence(
            provider=provider,
            evidence_id=evidence_id,
            revision=revision,
        ),
    )


def _status(payload: object, operation: str) -> str:
    if not isinstance(payload, dict):
        raise HostProjectionContractError(f"{operation}: response must be an object")
    status = payload.get("status")
    if status not in {"resolved", "unresolved", "conflict", "unavailable"}:
        raise HostProjectionContractError(f"{operation}: response status is invalid")
    return status


def _validate(
    model: type[_HostResponse], payload: object, operation: str, *, strict: bool | None = None,
) -> _HostResponse:
    try:
        return model.model_validate(payload, strict=strict)
    except ValidationError as error:
        raise HostProjectionContractError(
            f"{operation}: response does not match the exact contract"
        ) from error


class HostIdentityProjectionPort:
    def __init__(self, bridge: HostProjectionBridge) -> None:
        self._bridge = bridge

    def resolve_identity(self, request: IdentityProjectionRequest) -> IdentityProjection:
        response = self._bridge.request(
            request.run_id,
            XINGSHI_IDENTITY_RESOLVE_OPERATION,
            {
                "ingress_domain": request.path.ingress_domain.value,
                "stable_endpoint": request.path.stable_endpoint,
                "channel_account_id": request.actor.channel_account_id,
            },
        )
        status = _status(response, XINGSHI_IDENTITY_RESOLVE_OPERATION)
        if status == "resolved":
            if response.get("resolution_basis") in (
                "verified_native_server_person_v1", "verified_native_pdi_person_v1"
            ):
                value = _validate(_ResolvedNativePersonResponse, response, XINGSHI_IDENTITY_RESOLVE_OPERATION)
                assert isinstance(value, _ResolvedNativePersonResponse)
                if (value.person_profile.record_id != value.record_id
                        or value.person_profile.person_id != value.person_id
                        or value.person_profile.permission_group_id != value.permission_group_id
                        or value.person_profile.revision != value.revision):
                    raise HostProjectionContractError("xingshi.identity.resolve: native root profile does not match")
                revision = f"xingshi.identity.resolve.native:{value.revision}"
                return IdentityProjection(
                    status=ProjectionStatus.RESOLVED, revision=revision,
                    evidence=_evidence(XINGSHI_IDENTITY_RESOLVE_OPERATION, value.record_id, revision),
                    canonical_subject_id=value.person_id, permission_group_id=value.permission_group_id,
                    person_profile=value.person_profile,
                )
            value = _validate(
                _ResolvedIdentityResponse,
                response,
                XINGSHI_IDENTITY_RESOLVE_OPERATION,
            )
            assert isinstance(value, _ResolvedIdentityResponse)
            if value.person_profile is not None and (
                value.person_profile.record_id != value.record_id
                or value.person_profile.person_id != value.person_id
                or value.person_profile.permission_group_id != value.permission_group_id
                or value.person_profile.revision != value.revision
                or value.person_profile.channel_identity_index.get(value.account_key)
                != request.actor.channel_account_id
            ):
                raise HostProjectionContractError(
                    "xingshi.identity.resolve: profile does not match exact account binding"
                )
            revision = f"xingshi.identity.resolve:{value.revision}"
            projection = IdentityProjection(
                status=ProjectionStatus.RESOLVED,
                revision=revision,
                evidence=_evidence(
                    XINGSHI_IDENTITY_RESOLVE_OPERATION,
                    value.record_id,
                    revision,
                ),
                canonical_subject_id=value.person_id,
                permission_group_id=value.permission_group_id,
                person_profile=value.person_profile,
            )
            if is_beichen_self_identity(projection):
                return projection.model_copy(update={"canonical_display_name": "我自己"})
            return projection
        if status == "conflict":
            value = _validate(
                _ConflictingIdentityResponse,
                response,
                XINGSHI_IDENTITY_RESOLVE_OPERATION,
            )
            assert isinstance(value, _ConflictingIdentityResponse)
            revision = f"xingshi.identity.resolve:{value.revision}"
            return IdentityProjection(
                status=ProjectionStatus.CONFLICT,
                revision=revision,
                evidence=_evidence(
                    XINGSHI_IDENTITY_RESOLVE_OPERATION,
                    "exact-account-binding-conflict",
                    revision,
                ),
                candidate_subject_ids=value.candidate_person_ids,
            )
        response_model = (
            _UnresolvedIdentityResponse
            if status == "unresolved"
            else _UnavailableIdentityResponse
        )
        _validate(response_model, response, XINGSHI_IDENTITY_RESOLVE_OPERATION)
        return IdentityProjection(
            status=ProjectionStatus(status),
            revision=f"xingshi.identity.resolve:{status}:v1",
            evidence=_evidence(
                XINGSHI_IDENTITY_RESOLVE_OPERATION,
                "no-exact-account-binding" if status == "unresolved" else "unavailable",
            ),
        )


class HostGovernanceProjectionPort:
    def __init__(self, bridge: HostProjectionBridge) -> None:
        self._bridge = bridge

    def project_governance(
        self,
        request: GovernanceProjectionRequest,
    ) -> GovernanceProjection:
        identity = request.identity
        if (
            identity.status != ProjectionStatus.RESOLVED
            or identity.canonical_subject_id is None
            or identity.permission_group_id is None
        ):
            raise ValueError("governance projection requires a resolved grouped identity")
        response = self._bridge.request(
            request.run_id,
            BEICHEN_GOVERNANCE_PROJECT_OPERATION,
            {
                "permission_group_id": identity.permission_group_id,
                "canonical_subject_id": identity.canonical_subject_id,
            },
        )
        status = _status(response, BEICHEN_GOVERNANCE_PROJECT_OPERATION)
        if status == "resolved":
            value = _validate(
                _ResolvedGovernanceResponse,
                response,
                BEICHEN_GOVERNANCE_PROJECT_OPERATION,
            )
            assert isinstance(value, _ResolvedGovernanceResponse)
            if value.group_id != identity.permission_group_id:
                raise HostProjectionContractError(
                    "beichen.governance.project: response group does not match identity"
                )
            revision = f"beichen.governance.project:{value.governance_revision}"
            return GovernanceProjection(
                status=ProjectionStatus.RESOLVED,
                revision=revision,
                evidence=_evidence(
                    BEICHEN_GOVERNANCE_PROJECT_OPERATION,
                    identity.canonical_subject_id,
                    revision,
                ),
                group_name=value.group_name,
                soft_prompt_description=value.soft_prompt_description,
                administrative_identity=value.administrative_identity,
                governance_revision=value.governance_revision,
            )
        response_model = {
            "unresolved": _UnresolvedGovernanceResponse,
            "conflict": _ConflictingGovernanceResponse,
            "unavailable": _UnavailableGovernanceResponse,
        }[status]
        _validate(response_model, response, BEICHEN_GOVERNANCE_PROJECT_OPERATION)
        return GovernanceProjection(
            status=ProjectionStatus(status),
            revision=f"beichen.governance.project:{status}:v1",
            evidence=_evidence(BEICHEN_GOVERNANCE_PROJECT_OPERATION, status),
        )


class HostCurrentEffectAuthorizer:
    """Reauthorize effects with the matching current native governance owner."""

    def __init__(self, bridge: HostProjectionBridge) -> None:
        self._bridge = bridge

    def authorize_tool(
        self,
        binding: GovernanceCallerBinding,
        permission: HardPermission,
    ) -> bool:
        value = self._current_response(
            run_id=str(binding.run_id),
            person_id=binding.principal_id,
            permission=permission,
            minimum_governance_revision=binding.governance_revision,
        )
        if (
            permission == HardPermission.AUTOMATION_MANAGE
            and binding.permission_group_id == CORE_ADMIN_GROUP_ID
            and value.permission_group_id != CORE_ADMIN_GROUP_ID
        ):
            return False
        return value.allowed

    def verify_requester(self, binding: GovernanceCallerBinding) -> bool:
        # A denied person permission is expected for delegated non-core requests.
        # Only the host's current, exact requester binding is being verified here.
        value = self._current_response(
            run_id=str(binding.run_id),
            person_id=binding.principal_id,
            permission=HardPermission.AUTOMATION_MANAGE,
            minimum_governance_revision=binding.governance_revision,
        )
        if isinstance(value, _NativeReadOnlyAuthorizationResponse):
            return False
        return value.permission_group_id == binding.permission_group_id

    def authorize_beichen_tool(self, permission: HardPermission) -> bool:
        request = getattr(self._bridge, "request_beichen_service", None)
        if not callable(request):
            raise HostProjectionContractError(
                "trusted Beichen service authority is unavailable"
            )
        response = request(permission)
        value = _validate(
            _BeichenAuthorizationResponse,
            response,
            BEICHEN_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION,
        )
        assert isinstance(value, _BeichenAuthorizationResponse)
        if value.permission != permission.value:
            raise HostProjectionContractError(
                "beichen.governance.authorize_beichen: response scope mismatch"
            )
        return value.allowed

    def authorize_bound_owner_tool(
        self,
        authority: ScheduleRegisteredAuthority,
        permission: HardPermission,
    ) -> bool:
        if permission is not HardPermission.WORKSPACE_WRITE or permission.value not in authority.permissions:
            return False
        response = self._bridge.request_bound_owner_authority(authority, permission)
        operation = BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION
        value = _validate(_CurrentAuthorizationResponse, response, operation, strict=True)
        assert isinstance(value, _CurrentAuthorizationResponse)
        if (
            value.person_id != authority.person_id
            or value.permission != permission.value
            or value.permission_group_id != authority.permission_group_id
            or value.governance_revision < authority.governance_revision
        ):
            raise HostProjectionContractError(f"{operation}: response scope mismatch")
        return value.allowed

    def _current_response(
        self,
        *,
        run_id: str,
        person_id: str,
        permission: HardPermission,
        minimum_governance_revision: int | None,
    ) -> _CurrentAuthorizationResponse:
        response = self._bridge.request(
            run_id,
            BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION,
            {
                "person_id": person_id,
                "permission": permission.value,
            },
        )
        response_type = (
            _NativeReadOnlyAuthorizationResponse
            if isinstance(response, dict) and response.get("resolution_basis") in (
                "verified_native_server_person_v1", "verified_native_pdi_person_v1"
            )
            else _CurrentAuthorizationResponse
        )
        value = _validate(
            response_type,
            response,
            BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION,
        )
        assert isinstance(value, _CurrentAuthorizationResponse)
        if value.person_id != person_id or value.permission != permission.value:
            raise HostProjectionContractError(
                "beichen.governance.authorize_current: response scope mismatch"
            )
        if (
            minimum_governance_revision is not None
            and value.governance_revision < minimum_governance_revision
        ):
            raise HostProjectionContractError(
                "beichen.governance.authorize_current: response revision regressed"
            )
        return value


__all__ = [
    "BEICHEN_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION",
    "BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION",
    "BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION",
    "BEICHEN_GOVERNANCE_PROJECT_OPERATION",
    "XINGSHI_IDENTITY_RESOLVE_OPERATION",
    "HostGovernanceProjectionPort",
    "HostCurrentEffectAuthorizer",
    "HostIdentityProjectionPort",
    "HostProjectionBridge",
    "HostProjectionContractError",
]
