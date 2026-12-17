"""Single-writer directory metadata. Conversation contents only live in JSONL."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
from typing import Literal

from pydantic import Field, model_validator

from core.shared.project_bound_skill_wire import PROJECT_SKILL_LIMIT_MAX, ProjectPluginArchiveSkill
from core.shared.project_navigation_wire import (
    ProjectPluginAbsence, ProjectPluginNoEffect, ProjectPluginRegistration, ProjectPluginWithdrawal,
)
from core.yichen_llm_workbench.v2.agent_runtime.contracts import ObjectId, valid_object_id
from core.yichen_llm_workbench.v2.conversations.history import HistoryError, _load_json, _own_writer, _regular
from core.yichen_llm_workbench.v2.store.store import (
    LedgerCorruptionError,
    StoreUnavailableError,
    _atomic_write_bytes,
    _read_pinned_regular_file,
)

from .contracts import FrameworkError, PermissionMode, ProjectRight, SessionRight
from .permission_policy import PermissionPolicy, Ref
from .wire import MAX_PROJECT_DIRECTORIES, Digest, ProjectPluginAccess, StrictModel

MAX_CATALOG_BYTES = 32 * 1024 * 1024
MAX_SCOPE_GRANTS = 64
MAX_DESIGN_SESSIONS = 32
DESIGN_CREATE_DOMAIN = "conversation.framework.design.create.v1"
DESIGN_SESSION_CREATE_DOMAIN = "conversation.framework.design.sessions.create.v1"
STORAGE_FAILURES = (HistoryError, LedgerCorruptionError, OSError, StoreUnavailableError)
_BOUND_SKILL_MUTATIONS = {"project.plugin.skill.add", "project.plugin.skill.remove"}


def canonical(value: object) -> bytes:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False).encode("utf-8")


def digest(value: object) -> str:
    return hashlib.sha256(canonical(value)).hexdigest()


def design_create_key(workspace_id: str, owner_id: str, mutation_id: str) -> str:
    return digest([DESIGN_CREATE_DOMAIN, workspace_id, owner_id, mutation_id])


def design_session_create_key(workspace_id: str, owner_id: str, project_id: str, anchor_id: str, mutation_id: str) -> str:
    return digest([DESIGN_SESSION_CREATE_DOMAIN, workspace_id, owner_id, project_id, anchor_id, mutation_id])


class ProjectDirectoryRecord(StrictModel):
    grant_ref: ObjectId
    display_path: str | None


class ProjectPluginBinding(StrictModel):
    """The original project's plugin identity. This record alone never grants a file effect."""

    state: Literal["prepared", "active"]
    plugin_id: ObjectId
    directory_access: dict[ObjectId, ProjectPluginAccess] = Field(max_length=MAX_PROJECT_DIRECTORIES)
    name: str | None = Field(default=None, min_length=1, max_length=128)
    purpose: str | None = Field(default=None, min_length=1, max_length=1024)
    registration: ProjectPluginRegistration | None = None
    skill_access_revision: int | None = Field(default=None, ge=0)
    archive_skills: list[ProjectPluginArchiveSkill] = Field(default_factory=list, max_length=PROJECT_SKILL_LIMIT_MAX)

    @model_validator(mode="after")
    def validate_skill(self):
        slots = [item.slot for item in self.archive_skills]
        if (slots != sorted(set(slots)) or any(not item.matches_plugin(self.plugin_id) for item in self.archive_skills)
                or slots and (self.registration is not None or self.state != "active")):
            raise ValueError("invalid project archive Skill bindings")
        if self.registration is not None and (
                self.registration.skill.package_id != "user.tools.imported_agent_skill.s_yichen_project_" + self.plugin_id
                or not self.name or not self.purpose):
            raise ValueError("invalid project plugin registration")
        if self.state == "active":
            if not self.archive_skills and (self.registration is None or self.skill_access_revision is None):
                raise ValueError("project plugin has no accepted Skill")
            if self.registration is None and self.skill_access_revision is not None:
                raise ValueError("project plugin has no legacy Skill use revision")
        elif self.skill_access_revision is not None:
            raise ValueError("prepared project plugin has an active use revision")
        return self


class ReadOnlyScopeGrant(StrictModel):
    """Private directory identity for bounded engineering reads, not a project root grant."""

    subject_id: str
    directory: str = Field(min_length=1, max_length=4096)
    device: int = Field(ge=0)
    inode: int = Field(ge=0)
    version: int = Field(default=1, ge=1)
    revoked: bool = False


class ProjectRecord(StrictModel):
    project_id: ObjectId
    title: str
    owner_id: str
    workspace_id: str
    revision: int = Field(default=1, ge=1)
    permission_revision: int = Field(default=0, ge=0)
    created_at_unix_ms: int
    updated_at_unix_ms: int
    directory_grant_ref: str | None = None
    directory_display_path: str | None = None
    selected_directories: list[ProjectDirectoryRecord] = Field(default_factory=list, max_length=MAX_PROJECT_DIRECTORIES)
    parent_project_id: ObjectId | None = None
    logical: bool = False
    deleting: bool = False
    grants: dict[str, list[ProjectRight]] = Field(default_factory=dict)
    project_plugin: ProjectPluginBinding | None = None
    project_plugin_pending: Digest | None = None
    scope_grants: dict[ObjectId, ReadOnlyScopeGrant] = Field(default_factory=dict, max_length=MAX_SCOPE_GRANTS)

    def directory_grants(self, *, include_selected: bool = True) -> tuple[ProjectDirectoryRecord, ...]:
        # The original grant keeps its identity and priority without a migration.
        legacy = () if self.directory_grant_ref is None else (
            ProjectDirectoryRecord(grant_ref=self.directory_grant_ref, display_path=self.directory_display_path),)
        return (*legacy, *self.selected_directories) if include_selected else legacy


class AdditionalDirectoryGrant(StrictModel):
    subject_id: Ref
    access: Literal["read", "write"]
    request_sha256: Digest
    revoked: bool = False


class SessionRecord(StrictModel):
    conversation_id: ObjectId
    project_id: ObjectId
    agent_uid: ObjectId
    title: str
    owner_id: str
    revision: int = Field(default=1, ge=1)
    permission_revision: int = Field(default=0, ge=0)
    owner_epoch: int = Field(default=0, ge=0)
    created_at_unix_ms: int
    updated_at_unix_ms: int
    permission_mode: PermissionMode
    state: Literal["preparing", "open", "deleting"] = "preparing"
    grants: dict[str, list[SessionRight]] = Field(default_factory=dict)
    additional_directories: dict[ObjectId, AdditionalDirectoryGrant] = Field(default_factory=dict, max_length=64)
    scope_grants: dict[ObjectId, ReadOnlyScopeGrant] = Field(default_factory=dict, max_length=MAX_SCOPE_GRANTS)
    retiring_agents: list[ObjectId] = Field(default_factory=list)


class MutationRecord(StrictModel):
    operation: str
    request_sha256: Digest
    project_id: ObjectId
    conversation_id: ObjectId | None = None
    state: Literal["preparing", "deleting", "done", "retired"] = "done"
    response: dict | None = None


class Catalog(StrictModel):
    version: Literal[1, 2] = 1
    generation: int = Field(default=0, ge=0)
    projects: dict[ObjectId, ProjectRecord] = Field(default_factory=dict)
    sessions: dict[ObjectId, SessionRecord] = Field(default_factory=dict)
    mutations: dict[Digest, MutationRecord] = Field(default_factory=dict)
    permission_policies: dict[Ref, PermissionPolicy] = Field(default_factory=dict)
    directory_cleanup_refs: list[ObjectId] = Field(default_factory=list)
    project_skill_limit: int = Field(default=1, ge=1, le=PROJECT_SKILL_LIMIT_MAX)
    project_skill_limit_revision: int = Field(default=0, ge=0, le=2**53 - 1)

    def design_session_anchors(self, *, include_preparing: bool = False) -> dict[tuple[str, str], str]:
        """Map exact design creation receipts to their original document session."""
        roots = {}
        ambiguous = set()
        possible_members = []
        for key, record in self.mutations.items():
            if record.operation != "session.create" or record.response is None:
                continue
            project = self.projects.get(record.project_id)
            session = self.sessions.get(record.conversation_id)
            mutation_id = record.response.get("mutation_id")
            if (project is None or not project.logical or session is None or session.project_id != project.project_id
                    or project.owner_id != session.owner_id or not valid_object_id(mutation_id)):
                continue
            if record.state == "done" and session.state != "preparing":
                # Retain the original receipt domain used by existing single-session designs.
                if key == design_create_key(project.workspace_id, session.owner_id, mutation_id):
                    prior = roots.setdefault(project.project_id, session.conversation_id)
                    if prior != session.conversation_id:
                        ambiguous.add(project.project_id)
                    continue
                view = record.response.get("session")
                locator = view.get("session") if isinstance(view, dict) else None
                if (not isinstance(locator, dict) or view.get("project_id") != project.project_id
                        or locator.get("authority") != "workbench" or locator.get("source_workspace_id") != project.workspace_id
                        or locator.get("conversation_id") != session.conversation_id):
                    continue
            elif not (include_preparing and record.state == session.state == "preparing"):
                continue
            possible_members.append((project, session, mutation_id, key))
        for project_id in ambiguous:
            roots.pop(project_id)
        anchors = {(project_id, anchor_id): anchor_id for project_id, anchor_id in roots.items()}
        for project, session, mutation_id, key in possible_members:
            anchor_id = roots.get(project.project_id)
            if (anchor_id is not None and anchor_id != session.conversation_id and self.sessions[anchor_id].state == "open"
                    and key == design_session_create_key(project.workspace_id, project.owner_id,
                                                         project.project_id, anchor_id, mutation_id)):
                anchors[project.project_id, session.conversation_id] = anchor_id
        return anchors

    def requires_v2(self) -> bool:
        # Older development builds wrote these extensions as v1. Keep them
        # readable and mark the new contract only on the next real commit.
        return (self.version == 2 or self.project_skill_limit != 1 or self.project_skill_limit_revision != 0
                or any(row.project_plugin is not None and row.project_plugin.archive_skills
                       for row in self.projects.values())
                or any(row.operation in _BOUND_SKILL_MUTATIONS
                       or (row.response is not None and (
                           # V1 import receipts never had a format discriminator.
                           (row.operation == "conversation.framework.project.plugin.archive.import" and "format" in row.response)
                           or (row.operation in {"project.plugin.release", "project.plugin.delete"}
                               and row.response.get("private_material_plan") is not None)))
                       for row in self.mutations.values()))

    @model_validator(mode="after")
    def validate_references(self) -> Catalog:
        if any(key != record.project_id for key, record in self.projects.items()):
            raise ValueError("project key mismatch")
        pending = set(self.directory_cleanup_refs)
        if len(pending) != len(self.directory_cleanup_refs):
            raise ValueError("repeated project directory cleanup")
        plugin_ids = set()
        for project in self.projects.values():
            refs = [item.grant_ref for item in project.directory_grants()]
            if len(refs) > MAX_PROJECT_DIRECTORIES or len(refs) != len(set(refs)) or pending.intersection(refs):
                raise ValueError("invalid project directory grants")
            binding = project.project_plugin
            if project.project_plugin_pending is not None:
                intent = self.mutations.get(project.project_plugin_pending)
                if (project.logical or project.parent_project_id is not None or intent is None
                        or intent.project_id != project.project_id or intent.state != "preparing"
                        or intent.operation not in ({"project.plugin.convert", "project.plugin.update",
                                                     "project.plugin.release", "project.plugin.delete"} | _BOUND_SKILL_MUTATIONS)
                        or project.deleting != (intent.operation == "project.plugin.delete")):
                    raise ValueError("invalid project plugin intent")
            if binding is not None:
                if (project.logical or project.parent_project_id is not None or binding.plugin_id in plugin_ids
                        or not binding.directory_access.keys() <= set(refs)):
                    raise ValueError("invalid project plugin binding")
                plugin_ids.add(binding.plugin_id)
            if project.parent_project_id is not None:
                parent = self.projects.get(project.parent_project_id)
                if (parent is None or parent is project or parent.logical or project.logical
                        or parent.parent_project_id is not None or parent.workspace_id != project.workspace_id):
                    raise ValueError("invalid project hierarchy")
        agents = set()
        logical_sessions = {}
        for key, session in self.sessions.items():
            project = self.projects.get(session.project_id)
            if (key != session.conversation_id or project is None or session.agent_uid in agents
                    or pending.intersection(session.additional_directories)):
                raise ValueError("session key mismatch")
            agents.add(session.agent_uid)
            if project.logical:
                if session.owner_id != project.owner_id:
                    raise ValueError("invalid logical project")
                logical_sessions.setdefault(project.project_id, []).append(key)
        shared = [(project_id, members) for project_id, members in logical_sessions.items() if len(members) > 1]
        if shared:
            anchors = self.design_session_anchors(include_preparing=True)
            for project_id, members in shared:
                anchor_id = anchors.get((project_id, members[0]))
                if (anchor_id is None or anchor_id not in members or len(members) > MAX_DESIGN_SESSIONS
                        or any(anchors.get((project_id, member)) != anchor_id for member in members)):
                    raise ValueError("invalid logical project")
        return self


class CatalogStore:
    def __init__(self, root: Path) -> None:
        self._file = root / "directory.json"
        self._writer = _own_writer(root / ".directory.lock")
        self._unknown = False
        try:
            self._writer.verify_live_epoch_hold()
            try:
                content = _read_pinned_regular_file(self._file, max_bytes=MAX_CATALOG_BYTES)
            except FileNotFoundError:
                self.state = Catalog()
            else:
                self.state = Catalog.model_validate(_load_json(content))
        except BaseException:
            self._writer.close()
            raise

    def ensure_open(self) -> None:
        if self._unknown:
            raise FrameworkError("storage_result_unknown")
        try:
            self._writer.verify_live_epoch_hold()
        except STORAGE_FAILURES as error:
            raise FrameworkError("storage_unavailable") from error

    def commit(self, **changes: object) -> None:
        self.ensure_open()
        candidate = self.state.model_copy(update={
            **changes, "version": self.state.version, "generation": self.state.generation + 1})
        if candidate.version == 1 and (candidate.requires_v2() or self.state.requires_v2()):
            candidate = candidate.model_copy(update={"version": 2})
        value = candidate.model_dump(mode="json")
        # Keep the existing representation for rows not using the extensions.
        if not candidate.directory_cleanup_refs:
            value.pop("directory_cleanup_refs")
        if candidate.project_skill_limit == 1 and candidate.project_skill_limit_revision == 0:
            value.pop("project_skill_limit")
            value.pop("project_skill_limit_revision")
        for project in value["projects"].values():
            if not project["scope_grants"]:
                project.pop("scope_grants")
            if not project["selected_directories"]:
                project.pop("selected_directories")
            if project["project_plugin"] is None:
                project.pop("project_plugin")
            else:
                project["project_plugin"] = {key: val for key, val in project["project_plugin"].items() if val is not None}
                if not project["project_plugin"]["archive_skills"]:
                    project["project_plugin"].pop("archive_skills")
            if project["project_plugin_pending"] is None:
                project.pop("project_plugin_pending")
        for session in value["sessions"].values():
            if not session["scope_grants"]:
                session.pop("scope_grants")
        encoded = canonical(value)
        if len(encoded) > MAX_CATALOG_BYTES:
            raise FrameworkError("directory_capacity")
        try:
            try:
                _regular(self._file)
            except FileNotFoundError:
                pass
            _atomic_write_bytes(self._file, encoded, stage="conversation.framework.directory")
            self._writer.verify_live_epoch_hold()
        except STORAGE_FAILURES as error:
            self._unknown = True
            raise FrameworkError("storage_result_unknown") from error
        self.state = candidate

    def close(self) -> None:
        self._writer.close()
