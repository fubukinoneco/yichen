"""Persisted conversation ceilings and the native registration projection."""

from __future__ import annotations

from typing import Annotated, Literal

from pydantic import Field, StringConstraints, field_validator, model_validator

from .contracts import FrameworkActor, PermissionMode
from .wire import StrictModel

PERMISSION_MODES = ("full", "auto_review", "user_approval", "custom")
FEATURES = (
    "project.read", "project.create", "project.create_session", "project.manage",
    "session.read", "session.create", "session.send", "session.manage", "session.approve",
    "attachment.read", "attachment.attach", "agent.read", "tool.execute",
    "plugin.read", "plugin.use", "voice.use",
)
SubjectKind = Literal["local_owner", "member", "guest_ai", "native_software", "host_framework"]
CustomDecision = Literal["deny", "allow", "user_approval", "auto_review"]
Ref = Annotated[str, StringConstraints(min_length=1, max_length=256, pattern=r"^[\x21-\x7e]+$")]
Revision = Annotated[int, Field(ge=0, le=2**53 - 1)]
MAX_SUBJECTS = 514
MAX_OPTIONS = 1024


class RegisteredSubject(StrictModel):
    subject_id: Ref
    display_name: str = Field(min_length=1, max_length=256)
    kind: SubjectKind
    status: Literal["active", "inactive", "unavailable"]
    core_admin: bool | None
    registration_revision: Revision = 0

    @model_validator(mode="after")
    def verify_source(self):
        if (not self.display_name.strip()
                or any(ord(char) < 32 or 127 <= ord(char) <= 159 for char in self.display_name)
                or (self.status == "unavailable") != (self.core_admin is None)
                or (self.core_admin and self.kind not in {"local_owner", "host_framework"})
                or (self.kind == "local_owner" and (self.status != "active" or self.core_admin is not True))):
            raise ValueError("invalid subject projection")
        self.display_name.encode("utf-8")
        return self


class RegisteredRoster(StrictModel):
    server_status: Literal["ready", "not_configured", "unavailable"]
    subjects: list[RegisteredSubject] = Field(max_length=MAX_SUBJECTS)

    @model_validator(mode="after")
    def verify_sources(self):
        if (len({row.subject_id for row in self.subjects}) != len(self.subjects)
                or sum(row.kind == "local_owner" for row in self.subjects) != 1
                or (self.server_status != "ready" and any(row.kind != "local_owner" for row in self.subjects))):
            raise ValueError("invalid roster projection")
        return self


class PermissionModelOption(StrictModel):
    ref: Ref
    channel_id: Ref
    display_name: str = Field(min_length=1, max_length=160)


class SubjectCeiling(StrictModel):
    features: list[Ref] = Field(default_factory=list, max_length=len(FEATURES))
    allowed_modes: list[PermissionMode] = Field(default_factory=lambda: ["user_approval"], min_length=1, max_length=4)
    model_refs: list[Ref] = Field(default_factory=list, max_length=MAX_OPTIONS)
    tool_refs: list[Ref] = Field(default_factory=list, max_length=MAX_OPTIONS)

    @field_validator("features", "allowed_modes", "model_refs", "tool_refs")
    @classmethod
    def unique(cls, values):
        if len(values) != len(set(values)):
            raise ValueError("duplicate ceiling value")
        return sorted(values)

    @field_validator("features")
    @classmethod
    def known_features(cls, values):
        if not set(values) <= set(FEATURES):
            raise ValueError("unknown framework feature")
        return values

    @field_validator("allowed_modes")
    @classmethod
    def include_human_review(cls, values):
        if "user_approval" not in values:
            raise ValueError("human approval is the restricted fallback")
        return values


class SubjectPolicy(StrictModel):
    revision: Revision
    ceiling: SubjectCeiling


ReviewRiskMode = Literal["allow", "auto_review", "user_approval"]
UnknownRiskMode = Literal["auto_review", "user_approval"]


class ReviewRiskRules(StrictModel):
    """Choices for reviewable effects, never a grant or a mandatory human-gate override."""

    low: ReviewRiskMode = "allow"
    medium: ReviewRiskMode = "auto_review"
    high: ReviewRiskMode = "auto_review"
    unknown: UnknownRiskMode = "user_approval"


class PermissionPolicy(StrictModel):
    revision: Revision = 0
    custom_revision: Revision = 0
    review_risk_revision: Revision = 0
    review_risk_rules: ReviewRiskRules = Field(default_factory=ReviewRiskRules)
    default_mode: PermissionMode = "user_approval"
    custom_rules: dict[Ref, CustomDecision] = Field(default_factory=dict, max_length=MAX_OPTIONS)
    subjects: dict[Ref, SubjectPolicy] = Field(default_factory=dict, max_length=MAX_SUBJECTS)

    def actor_for(self, registration: RegisteredSubject, workspace_id: str) -> FrameworkActor | None:
        """Use only after the caller's transport independently proves this registration."""
        if registration.status != "active":
            return None
        entry = self.subjects.get(registration.subject_id)
        ceiling = entry.ceiling if entry is not None else SubjectCeiling()
        return FrameworkActor(
            registration.subject_id, workspace_id, core_admin=registration.core_admin is True,
            features=frozenset(ceiling.features), model_refs=frozenset(ceiling.model_refs),
            tool_refs=frozenset(ceiling.tool_refs),
            permission_revision=0 if entry is None else entry.revision,
            allowed_permission_modes=frozenset(ceiling.allowed_modes),
            registration_revision=registration.registration_revision,
        )
