"""Original Sequence heads for complete, locally attached project Skills."""
from __future__ import annotations

from contextlib import closing, nullcontext
from dataclasses import dataclass
import json
import os
from pathlib import Path
from threading import RLock
from time import monotonic, time_ns
from typing import Annotated, Literal

from pydantic import Field, TypeAdapter

from core.shared.project_bound_skill_wire import (
    PROJECT_SKILL_EXPANSION_MAX_BYTES, PROJECT_SKILL_LIMIT_MAX, PROJECT_SKILL_STORAGE,
    PROJECT_SKILL_ZIP_MAX_BYTES, ProjectPluginArchiveSkill, ProjectSkillSource, bound_skill_package, skill_package,
)
from core.shared.project_navigation_wire import Digest
from core.shared.windows_mxc_paths import pinned_directory

from ..capabilities.notes import _event_scope
from ..capabilities.tool_package_contracts import ToolBindingKind
from ..contracts import CapabilityDefinition, EventType, canonical_json_hash, utc_now
from ..errors import HubRuntimeError
from .caller_access import CallerAccessTarget, _unique_object
from .package_archive import hash_bytes, read_archive, read_owned_file
from .project_navigation_owner import _Packet, _Ref, _registration
from .standard_skill_package import from_standard_skill_archive


class _Project(_Packet):
    subject_id: _Ref
    project_id: str = Field(pattern=r"^[a-f0-9]{32}$")


class _Install(_Project):
    origin_ref: Digest
    sources: list[ProjectSkillSource] = Field(min_length=1, max_length=PROJECT_SKILL_LIMIT_MAX)


class _Stage(_Install):
    action: Literal["bound_stage"]


class _Register(_Install):
    action: Literal["bound_register"]
    commit_deadline_unix_ms: int = Field(gt=0)


class _Receipt(_Install):
    action: Literal["bound_receipt"]


class _Status(_Project):
    action: Literal["bound_status"]
    skills: list[ProjectPluginArchiveSkill] = Field(min_length=1, max_length=PROJECT_SKILL_LIMIT_MAX)


class _Removal(_Project):
    mutation_ref: Digest
    skills: list[ProjectPluginArchiveSkill] = Field(min_length=1, max_length=PROJECT_SKILL_LIMIT_MAX)


class _Withdraw(_Removal):
    action: Literal["bound_withdraw"]
    commit_deadline_unix_ms: int = Field(gt=0)


class _WithdrawReceipt(_Removal):
    action: Literal["bound_withdraw_receipt"]


PACKET = TypeAdapter(Annotated[_Stage | _Register | _Receipt | _Status | _Withdraw | _WithdrawReceipt,
                               Field(discriminator="action")])


@dataclass(slots=True)
class _Prepared:
    actor: tuple
    fingerprint: str
    expires: float
    generation: int
    candidates: list


def _scope(packet):
    return packet.model_dump(mode="json", include={"owner_person_id", "subject_id", "workspace_id", "project_id", "plugin_id"})


def _key(kind, identity):
    return "project-bound-skill:" + kind + ":" + identity


def _leaf_operation(scope, origin_ref, slot):
    return canonical_json_hash(["project.bound-skill.head.v2", scope, origin_ref, slot])


def _read_project_file(path, max_bytes):
    guard = pinned_directory(path.parent) if os.name == "nt" else nullcontext()
    with guard:
        return read_owned_file(path, max_bytes=max_bytes)


class ProjectBoundSkills:
    def __init__(self, author, access, catalog_root: Path, native_owner):
        self.author, self._access = author, access
        self.catalog_root, self.native_owner = catalog_root, native_owner
        self._lock = RLock()
        self._prepared = None

    def snapshot(self):
        # This is the existing owner's atomic catalog, not a shadow grant store.
        # The locator is fixed by native at worker start, never from a packet or archive.
        try:
            value = json.loads(_read_project_file(self.catalog_root / "directory.json", 32*1024*1024),
                               object_pairs_hook=_unique_object)
            if (type(value) is dict and type(value.get("version")) is int and value["version"] in (1, 2)
                    and type(value.get("projects")) is dict):
                return value
        except (OSError, RuntimeError, ValueError, RecursionError):
            pass
        return None

    @staticmethod
    def _project(state, scope, *, allow_pending=False):
        row = state["projects"].get(scope["project_id"])
        binding = row.get("project_plugin") if type(row) is dict else None
        if (type(binding) is not dict or row.get("project_id") != scope["project_id"]
                or row.get("workspace_id") != scope["workspace_id"] or row.get("owner_id") != scope["subject_id"]
                or row.get("logical") is not False or row.get("parent_project_id") is not None
                or not allow_pending and (row.get("deleting") is not False or row.get("project_plugin_pending") is not None)
                or binding.get("plugin_id") != scope["plugin_id"]):
            return None, None
        return row, binding

    def _record(self, key):
        rows = self.author._read("SELECT action, fingerprint, result_json FROM operations WHERE operation_id=?", (key,))
        return None if not rows else (*rows[0][:2], json.loads(rows[0][2], object_pairs_hook=_unique_object))

    def _exact_head(self, scope, item):
        if not item.matches_plugin(scope["plugin_id"]) or item.registration.operation_id != _leaf_operation(
                scope, item.origin_ref, item.slot):
            return None
        proof = item.registration
        head = self.author.read_current_owned_head(proof.skill.package_id, ToolBindingKind.SKILL)
        record = self._record(_key("head", proof.operation_id)) if head is not None else None
        if (record is None or record[0] != "register" or record[2].get("project_bound_skill_source") != {
                    **scope, "origin_ref": item.origin_ref, "slot": item.slot, "sha256": item.archive_sha256}
                or _registration(record[2], proof.operation_id) != proof or head.registration_id != proof.registration_id
                or head.revision != proof.registration_revision or head.definition.version != proof.skill.version
                or head.definition.display_name != item.name or record[2].get("candidate_id") != head.candidate_id
                or self.author.binding_hash(head.definition, head.manifest) != proof.skill.content_pin):
            return None
        return head

    def _eligible(self, state, scope, package_id):
        _, binding = self._project(state, scope)
        if binding is None or binding.get("state") != "active":
            return None
        for raw in binding.get("archive_skills", []):
            item = ProjectPluginArchiveSkill.model_validate(raw)
            if item.registration.skill.package_id == package_id:
                return self._exact_head(scope, item)
        return None

    def workbench_head(self, package_id, caller, *, state=None):
        identify = bound_skill_package(package_id)
        if identify is None or caller.owner_person_id != self.native_owner:
            return None
        state = self.snapshot() if state is None else state
        if state is None:
            return None
        project = state["projects"].get(caller.project_id)
        if (type(project) is not dict or project.get("owner_id") != caller.subject_id
                or project.get("workspace_id") != caller.workspace_id or project.get("deleting") is not False):
            return None
        scope = {"owner_person_id": caller.owner_person_id, "subject_id": caller.subject_id,
                 "workspace_id": caller.workspace_id, "project_id": project.get("parent_project_id") or caller.project_id,
                 "plugin_id": identify[0]}
        return self._eligible(state, scope, package_id)

    def _beichen_items(self, package_ids, event, surface, expected):
        trusted = _event_scope(event)
        if trusted is None or trusted[0] != self.native_owner or event.event_type != EventType.MESSAGE:
            return frozenset()
        owner, workspace, _, subject, _ = trusted
        state = self.snapshot()
        if state is None:
            return frozenset()
        projects = {row["project_plugin"]["plugin_id"]: pid for pid, row in state["projects"].items()
                    if type(row) is dict and type(row.get("project_plugin")) is dict
                    and row.get("workspace_id") == workspace and row.get("owner_id") == subject}
        allowed = set()
        for package_id in package_ids:
            identity = bound_skill_package(package_id)
            if identity is None or identity[0] not in projects:
                continue
            scope = {"owner_person_id": owner, "subject_id": subject, "workspace_id": workspace,
                     "project_id": projects[identity[0]], "plugin_id": identity[0]}
            head = self._eligible(state, scope, package_id)
            if (head is not None and (expected is None or head.definition == expected)
                    and self._access().allows("beichen", CallerAccessTarget(kind="skill", id=package_id), surface)):
                allowed.add(package_id)
        if allowed:
            latest = self.snapshot()
            if latest is None or state["projects"] != latest["projects"]:
                return frozenset()
        return frozenset(allowed)

    def allowed_beichen(self, package_ids, event, surface="discovery", *, expected=None):
        try:
            return self._beichen_items(package_ids, event, surface, expected)
        except (OSError, RuntimeError, ValueError, TypeError, KeyError, HubRuntimeError):
            return frozenset()

    def allow_managed_use(self, definition, context, child_service):
        package_id = definition.package_id
        if not bound_skill_package(package_id):
            return True
        event = context.root_event
        if (event is None or event.event_id != context.event_id or event.source != context.source
                or event.actor != context.actor or event.session != context.session):
            return False
        if _event_scope(event) is None:
            try:
                # Resource reads may continue in the exact admitted Skill child;
                # generic child messages and copied metadata are not authority.
                request = child_service.current_skill_material(context)
                if (request.binding_ref != package_id or request.version != definition.binding.version
                        or request.sha256 != definition.binding.definition_hash):
                    return False
                record = child_service.original_monitoring_record(context.run_id)
                parent = child_service.original_monitoring_record(record.managed_child_binding.parent_run_id)
                event = parent.root_event
            except (OSError, RuntimeError, ValueError, HubRuntimeError):
                return False
        return package_id in self.allowed_beichen((package_id,), event, "use", expected=definition)

    def _install_fingerprint(self, packet):
        return canonical_json_hash([_scope(packet), packet.origin_ref,
                                    [item.model_dump(mode="json") for item in packet.sources]])

    def _admit_install(self, packet):
        state, scope = self.snapshot(), _scope(packet)
        if state is None:
            raise ValueError("Project owner unavailable")
        project, binding = self._project(state, scope, allow_pending=True)
        marker = state.get("mutations", {}).get(packet.origin_ref)
        if (project is None or binding.get("registration") is not None or project.get("deleting") is not False
                or type(marker) is not dict or marker.get("project_id") != packet.project_id
                or marker.get("state") != "preparing"):
            raise ValueError("Original installation is not pending")
        operation, value = marker["operation"], marker["response"]
        expected = [item.model_dump(mode="json") for item in packet.sources]
        existing = binding.get("archive_skills", [])
        slots = [item.slot for item in packet.sources]
        limit = state.get("project_skill_limit", 1)
        if (type(limit) is not int or not 1 <= limit <= PROJECT_SKILL_LIMIT_MAX
                or len(existing) + len(slots) > limit or slots != sorted(set(slots))
                or set(slots).intersection(row["slot"] for row in existing)):
            raise ValueError("Original installation no longer fits its local binding limit")
        if operation == "conversation.framework.project.plugin.archive.import":
            if (project.get("project_plugin_pending") is not None or existing or value.get("phase") != "skills"
                    or value.get("plugin_id") != packet.plugin_id or value.get("skills") != expected):
                raise ValueError("Original import no longer authorizes this Skill batch")
        elif (operation != "project.plugin.skill.add" or project.get("project_plugin_pending") != packet.origin_ref
                or value.get("plugin_id") != packet.plugin_id or value.get("skill_sources") != expected
                or value.get("request", {}).get("expected_revision") != project["revision"] or len(expected) != 1):
            raise ValueError("Original author request no longer authorizes this Skill")
        return {row["name"] for row in existing}

    def _stage(self, packet, fence):
        names = self._admit_install(packet)
        author, registry = self.author, self.author.registry
        if registry is None:
            raise RuntimeError("Original Sequence registry unavailable")
        generation, candidates, total, expanded = registry.generation, [], 0, 0
        for item in packet.sources:
            path = self.catalog_root.parent / PROJECT_SKILL_STORAGE / packet.plugin_id / packet.origin_ref / (item.slot + ".zip")
            data = _read_project_file(path, PROJECT_SKILL_ZIP_MAX_BYTES-total)
            if not data or hash_bytes(data) != item.sha256:
                raise ValueError("The exact accepted Skill archive changed")
            total += len(data)
            files = read_archive(data, max_expanded_bytes=PROJECT_SKILL_EXPANSION_MAX_BYTES-expanded)
            expanded += sum(map(len, files.values()))
            if expanded > PROJECT_SKILL_EXPANSION_MAX_BYTES:
                raise ValueError("Project Skill expansion exceeds its bound")
            package = skill_package(packet.plugin_id, item.slot, packet.origin_ref)
            definition, owned = from_standard_skill_archive(files, project_package_id=package)
            if definition.display_name in names:
                raise ValueError("The project already binds a Skill with this original name")
            names.add(definition.display_name)
            manifest, candidate = author.store.save_tool_candidate(definition, materials=owned, required_paths=list(owned))
            resolution = author.binding_resolver.resolve(definition=definition, manifest=manifest, materials=owned, context=None)
            if not manifest.content_complete or not resolution.execution_admissible or resolution.effect_profile is None:
                raise ValueError("The original managed Skill owner rejected this material")
            accepted = author.derive_definition(definition, manifest, resolution.effect_profile)
            candidates.append((item, candidate.name, definition, manifest, accepted))
        with fence():
            self._admit_install(packet)
            self._prepared = _Prepared((packet.identity_epoch, packet.worker_generation), self._install_fingerprint(packet),
                                        monotonic()+120, generation, candidates)
        return {"state": "staged"}

    def _receipt(self, key, action, fingerprint):
        row = self._record(key)
        if row is None:
            return {"state": "unknown"}
        if row[0] != action or row[1] != fingerprint:
            raise ValueError("Project Skill operation identity conflict")
        return row[2]

    def _install_receipt(self, packet):
        result = self._receipt(_key("install", packet.origin_ref), "project_skill_install", self._install_fingerprint(packet))
        if result.get("state") == "registered" and not all(self._exact_head(_scope(packet), ProjectPluginArchiveSkill.model_validate(item))
                                                          for item in result["skills"]):
            return {"state": "unknown"}
        return result

    def _register(self, packet, commit):
        author, registry = self.author, self.author.registry
        key, fingerprint = _key("install", packet.origin_ref), self._install_fingerprint(packet)
        # Mutation ingress is one-shot. An existing outcome is never another write.
        if self._record(key) is not None:
            return self._install_receipt(packet)
        prepared, self._prepared = self._prepared, None
        with author._lock, closing(author._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            occupied = {package: CapabilityDefinition.model_validate_json(raw).llm_name for package, raw in db.execute(
                        "SELECT package_id, accepted_definition_json FROM heads")}
            namespace = set(occupied.values())
            if registry is not None:
                namespace.update(row.llm_name for row in registry.directory_inventory())
            broken = (prepared is None or prepared.fingerprint != fingerprint or prepared.expires <= monotonic()
                      or prepared.actor != (packet.identity_epoch, packet.worker_generation) or registry is None
                      or registry.generation != prepared.generation
                      or any(definition.package_id in occupied or definition.llm_name in namespace
                             for _, _, definition, _, _ in prepared.candidates))
            with commit():
                self._admit_install(packet)
                result = {"state": "not_applied"}
                if not broken:
                    scope, skills = _scope(packet), []
                    for item, candidate, definition, manifest, accepted in prepared.candidates:
                        op_id = _leaf_operation(scope, packet.origin_ref, item.slot)
                        source = {**scope, "origin_ref": packet.origin_ref, "slot": item.slot, "sha256": item.sha256}
                        row = author._insert_registration(db, candidate, definition, manifest, accepted, 1, _key("head", op_id),
                                                          canonical_json_hash(source), {"project_bound_skill_source": source})
                        skills.append(ProjectPluginArchiveSkill(slot=item.slot, archive_sha256=item.sha256,
                            origin_ref=packet.origin_ref, name=definition.display_name, registration=_registration(row, op_id)))
                    result = {"state": "registered", "skills": [item.model_dump(mode="json") for item in skills]}
                db.execute("INSERT INTO operations VALUES(?,?,?,?)", (key, "project_skill_install", fingerprint, json.dumps(result)))
                db.commit()
        if result["state"] == "registered":
            registry.reload()
            return self._install_receipt(packet)
        return result

    def _status(self, packet):
        state, scope = self.snapshot(), _scope(packet)
        if state is None:
            raise ValueError("Original project catalog unavailable")
        project, binding = self._project(state, scope, allow_pending=True)
        stored = () if binding is None else binding.get("archive_skills", ())
        rows, access = [], self._access()
        for item in packet.skills:
            member = item.model_dump(mode="json") in stored
            bound = (member and binding.get("state") == "active" and project.get("deleting") is False
                     and project.get("project_plugin_pending") is None)
            current = member and self._exact_head(scope, item) is not None
            target = CallerAccessTarget(kind="skill", id=item.registration.skill.package_id)
            rows.append({"slot": item.slot, "state": "current" if current else "not_current", "bound": bound,
                         "beichen": bound and current and access.allows("beichen", target, "use"),
                         "workbench": bound and current and access.allows("workbench", target, "use")})
        return {"state": "status", "skills": rows}

    def _removal_fingerprint(self, packet):
        return canonical_json_hash([_scope(packet), packet.mutation_ref,
                                   [item.model_dump(mode="json") for item in packet.skills]])

    def _admit_withdraw(self, packet):
        state = self.snapshot()
        if state is None:
            raise ValueError("Original project catalog unavailable")
        project, binding = self._project(state, _scope(packet), allow_pending=True)
        marker = state.get("mutations", {}).get(packet.mutation_ref)
        if (project is None or project.get("project_plugin_pending") != packet.mutation_ref
                or type(marker) is not dict or marker.get("project_id") != packet.project_id
                or marker.get("state") != "preparing"):
            raise ValueError("Original removal is not pending")
        stored = binding.get("archive_skills", [])
        if marker["operation"] == "project.plugin.skill.remove":
            request = marker["response"]["request"]
            if (request["plugin_id"] != packet.plugin_id or request["expected_revision"] != project["revision"]):
                raise ValueError("The original removal request changed")
            slot = request["slot"]
            stored = [item for item in stored if item["slot"] == slot]
        elif marker["operation"] not in {"project.plugin.release", "project.plugin.delete"}:
            raise ValueError("Original operation cannot withdraw project Skills")
        if stored != [item.model_dump(mode="json") for item in packet.skills]:
            raise ValueError("The exact original project Skill bindings changed")

    def _withdraw(self, packet, commit):
        key, fingerprint = _key("remove", packet.mutation_ref), self._removal_fingerprint(packet)
        if self._record(key) is not None:
            return self._receipt(key, "project_skill_remove", fingerprint)
        author = self.author
        with author._lock, closing(author._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            scope = _scope(packet)
            with commit():
                self._admit_withdraw(packet)
                result = {"state": "not_applied"}
                if all(self._exact_head(scope, item) is not None for item in packet.skills):
                    for item in packet.skills:
                        proof = item.registration
                        changed = db.execute("UPDATE heads SET revision=revision+1, withdrawn=1, updated_at=? "
                            "WHERE package_id=? AND registration_id=? AND revision=? AND withdrawn=0",
                            (utc_now().isoformat(), proof.skill.package_id, proof.registration_id, proof.registration_revision))
                        if changed.rowcount != 1:
                            raise RuntimeError("The project Skill changed before withdrawal")
                    result = {"state": "withdrawn", "slots": [item.slot for item in packet.skills]}
                db.execute("INSERT INTO operations VALUES(?,?,?,?)", (key, "project_skill_remove", fingerprint, json.dumps(result)))
                db.commit()
        if result["state"] == "withdrawn" and author.registry is not None:
            author.registry.reload()
        return result

    def dispatch(self, packet, fence):
        from contextlib import contextmanager

        @contextmanager
        def commit():
            with fence():
                if not 0 < packet.commit_deadline_unix_ms - time_ns() // 1_000_000 <= 4000:
                    raise RuntimeError("Native project Skill commit deadline expired")
                yield

        if packet.owner_person_id != self.native_owner:
            raise ValueError("Project Skill belongs to a different native owner")
        with self._lock:
            if isinstance(packet, _Stage):
                return self._stage(packet, fence)
            if isinstance(packet, _Register):
                return self._register(packet, commit)
            if isinstance(packet, _Receipt):
                return self._install_receipt(packet)
            if isinstance(packet, _Status):
                return self._status(packet)
            if isinstance(packet, _Withdraw):
                return self._withdraw(packet, commit)
            return self._receipt(_key("remove", packet.mutation_ref), "project_skill_remove", self._removal_fingerprint(packet))


class ProjectSkillDisclosure:
    def __init__(self, owner, fallback):
        self.owner, self.fallback = owner, fallback

    def __call__(self, *, capability_id, run_id, root_event):
        if bound_skill_package(capability_id):
            return capability_id in self.owner.allowed_beichen((capability_id,), root_event)
        return self.fallback is not None and self.fallback(capability_id=capability_id, run_id=run_id, root_event=root_event)

    def qualified_definitions(self, *, capability_ids, run_id, root_event):
        project = self.owner.allowed_beichen(capability_ids, root_event)
        ordinary = tuple(item for item in capability_ids if not bound_skill_package(item))
        if self.fallback is None or not ordinary:
            return project
        qualified = getattr(self.fallback, "qualified_definitions", None)
        if callable(qualified):
            return project | qualified(capability_ids=ordinary, run_id=run_id, root_event=root_event)
        return project | frozenset(item for item in ordinary if self.fallback(
            capability_id=item, run_id=run_id, root_event=root_event) is True)
