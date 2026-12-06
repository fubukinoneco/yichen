"""Private plugin file requests, distinct from passive Skill material reads."""
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, TypeAdapter

from .project_navigation_wire import ProjectPluginRegistration

OPERATION = "conversation.framework.project.plugin.skill_files"
GATEWAY = "beichen.project_skill.files"
CREATE_CAPABILITY = "beichen.sequence.project_skill_create_text"
CREATE_ROUTE = "beichen-project-skill-create"
CREATE_GATEWAY = "beichen.project_skill.create"
CREATE_OPERATION = "conversation.framework.project.plugin.skill_create"
CREATE_CHECK = "conversation.framework.project_skill.publish"
CHECK = "conversation.framework.project_skill.current"
PREFIX = "project-skill-files-"
PACKAGE = "user.tools.imported_agent_skill.s_yichen_project_"
Id = Annotated[str, Field(pattern=r"^[a-f0-9]{32}$")]


class _Strict(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)


class Roots(_Strict):
    action: Literal["roots"]


class ListFiles(_Strict):
    action: Literal["list"]
    grant_ref: Id
    path: str = Field(default=".", min_length=1, max_length=1024)
    offset: int = Field(default=0, ge=0, le=4096)
    limit: int = Field(default=32, ge=1, le=60)


class ReadText(_Strict):
    action: Literal["read"]
    grant_ref: Id
    path: str = Field(min_length=1, max_length=1024)
    offset: int = Field(default=0, ge=0, le=2**53-1)


class CreateText(_Strict):
    """Private staged creation; deliberately not an action of the read transport."""

    action: Literal["create"]
    grant_ref: Id
    path: str = Field(min_length=1, max_length=1024)
    content: str = Field(max_length=512 * 1024, repr=False)


Action = Annotated[Roots | ListFiles | ReadText, Field(discriminator="action")]
ACTION = TypeAdapter(Action)


class ScopedRead(_Strict):
    owner_person_id: str = Field(min_length=1, max_length=192)
    workspace_id: str = Field(min_length=1, max_length=192)
    registration: ProjectPluginRegistration
    arguments: Action


class NativeRead(ScopedRead):
    challenge: Id


class NativeCreate(_Strict):
    owner_person_id: str = Field(min_length=1, max_length=192)
    workspace_id: str = Field(min_length=1, max_length=192)
    registration: ProjectPluginRegistration
    arguments: CreateText
    challenge: Id
