from __future__ import annotations

from typing import Any, Literal, Self

from pydantic import Field, model_validator

from ..contracts import RequiredTrue, WorkbenchV2Contract
from .descriptors import canonical_tool_sha256 as canonical_sha256
from .registry import (
    RuntimeToolMutationDenied,
    StepToolDisclosure,
    TaskToolEnvelope,
    ToolEnvelopeViolation,
    UnifiedToolRegistry,
)


SKILL_POLICY_SCHEMA_VERSION: Literal["1.0"] = "1.0"


class FrozenSkillDisclosurePolicy(WorkbenchV2Contract):
    """A Skill can reveal frozen tools; it never creates an executor."""

    schema_version: Literal["1.0"] = SKILL_POLICY_SCHEMA_VERSION
    skill_ref: str = Field(min_length=1, max_length=192)
    skill_digest: str = Field(pattern=r"^[0-9a-f]{64}$")
    task_envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    allowed_descriptor_refs: tuple[str, ...] = Field(
        default=(),
        max_length=1_024,
    )
    required_disclosure_tags: tuple[str, ...] = Field(
        default=(),
        max_length=128,
    )
    compiled_by_controller: RequiredTrue
    policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_policy(self) -> Self:
        for values in (
            self.allowed_descriptor_refs,
            self.required_disclosure_tags,
        ):
            if tuple(sorted(set(values))) != values:
                raise ValueError("Skill disclosure sets must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"policy_sha256"})
        if canonical_sha256(unsigned) != self.policy_sha256:
            raise ValueError("Skill disclosure policy digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": SKILL_POLICY_SCHEMA_VERSION, **values}
        payload["policy_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class SkillDisclosureController:
    def __init__(
        self,
        *,
        registry: UnifiedToolRegistry,
    ) -> None:
        self._registry = registry

    def compile_policy(
        self,
        *,
        envelope: TaskToolEnvelope,
        skill_ref: str,
        skill_digest: str,
        requested_descriptor_refs: tuple[str, ...],
        required_disclosure_tags: tuple[str, ...] = (),
    ) -> FrozenSkillDisclosurePolicy:
        requested = tuple(sorted(set(requested_descriptor_refs)))
        tags = tuple(sorted(set(required_disclosure_tags)))
        if requested != requested_descriptor_refs or tags != required_disclosure_tags:
            raise ToolEnvelopeViolation(
                "Skill policy inputs must be sorted and unique"
            )
        envelope_refs = set(envelope.descriptor_refs)
        if not set(requested) <= envelope_refs:
            raise ToolEnvelopeViolation(
                "Skill cannot acquire a tool outside the frozen task envelope"
            )
        by_ref = {
            descriptor.descriptor_ref: descriptor
            for descriptor in envelope.descriptors
        }
        if tags and any(
            not set(tags) <= set(by_ref[ref].progressive_disclosure_tags)
            for ref in requested
        ):
            raise ToolEnvelopeViolation(
                "Skill policy tag does not match its delegated descriptor"
            )
        return FrozenSkillDisclosurePolicy.create(
            skill_ref=skill_ref,
            skill_digest=skill_digest,
            task_envelope_sha256=envelope.envelope_sha256,
            allowed_descriptor_refs=requested,
            required_disclosure_tags=tags,
            compiled_by_controller=True,
        )

    def disclose(
        self,
        *,
        envelope: TaskToolEnvelope,
        policy: FrozenSkillDisclosurePolicy,
        step_id: str,
        policy_receipt_ref: str,
        previous: StepToolDisclosure | None = None,
        disclosed_at_unix_ms: int | None = None,
    ) -> StepToolDisclosure:
        if policy.task_envelope_sha256 != envelope.envelope_sha256:
            raise ToolEnvelopeViolation(
                "Skill policy belongs to another task envelope"
            )
        refs = set(policy.allowed_descriptor_refs)
        if previous is not None:
            refs.update(previous.descriptor_refs)
        return self._registry.disclose_step_tools(
            envelope=envelope,
            step_id=step_id,
            descriptor_refs=tuple(sorted(refs)),
            policy_receipt_ref=policy_receipt_ref,
            previous=previous,
            disclosed_at_unix_ms=disclosed_at_unix_ms,
        )

    @staticmethod
    def reject_runtime_install(*_args: object, **_kwargs: object) -> None:
        raise RuntimeToolMutationDenied(
            "Skills are management-time disclosure policies only"
        )

    @staticmethod
    def reject_runtime_create(*_args: object, **_kwargs: object) -> None:
        raise RuntimeToolMutationDenied(
            "task execution cannot create or expand a Skill"
        )


__all__ = [
    "FrozenSkillDisclosurePolicy",
    "SKILL_POLICY_SCHEMA_VERSION",
    "SkillDisclosureController",
]
