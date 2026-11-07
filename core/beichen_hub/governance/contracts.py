from __future__ import annotations

from dataclasses import dataclass, replace
from datetime import datetime, timedelta, timezone
from enum import StrEnum
import hashlib
import json
import re
import secrets
from typing import Final
from uuid import uuid4


UTC: Final = timezone.utc
GOVERNANCE_VOTE_WINDOW: Final = timedelta(hours=168)
_GROUP_ID_RE: Final = re.compile(r"^PGR_[0-9A-HJKMNP-TV-Z]{26}$")
_SHA256_RE: Final = re.compile(r"^[0-9a-f]{64}$")


class HardPermission(StrEnum):
    """The complete, deliberately small, set of group-level hard controls."""

    # Proactive outbound messaging is intentionally absent.  It is a Beichen
    # owned capability, not a permission borrowed from the current speaker.

    GROUP_POLICY_MANAGE = "group.policy.manage"
    GROUP_MEMBERSHIP_ASSIGN = "group.membership.assign"
    MEMORY_PRIVILEGED_MAINTAIN = "memory.privileged_maintain"
    CONNECTOR_MANAGE = "connector.manage"
    RESTRICTED_DATA_ACCESS = "restricted_data.access"
    AUTOMATION_MANAGE = "automation.manage"
    WORKSPACE_WRITE = "workspace.write"
    PROCESS_CONTROL = "process.control"
    EXTERNAL_PUBLISH = "external.publish"
    THREAD_CROSS_CONTROL = "thread.cross_control"
    SYSTEM_MAINTENANCE = "system.maintenance"
    SYSTEM_SETTINGS = "system.settings"


ALL_HARD_PERMISSIONS: Final[frozenset[HardPermission]] = frozenset(HardPermission)
ASSIGNABLE_HARD_PERMISSIONS: Final[frozenset[HardPermission]] = frozenset(
    permission
    for permission in ALL_HARD_PERMISSIONS
    if permission is not HardPermission.MEMORY_PRIVILEGED_MAINTAIN
)


class DefaultGroupKind(StrEnum):
    CORE_ADMIN = "core_admin"
    NORMAL_ADMIN = "normal_admin"
    USER = "user"
    BLACKLIST = "blacklist"
    STRANGER = "stranger"


# These are fixed installation seeds, not ordinal role names. Opaque stable IDs
# prevent a caller from treating a guessed role name or a small integer as proof
# of authority; they never appear in the soft prompt projection.
CORE_ADMIN_GROUP_ID: Final = "PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W"
NORMAL_ADMIN_GROUP_ID: Final = "PGR_WVD0EXE06D9D24CDTRYNR2CGSG"
USER_GROUP_ID: Final = "PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ"
BLACKLIST_GROUP_ID: Final = "PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF"
STRANGER_GROUP_ID: Final = "PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP"
_DEFAULT_GROUP_IDS: Final = {
    DefaultGroupKind.CORE_ADMIN: CORE_ADMIN_GROUP_ID,
    DefaultGroupKind.NORMAL_ADMIN: NORMAL_ADMIN_GROUP_ID,
    DefaultGroupKind.USER: USER_GROUP_ID,
    DefaultGroupKind.BLACKLIST: BLACKLIST_GROUP_ID,
    DefaultGroupKind.STRANGER: STRANGER_GROUP_ID,
}


@dataclass(frozen=True, slots=True)
class PermissionGroup:
    group_id: str
    name: str
    soft_prompt_description: str
    hard_permissions: frozenset[HardPermission]
    revision: int = 1
    builtin_kind: DefaultGroupKind | None = None

    def __post_init__(self) -> None:
        if not _GROUP_ID_RE.fullmatch(self.group_id):
            raise ValueError("permission group ID is invalid")
        if not self.name.strip() or len(self.name) > 128:
            raise ValueError("permission group name is invalid")
        if len(self.soft_prompt_description) > 1_024:
            raise ValueError("permission group prompt description is too long")
        if self.revision < 1:
            raise ValueError("permission group revision is invalid")
        if not isinstance(self.hard_permissions, frozenset) or not all(
            isinstance(permission, HardPermission)
            for permission in self.hard_permissions
        ):
            raise ValueError("permission group hard permissions are invalid")
        if self.builtin_kind is not None and self.group_id != _DEFAULT_GROUP_IDS[
            self.builtin_kind
        ]:
            raise ValueError("builtin group ID is fixed")
        for builtin_kind, builtin_group_id in _DEFAULT_GROUP_IDS.items():
            if (
                self.group_id == builtin_group_id
                and self.builtin_kind != builtin_kind
            ):
                raise ValueError("default group kind is fixed")
        if self.group_id == CORE_ADMIN_GROUP_ID:
            if self.builtin_kind != DefaultGroupKind.CORE_ADMIN:
                raise ValueError("core group kind is fixed")
            if self.hard_permissions != ALL_HARD_PERMISSIONS:
                raise ValueError("core group must keep every hard permission")
        if self.group_id == STRANGER_GROUP_ID:
            if self.builtin_kind != DefaultGroupKind.STRANGER:
                raise ValueError("stranger group kind is fixed")
            if self.hard_permissions:
                raise ValueError("stranger group cannot have hard permissions")
            if (
                self.name != "陌生人组"
                or self.soft_prompt_description != "尚未建立稳定社会关系。"
            ):
                raise ValueError("stranger group projection is fixed")

    @property
    def is_core_group(self) -> bool:
        return self.group_id == CORE_ADMIN_GROUP_ID


def default_permission_groups() -> tuple[PermissionGroup, ...]:
    """Creates the five fixed starting groups without granting non-core rights."""

    return (
        PermissionGroup(
            group_id=CORE_ADMIN_GROUP_ID,
            name="核心管理员",
            soft_prompt_description="核心资格与实际治理流程由系统硬控制决定。",
            hard_permissions=ALL_HARD_PERMISSIONS,
            builtin_kind=DefaultGroupKind.CORE_ADMIN,
        ),
        PermissionGroup(
            group_id=NORMAL_ADMIN_GROUP_ID,
            name="普通管理员",
            soft_prompt_description="这是权限分组提示，不代表核心管理员资格。",
            hard_permissions=frozenset(),
            builtin_kind=DefaultGroupKind.NORMAL_ADMIN,
        ),
        PermissionGroup(
            group_id=USER_GROUP_ID,
            name="普通用户",
            soft_prompt_description="按普通交流与既有工具边界处理。",
            hard_permissions=frozenset(),
            builtin_kind=DefaultGroupKind.USER,
        ),
        PermissionGroup(
            group_id=BLACKLIST_GROUP_ID,
            name="黑名单",
            soft_prompt_description="这是软提示分组，不等同于任何渠道拒收名单。",
            hard_permissions=frozenset(),
            builtin_kind=DefaultGroupKind.BLACKLIST,
        ),
        PermissionGroup(
            group_id=STRANGER_GROUP_ID,
            name="陌生人组",
            soft_prompt_description="尚未建立稳定社会关系。",
            hard_permissions=frozenset(),
            builtin_kind=DefaultGroupKind.STRANGER,
        ),
    )


def new_permission_group_id() -> str:
    """Allocates an opaque custom-group ID; the repository still enforces uniqueness."""

    alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
    value = int.from_bytes(secrets.token_bytes(16), "big")
    encoded = ["0"] * 26
    for index in range(25, -1, -1):
        encoded[index] = alphabet[value & 0x1F]
        value >>= 5
    return f"PGR_{''.join(encoded)}"


class PrincipalKind(StrEnum):
    PERSON = "person"
    SOFTWARE = "software"


@dataclass(frozen=True, slots=True)
class PrincipalRef:
    """A reference, not a second identity or person table."""

    kind: PrincipalKind
    principal_id: str

    def __post_init__(self) -> None:
        if not self.principal_id.strip() or len(self.principal_id) > 256:
            raise ValueError("principal ID is invalid")
        if self.kind == PrincipalKind.PERSON and not self.principal_id.startswith(
            "PID_"
        ):
            raise ValueError("person principal must reference an M2 PID")
        if self.kind == PrincipalKind.SOFTWARE and not re.fullmatch(
            r"[a-z][a-z0-9_.-]{0,127}", self.principal_id
        ):
            raise ValueError("software principal ID is invalid")

    @classmethod
    def person(cls, person_id: str) -> "PrincipalRef":
        return cls(PrincipalKind.PERSON, person_id)

    @property
    def key(self) -> str:
        return f"{self.kind.value}:{self.principal_id}"


BEICHEN_SOFTWARE_PRINCIPAL: Final = PrincipalRef(
    PrincipalKind.SOFTWARE, "beichen"
)


class CoreAdminStatus(StrEnum):
    PENDING = "pending"
    ACTIVE = "active"
    REMOVED = "removed"


class CredentialState(StrEnum):
    READY = "ready"
    LOCKED = "locked"
    REVOKED = "revoked"


@dataclass(frozen=True, slots=True)
class ExternalCoreAdmin:
    """External core eligibility; the Beichen switch remains a separate fact."""

    principal: PrincipalRef
    status: CoreAdminStatus
    credential_state: CredentialState
    credential_record_id: str
    credential_revision: int = 1
    revision: int = 1

    def __post_init__(self) -> None:
        if self.principal.kind != PrincipalKind.PERSON:
            raise ValueError("external core administrators must reference people")
        # This is the non-secret identifier returned by yichen-identity's
        # credential host, never a password, verifier, pepper, or secret ref.
        if not re.fullmatch(r"gcred[0-9a-f]{32}", self.credential_record_id):
            raise ValueError("external core credential record ID is invalid")
        if self.credential_revision < 1 or self.revision < 1:
            raise ValueError("core administrator revision is invalid")

    @property
    def snapshot_eligible(self) -> bool:
        # A locked credential remains in the denominator; it cannot shrink votes.
        return self.status == CoreAdminStatus.ACTIVE

    @property
    def may_cast_vote(self) -> bool:
        return self.snapshot_eligible and self.credential_state == CredentialState.READY


class ProposalKind(StrEnum):
    ADD_EXTERNAL_CORE_ADMIN = "add_external_core_admin"
    REMOVE_EXTERNAL_CORE_ADMIN = "remove_external_core_admin"
    PERSONA_UPDATE = "persona_update"
    WORK_MODE_UPDATE = "work_mode_update"
    CANVAS_REPLACE = "canvas_replace"
    BEICHEN_CORE_SWITCH = "beichen_core_switch"


CREATABLE_PROPOSAL_KINDS: Final[frozenset[ProposalKind]] = frozenset(
    {
        ProposalKind.ADD_EXTERNAL_CORE_ADMIN,
        ProposalKind.REMOVE_EXTERNAL_CORE_ADMIN,
        ProposalKind.PERSONA_UPDATE,
        ProposalKind.WORK_MODE_UPDATE,
    }
)


class VoteRule(StrEnum):
    UNANIMOUS = "unanimous"
    STRICT_TWO_THIRDS = "strict_two_thirds"
    ALL_VOTERS_MAJORITY = "all_voters_majority"


class ProposalState(StrEnum):
    PENDING = "pending"
    APPROVED = "approved"
    REJECTED = "rejected"
    EXPIRED = "expired"
    INVALIDATED = "invalidated"
    APPLYING = "applying"
    APPLIED = "applied"
    APPLY_FAILED = "apply_failed"


TERMINAL_PROPOSAL_STATES: Final[frozenset[ProposalState]] = frozenset(
    {
        ProposalState.REJECTED,
        ProposalState.EXPIRED,
        ProposalState.INVALIDATED,
        ProposalState.APPLIED,
        ProposalState.APPLY_FAILED,
    }
)


class VoteDecision(StrEnum):
    YES = "yes"
    NO = "no"


def _validate_proposal_target_fields(
    kind: ProposalKind,
    target_principal: PrincipalRef | None,
    desired_beichen_core_enabled: bool | None,
) -> None:
    if kind in {
        ProposalKind.ADD_EXTERNAL_CORE_ADMIN,
        ProposalKind.REMOVE_EXTERNAL_CORE_ADMIN,
    }:
        if target_principal is None or target_principal.kind != PrincipalKind.PERSON:
            raise ValueError("external core proposal needs an M2 person target")
        if desired_beichen_core_enabled is not None:
            raise ValueError("external core proposal cannot carry a Beichen switch")
        return
    if kind == ProposalKind.BEICHEN_CORE_SWITCH:
        if target_principal != BEICHEN_SOFTWARE_PRINCIPAL:
            raise ValueError("Beichen switch target is fixed")
        if not isinstance(desired_beichen_core_enabled, bool):
            raise ValueError("Beichen switch needs its desired state")
        return
    if target_principal is not None or desired_beichen_core_enabled is not None:
        raise ValueError("content proposal cannot carry a principal switch target")


@dataclass(frozen=True, slots=True)
class ProposalDraft:
    kind: ProposalKind
    candidate_ref: str
    candidate_hash: str
    candidate_byte_length: int
    base_revision: str
    target_principal: PrincipalRef | None = None
    desired_beichen_core_enabled: bool | None = None
    requested_by: PrincipalRef | None = None

    def __post_init__(self) -> None:
        if not self.candidate_ref.strip() or len(self.candidate_ref) > 1_024:
            raise ValueError("candidate reference is invalid")
        _require_sha256(self.candidate_hash, "candidate hash")
        if self.candidate_byte_length < 0:
            raise ValueError("candidate byte length is invalid")
        if not self.base_revision.strip() or len(self.base_revision) > 256:
            raise ValueError("proposal base revision is invalid")
        _validate_proposal_target_fields(
            self.kind,
            self.target_principal,
            self.desired_beichen_core_enabled,
        )


@dataclass(frozen=True, slots=True)
class GovernanceProposal:
    proposal_id: str
    kind: ProposalKind
    candidate_ref: str
    candidate_hash: str
    candidate_byte_length: int
    base_revision: str
    governance_revision: int
    eligible_voters: tuple[PrincipalRef, ...]
    vote_rule: VoteRule
    required_approvals: int | None
    created_at: datetime
    deadline_at: datetime
    target_principal: PrincipalRef | None = None
    desired_beichen_core_enabled: bool | None = None
    requested_by: PrincipalRef | None = None
    state: ProposalState = ProposalState.PENDING

    def __post_init__(self) -> None:
        if not self.proposal_id.strip() or len(self.proposal_id) > 128:
            raise ValueError("proposal ID is invalid")
        _require_sha256(self.candidate_hash, "candidate hash")
        if self.candidate_byte_length < 0 or self.governance_revision < 1:
            raise ValueError("proposal counters are invalid")
        if not self.base_revision.strip() or not self.candidate_ref.strip():
            raise ValueError("proposal binding is incomplete")
        _validate_proposal_target_fields(
            self.kind,
            self.target_principal,
            self.desired_beichen_core_enabled,
        )
        if not self.eligible_voters:
            raise ValueError("a proposal needs at least one frozen voter")
        if len(set(self.eligible_voters)) != len(self.eligible_voters):
            raise ValueError("proposal voter snapshot contains duplicates")
        expected_rule, expected_required = proposal_rule(
            self.kind,
            len(self.eligible_voters),
        )
        if (
            self.vote_rule != expected_rule
            or self.required_approvals != expected_required
        ):
            raise ValueError("proposal vote rule does not match its frozen voter snapshot")
        _require_aware(self.created_at, "proposal creation time")
        _require_aware(self.deadline_at, "proposal deadline")
        if self.deadline_at <= self.created_at:
            raise ValueError("proposal deadline must follow creation")
        if self.deadline_at != self.created_at + GOVERNANCE_VOTE_WINDOW:
            raise ValueError("proposal deadline must use the fixed 168-hour window")
        if self.vote_rule == VoteRule.ALL_VOTERS_MAJORITY:
            if self.required_approvals is not None:
                raise ValueError("all-voters-majority cannot carry a fixed count")
        elif self.required_approvals is None or not 1 <= self.required_approvals <= len(
            self.eligible_voters
        ):
            raise ValueError("proposal required approval count is invalid")

    def with_state(self, state: ProposalState) -> "GovernanceProposal":
        return replace(self, state=state)


@dataclass(frozen=True, slots=True)
class VoteRecord:
    proposal_id: str
    voter: PrincipalRef
    decision: VoteDecision
    cast_at: datetime
    reauth_receipt_id: str | None = None

    def __post_init__(self) -> None:
        if not self.proposal_id.strip():
            raise ValueError("vote proposal ID is invalid")
        _require_aware(self.cast_at, "vote time")


@dataclass(frozen=True, slots=True)
class ReauthReceipt:
    """A verified yichen-identity vote receipt with no secret material.

    Its fields deliberately mirror the signed claims emitted by
    ``GovernanceCredentialHost``. Signature validation happens in the protected
    host adapter before this value reaches the governance transaction.
    """

    receipt_id: str
    principal: PrincipalRef
    proposal_id: str
    candidate_hash: str
    decision: VoteDecision
    credential_revision: int
    issued_at: datetime
    expires_at: datetime
    nonce: str
    signing_key_id: str

    def __post_init__(self) -> None:
        if self.principal.kind != PrincipalKind.PERSON:
            raise ValueError("reauth receipts are only for external human administrators")
        if not self.receipt_id.strip() or not self.proposal_id.strip():
            raise ValueError("reauth receipt binding is invalid")
        _require_sha256(self.candidate_hash, "reauth receipt candidate hash")
        if (
            self.credential_revision < 1
            or not self.nonce
            or not self.signing_key_id
        ):
            raise ValueError("reauth receipt metadata is invalid")
        _require_aware(self.issued_at, "reauth issue time")
        _require_aware(self.expires_at, "reauth expiry time")
        if self.expires_at <= self.issued_at:
            raise ValueError("reauth receipt expiry is invalid")

    def is_valid_at(self, now: datetime) -> bool:
        _require_aware(now, "reauth validation time")
        return self.issued_at <= now < self.expires_at


class ApplyOutcome(StrEnum):
    APPLIED = "applied"
    FAILED = "failed"


@dataclass(frozen=True, slots=True)
class ApplyCommand:
    proposal_id: str
    kind: ProposalKind
    candidate_ref: str
    candidate_hash: str
    candidate_byte_length: int
    base_revision: str
    governance_revision: int
    target_principal: PrincipalRef | None
    desired_beichen_core_enabled: bool | None


@dataclass(frozen=True, slots=True)
class ApplyReceipt:
    receipt_id: str
    proposal_id: str
    candidate_hash: str
    governance_revision: int
    outcome: ApplyOutcome
    owner_receipt_hash: str
    recorded_at: datetime

    def __post_init__(self) -> None:
        if not self.receipt_id.startswith("APR_"):
            raise ValueError("apply receipt ID is invalid")
        _require_sha256(self.candidate_hash, "apply candidate hash")
        _require_sha256(self.owner_receipt_hash, "owner receipt hash")
        if self.governance_revision < 1:
            raise ValueError("apply receipt revision is invalid")
        _require_aware(self.recorded_at, "apply receipt time")

    @classmethod
    def deterministic(
        cls,
        *,
        proposal: GovernanceProposal,
        outcome: ApplyOutcome,
        owner_receipt_hash: str,
        recorded_at: datetime,
    ) -> "ApplyReceipt":
        _require_sha256(owner_receipt_hash, "owner receipt hash")
        payload = {
            "proposal_id": proposal.proposal_id,
            "candidate_hash": proposal.candidate_hash,
            "governance_revision": proposal.governance_revision,
            "outcome": outcome.value,
            "owner_receipt_hash": owner_receipt_hash,
        }
        digest = hashlib.sha256(
            json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
        ).hexdigest()
        return cls(
            receipt_id=f"APR_{digest[:40]}",
            proposal_id=proposal.proposal_id,
            candidate_hash=proposal.candidate_hash,
            governance_revision=proposal.governance_revision,
            outcome=outcome,
            owner_receipt_hash=owner_receipt_hash,
            recorded_at=recorded_at,
        )


def new_proposal_id() -> str:
    return f"GVP_{uuid4().hex}"


def proposal_rule(kind: ProposalKind, voter_count: int) -> tuple[VoteRule, int | None]:
    if voter_count < 1:
        raise ValueError("a governance vote needs at least one voter")
    if kind in {
        ProposalKind.ADD_EXTERNAL_CORE_ADMIN,
        ProposalKind.REMOVE_EXTERNAL_CORE_ADMIN,
        ProposalKind.BEICHEN_CORE_SWITCH,
    }:
        return VoteRule.UNANIMOUS, voter_count
    if kind in {ProposalKind.PERSONA_UPDATE, ProposalKind.WORK_MODE_UPDATE}:
        return VoteRule.STRICT_TWO_THIRDS, (2 * voter_count) // 3 + 1
    if kind == ProposalKind.CANVAS_REPLACE:
        return VoteRule.ALL_VOTERS_MAJORITY, None
    raise ValueError(f"unsupported proposal kind: {kind}")


def _require_sha256(value: str, field_name: str) -> None:
    if not _SHA256_RE.fullmatch(value):
        raise ValueError(f"{field_name} is invalid")


def _require_aware(value: datetime, field_name: str) -> None:
    if value.tzinfo is None or value.utcoffset() is None:
        raise ValueError(f"{field_name} must be timezone-aware")
