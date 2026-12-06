"""Closed private Workbench/Sequence authoring requests. No identity or authority in tool arguments."""
from __future__ import annotations

import json
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator


class _Wire(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)


ScopeId = Annotated[str, Field(min_length=1, max_length=256)]
ProposalId = Annotated[str, Field(pattern=r"^[0-9a-f]{32}$")]
Digest = Annotated[str, Field(pattern=r"^[0-9a-f]{64}$")]
Revision = Annotated[int, Field(ge=1, le=(1 << 53) - 1)]
Version = Annotated[str, Field(min_length=1, max_length=128)]

EDIT_HOST_OPERATION = "llm.workbench.sequence.edit"
EDIT_HOST_ROUTE = "llm-workbench-sequence-edit"
EDIT_GATE_OPERATION = "host.workbench.sequence.edit_gate"
EDIT_OPERATION = "host.workbench.sequence.edit"
EDIT_SETTINGS_OPERATION = "settings.sequence.edit"


class EditIdentity(_Wire):
    owner_person_id: ScopeId
    subject_id: ScopeId
    workspace_id: ScopeId
    identity_epoch: ScopeId

    def key(self) -> tuple[str, str, str, str]:
        return self.owner_person_id, self.subject_id, self.workspace_id, self.identity_epoch


class EditScope(EditIdentity):
    project_id: ScopeId
    conversation_id: ScopeId
    owner_epoch: int = Field(ge=0, le=(1 << 53) - 1)
    workbench_worker: ScopeId
    preference_revision: int = Field(ge=0, le=(1 << 53) - 1)

    def receipt_scope(self) -> dict:
        # The native identity and logical session generation still apply after
        # a worker restart. This exception is only for a read-only receipt.
        return self.model_dump(exclude={"workbench_worker", "preference_revision"})


class EditTarget(_Wire):
    kind: Literal["tool", "mcp", "skill", "ability"]
    package_id: str = Field(pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$", max_length=256)

    @model_validator(mode="after")
    def owner_namespace(self):
        if self.kind == "ability":
            if self.package_id.startswith("beichen."):
                raise ValueError("A release-owned ability is not editable.")
        elif not self.package_id.startswith("user.tools.") or len(self.package_id) > 128:
            raise ValueError("Use an exact authored tool package ID.")
        return self


class EditBase(_Wire):
    revision: Revision
    version: Version
    manifest_sha256: Digest


class EditInspect(_Wire):
    target: EditTarget


class SkillTextEdit(_Wire):
    path: str = Field(min_length=1, max_length=256)
    text: str = Field(max_length=8192)


class EditProtocolGraph(_Wire):
    entry_node: str = Field(min_length=1, max_length=128)
    nodes: list[dict] = Field(min_length=1, max_length=64)
    bindings: list[dict] = Field(max_length=128)


class EditPrepare(EditInspect):
    base: EditBase
    new_version: Version | None = None
    reason: str = Field(min_length=1, max_length=512)
    display_name: str | None = Field(default=None, min_length=1, max_length=128)
    description: str | None = Field(default=None, min_length=1, max_length=3072)
    material_text: str | None = Field(default=None, min_length=1, max_length=8192)
    skill_materials: list[SkillTextEdit] = Field(default_factory=list, max_length=8)
    protocol_graph: EditProtocolGraph | None = None

    @field_validator("new_version", "reason", "display_name", "description")
    @classmethod
    def exact_text(cls, value):
        if value is not None and (not value.strip() or value != value.strip() or "\0" in value):
            raise ValueError("Expected nonempty exact authoring text")
        return value

    @model_validator(mode="after")
    def require_change(self):
        if (self.display_name is None and self.description is None and self.material_text is None
                and not self.skill_materials and self.protocol_graph is None):
            raise ValueError("An edit must change definition or material")
        texts = [self.material_text or "", *(item.text for item in self.skill_materials)]
        if sum(len(text.encode("utf-8")) for text in texts) > 8192 or any("\0" in text for text in texts):
            raise ValueError("Edited material exceeds the private tool byte limit")
        paths = {item.path for item in self.skill_materials}
        if "SKILL.md" in paths or len(paths) != len(self.skill_materials):
            raise ValueError("Use the exact distinct owned Skill members and the separately pinned SKILL.md entry.")
        if self.target.kind == "ability" and (self.material_text is not None or self.skill_materials):
            raise ValueError("A passive composition has no editable package materials.")
        if self.protocol_graph is not None and (self.target.kind != "ability" or len(json.dumps(
                self.protocol_graph.model_dump(), ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode("utf-8")) > 8192):
            raise ValueError("Use one bounded passive composition graph.")
        return self


class EditReference(_Wire):
    proposal_id: ProposalId
    candidate_sha256: Digest


class EditApply(EditReference, EditInspect):
    pass


class EditHistoryPin(EditApply):
    owner_sha256: Digest


EDIT_HISTORY_FIELD = "_sequence_edit_receipt_locator"


def valid_edit_history(value) -> bool:
    try:
        return EditHistoryPin.model_validate(value).model_dump() == value
    except (ValueError, TypeError):
        return False


class EditIssuer(_Wire):
    kind: Literal["person", "beichen"]
    principal_id: ScopeId
    governance_revision: Revision
    authority_sha256: Digest
    credential_revision: Revision | None = None
    record_revision: Revision | None = None


class EditCheckpoint(_Wire):
    lease_id: ProposalId
    binding_sha256: Digest
    challenge_id: ProposalId
    phase: Literal["stage", "publish"]


class EditCommit(EditApply):
    stage_id: ProposalId
    issuer: EditIssuer


EDIT_ARGUMENT_MODELS = {"inspect": EditInspect, "prepare": EditPrepare,
                        "apply": EditApply, "receipt": EditApply}


class WorkbenchEditPacket(_Wire):
    scope: EditScope
    action: Literal["inspect", "prepare", "authorize", "stage", "commit", "receipt"]
    arguments: dict
    dispatch_id: ProposalId | None = None

    @model_validator(mode="after")
    def require_admission(self):
        if (self.action in {"authorize", "stage", "commit"}) != (self.dispatch_id is not None):
            raise ValueError("Publication authority requires its exact live native dispatch")
        return self


class NativeEditPacket(_Wire):
    viewer: EditIdentity
    worker_generation: Revision
    action: Literal["list", "preview", "grant", "revoke"]
    arguments: dict
