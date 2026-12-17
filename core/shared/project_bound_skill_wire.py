"""Private identities shared by the project catalog and the original Sequence owner."""
from __future__ import annotations

import re
from typing import Annotated

from pydantic import BaseModel, ConfigDict, Field

from .project_navigation_wire import Digest, ProjectPluginRegistration


PROJECT_SKILL_LIMIT_MAX = 8
PROJECT_SKILL_ZIP_MAX_BYTES = 16 * 1024 * 1024
PROJECT_SKILL_EXPANSION_MAX_BYTES = 32 * 1024 * 1024
PROJECT_SKILL_STORAGE = "project_bound_skill_material"
Slot = Annotated[str, Field(pattern=r"^skill-[1-8]$")]
_PACKAGE = "user.tools.imported_agent_skill.s_yichen_project_"
_ALIAS = re.compile(re.escape(_PACKAGE) + r"([a-f0-9]{32})_(skill_[1-8])_([a-f0-9]{16})")


def skill_package(plugin_id: str, slot: str, origin_ref: str) -> str:
    return f"{_PACKAGE}{plugin_id}_{slot.replace('-', '_')}_{origin_ref[:16]}"


def bound_skill_package(package_id: str) -> tuple[str, str] | None:
    match = _ALIAS.fullmatch(package_id)
    return None if match is None else (match[1], match[2].replace('_', '-'))


class ProjectSkillSource(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)
    slot: Slot
    sha256: Digest


class ProjectPluginArchiveSkill(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)
    slot: Slot
    archive_sha256: Digest
    origin_ref: Digest
    name: str = Field(pattern=r"^[a-z0-9]+(?:-[a-z0-9]+)*$", max_length=64)
    registration: ProjectPluginRegistration

    def matches_plugin(self, plugin_id: str) -> bool:
        return (self.registration.skill.package_id == skill_package(plugin_id, self.slot, self.origin_ref)
                and self.registration.registration_revision == 1)
