"""Host-only identity and capability inputs for the conversation authority."""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal

from core.llm_core.approval_evidence import ReviewUserIntent
from core.yichen_llm_workbench.v2.agent_runtime.contracts import HardDenialReason, InteractiveError

PermissionMode = Literal["full", "auto_review", "user_approval", "custom"]
ReviewRiskLevel = Literal["low", "medium", "high", "unknown"]
ProjectRight = Literal["read", "create_session", "manage"]
SessionRight = Literal["read", "send", "manage", "approve"]


class FrameworkError(InteractiveError):
    def __init__(self, reason: str) -> None:
        super().__init__(f"conversation.framework.{reason}")


def _identity_text(value: str) -> bool:
    if type(value) is not str or not 0 < len(value) <= 256 or value.strip() != value or "\0" in value:
        return False
    try:
        value.encode("utf-8")
    except UnicodeError:
        return False
    return True


@dataclass(frozen=True, slots=True)
class FrameworkActor:
    """A current authenticated registration, not fields from a browser request.

    The host must change permission_revision when an identity session or its
    delegated ceilings change. Permission effects re-read the live registration.
    """

    subject_id: str
    workspace_id: str
    core_admin: bool = False
    features: frozenset[str] = frozenset()
    model_refs: frozenset[str] = frozenset()
    tool_refs: frozenset[str] = frozenset()
    permission_revision: int = 0
    allowed_permission_modes: frozenset[PermissionMode] = frozenset(("full", "auto_review", "user_approval", "custom"))
    registration_revision: int = 0

    def __post_init__(self) -> None:
        if (not _identity_text(self.subject_id) or not _identity_text(self.workspace_id)
                or type(self.core_admin) is not bool or type(self.permission_revision) is not int
                or self.permission_revision < 0
                or type(self.registration_revision) is not int or self.registration_revision < 0
                or type(self.allowed_permission_modes) is not frozenset
                or not self.allowed_permission_modes <= {"full", "auto_review", "user_approval", "custom"}
                or any(type(items) is not frozenset or not all(_identity_text(item) for item in items)
                       for items in (self.features, self.model_refs, self.tool_refs))):
            raise FrameworkError("actor_invalid")


@dataclass(frozen=True, slots=True)
class DirectoryGrant:
    """Opaque reference to a host-verified working directory and its rights.

    Resolve it at the effect boundary. This is neither a path nor a shell sandbox.
    """

    grant_ref: str
    display_path: str | None = None


@dataclass(frozen=True, slots=True)
class ConversationScope:
    project_id: str
    conversation_id: str
    owner_epoch: int
    directory_grant_ref: str | None
    permission_mode: PermissionMode
    records_root: Path
    directory_grant_refs: tuple[str, ...] = ()


@dataclass(frozen=True, slots=True)
class ToolCapability:
    """Decision ceiling of the actual effect owner for these exact arguments.

    'denied' is final in every mode, including unsupported confinement or an
    effect above the actor's ceiling. 'covered' means already authorized.
    'approvable' requires an actual effect boundary within that ceiling and a
    safe, sufficient human/reviewer projection.
    """

    disposition: Literal["denied", "covered", "approvable"]
    preview: dict | None = None
    custom: Literal["deny", "allow", "user_approval", "auto_review"] = "deny"
    effect_revision: str = ""
    # Set only by the trusted effect owner, never by tool arguments or a model.
    requires_human_approval: bool = False
    hard_deny_reason: HardDenialReason | None = None
    review_risk: ReviewRiskLevel | None = None
    review_risk_reason: str | None = None
    review_risk_revision: int | None = None


@dataclass(frozen=True, slots=True)
class ApprovalReview:
    approval_id: str
    subject_id: str
    project_id: str
    conversation_id: str
    action: str
    ref: str
    action_sha256: str
    permission_revision: str
    preview: dict
    # Advisory fact from the owner. A reviewer cannot invent the grant.
    authorization: Literal["within_owner_ceiling", "covered"] = "within_owner_ceiling"
    user_intent: ReviewUserIntent | None = field(default=None, repr=False)
    model_explanation: str | None = field(default=None, repr=False)
    observed_prior_effect: dict | None = field(default=None, repr=False)
    verified_target_reference: dict | None = field(default=None, repr=False)


@dataclass(frozen=True, slots=True)
class ApprovalReviewDecision:
    outcome: Literal["approve", "escalate_user"]
    reason: str | None = field(default=None, repr=False)
