"""Original Sequence owner proofs; not capabilities or permission grants."""
from typing import Annotated

from pydantic import BaseModel, ConfigDict, Field

from .sequence_skill_wire import SkillMaterialPin

Digest = Annotated[str, Field(pattern=r"^[a-f0-9]{64}$")]


class _Proof(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


class ProjectPluginRegistration(_Proof):
    skill: SkillMaterialPin
    registration_id: str = Field(pattern=r"^toolreg_[a-f0-9]{32}$")
    registration_revision: int = Field(ge=1)
    operation_id: Digest


class ProjectPluginWithdrawal(_Proof):
    registration: ProjectPluginRegistration
    withdrawn_revision: int = Field(ge=2)
    operation_id: Digest


class ProjectPluginAbsence(_Proof):
    """A later real head or tombstone, not a withdrawal performed by this request."""
    registration: ProjectPluginRegistration
    observed_revision: int = Field(ge=2)
    operation_id: Digest


class ProjectPluginNoEffect(_Proof):
    previous: ProjectPluginRegistration | None
    operation_id: Digest
