"""Private material selection contract, shared by both native harness adapters."""
from __future__ import annotations

from typing import Annotated

from pydantic import BaseModel, ConfigDict, Field


SKILL_ROUTE = "llm-workbench-sequence-skill"
SKILL_OPERATION = "llm.workbench.sequence.skill"
SKILL_NATIVE_OPERATIONS = frozenset("host.workbench.sequence.skill_" + action for action in (
    "offer", "check", "activate", "read", "terminal",
))
SKILL_READ_DESCRIPTOR_REF = "workbench.common.sequence-skill-resource.v1"
SKILL_MATERIAL_DESCRIPTOR_REF = "workbench.common.sequence-skill-material.v1"
SKILL_READ_CAPABILITY = "sequence.skill.read"
SKILL_BODY_MAX_BYTES = 64 * 1024
SKILL_PAGE_MAX_BYTES = 4 * 1024
SKILL_OFFER_LIMIT = 16
SKILL_METADATA_MAX_BYTES = 6 * 1024
BEICHEN_SKILL_TASK_PORT_REF = "port:llm-workbench-beichen-v2"
BEICHEN_SKILL_TASK_CALLER_INSTANCE = "beichen-primary"


class SkillMaterialPin(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)

    package_id: str = Field(pattern=r"^user\.tools\.imported_agent_skill\.s_[a-z0-9_]+$", max_length=128)
    version: str = Field(pattern=r"^[0-9a-f]{64}$")
    content_pin: str = Field(pattern=r"^[0-9a-f]{64}$")


class OfficialSkillMaterialPin(BaseModel):
    """A release-owned protocol version and its verified standard package tree."""

    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    package_id: str = Field(pattern=r"^(?:beichen|yichen)\.[a-z0-9_.-]+$", max_length=128)
    version: str = Field(min_length=1, max_length=128)
    content_pin: str = Field(pattern=r"^[0-9a-f]{64}$")


_TaskScopeRef = Annotated[str, Field(min_length=1, max_length=192, pattern=r"^[A-Za-z0-9_.:@-]+$")]


class BeichenTaskSkillScope(BaseModel):
    """Private receipt locator, never task input or a material-use grant."""

    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    owner_person_id: _TaskScopeRef
    subject_id: _TaskScopeRef
    workspace_id: _TaskScopeRef
    identity_epoch: _TaskScopeRef
    workbench_worker: _TaskScopeRef
    call_id: str = Field(pattern=r"^call_[a-f0-9]{32}$")

    def matches_submission(self, request):
        return (request.task_port_ref == BEICHEN_SKILL_TASK_PORT_REF
                and request.external_task_ref == "beichen-task:" + self.call_id
                and request.caller_idempotency_key == "beichen-submit-" + self.call_id)
