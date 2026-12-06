"""Private native port for passive project navigation on the original Sequence author."""
from __future__ import annotations

from contextlib import closing, contextmanager
import json
from time import time_ns
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, TypeAdapter

from core.shared.project_navigation_wire import (
    Digest, ProjectPluginAbsence, ProjectPluginNoEffect, ProjectPluginRegistration, ProjectPluginWithdrawal,
)
from core.shared.sequence_skill_wire import SkillMaterialPin
from ..capabilities.tool_package_author import REVISION_CONFLICT
from ..capabilities.tool_package_contracts import ToolBindingKind
from ..capabilities.tool_package_storage import load_tool_candidate
from ..contracts import canonical_json_hash
from ..errors import HubRuntimeError
from .project_plugin_navigation import prepare_project_plugin_navigation
from .standard_skill_package import read_owned_standard_skill


OPERATION = "host.beichen.sequence.project_navigation"
PREFIX = "private-project-navigation-"
_Ref = Annotated[str, Field(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9_.:@+\-]{0,191}$")]


class _Packet(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)
    plugin_id: str = Field(pattern=r"^[0-9a-f]{32}$")
    owner_person_id: _Ref
    workspace_id: _Ref
    identity_epoch: _Ref
    worker_generation: int = Field(ge=1)

    @property
    def package(self):
        return "user.tools.imported_agent_skill.s_yichen_project_" + self.plugin_id


class _Current(_Packet):
    action: Literal["current"]
    registration: ProjectPluginRegistration


class _Archive(_Packet):
    action: Literal["archive_material"]
    registration: ProjectPluginRegistration


class _Mutation(_Packet):
    operation_id: Digest
    previous: ProjectPluginRegistration | None


class _Register(_Mutation):
    action: Literal["register"]
    summary: str = Field(min_length=1, max_length=1024)
    navigation: str = Field(min_length=1, max_length=16*1024, repr=False)
    commit_deadline_unix_ms: int = Field(gt=0)


class _Withdraw(_Mutation):
    action: Literal["withdraw"]
    previous: ProjectPluginRegistration
    commit_deadline_unix_ms: int = Field(gt=0)


class _Receipt(_Mutation):
    action: Literal["receipt"]


PACKET = TypeAdapter(Annotated[_Current | _Archive | _Register | _Withdraw | _Receipt, Field(discriminator="action")])


def _op(identity):
    return "project-navigation:" + identity


def _source(packet):
    return packet.model_dump(mode="json", include={"owner_person_id", "workspace_id", "plugin_id", "previous"})


def _registration(row, identity):
    return ProjectPluginRegistration(skill=SkillMaterialPin(package_id=row["package_id"], version=row["version"],
        content_pin=row["binding_hash"]), registration_id=row["registration_id"],
        registration_revision=row["revision"], operation_id=identity)


class ProjectNavigationOwner:
    def __init__(self, author, resources):
        self.author, self.resources = author, resources

    def _record(self, identity):
        rows = self.author._read("SELECT action, fingerprint, result_json FROM operations WHERE operation_id=?",
                                 (_op(identity),))
        return None if not rows else (*rows[0][:2], json.loads(rows[0][2]))

    def _outcome(self, packet, record, fingerprint):
        if record is None:
            return {"state": "unknown"}
        action, original, result = record
        if result["project_navigation_source"] != _source(packet) or fingerprint is not None and original != fingerprint:
            raise ValueError("Not the original native project operation")
        if action == "register":
            return {"state": "registered", "registration": _registration(result, packet.operation_id).model_dump(mode="json")}
        if action == "unregister":
            proof = ProjectPluginWithdrawal(registration=packet.previous, withdrawn_revision=result["revision"],
                                            operation_id=packet.operation_id)
            return {"state": "withdrawn", "withdrawal": proof.model_dump(mode="json")}
        if action == "project_original_absent":
            proof = ProjectPluginAbsence(registration=packet.previous, observed_revision=result["observed_revision"],
                                         operation_id=packet.operation_id)
            if proof.observed_revision <= proof.registration.registration_revision:
                raise ValueError("Unverified original registration absence")
            return {"state": "original_absent", "absence": proof.model_dump(mode="json")}
        if action != "project_not_applied":
            raise ValueError("Unexpected native project receipt")
        proof = ProjectPluginNoEffect(operation_id=packet.operation_id, previous=packet.previous)
        return {"state": "not_applied", "no_effect": proof.model_dump(mode="json")}

    def _matches(self, packet, proof):
        head = self.author._head(packet.package)
        if proof is None:
            return head is None
        record = self._record(proof.operation_id)
        if (proof.skill.package_id != packet.package or record is None or record[0] != "register"
                or _registration(record[2], proof.operation_id) != proof
                or any(record[2]["project_navigation_source"][k] != getattr(packet, k)
                       for k in ("owner_person_id", "workspace_id", "plugin_id"))):
            raise ValueError("Not the original project's registration")
        return (head is not None and not head[3] and head[0] == record[2]["candidate_id"]
                and (head[1], head[2], head[5]) == (proof.skill.version, proof.registration_revision, proof.registration_id))

    def _decline(self, packet, fingerprint, fence):
        # Publish no-effect to the SAME unique operation key as either possible effect.
        with closing(self.author._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            action, body = "project_not_applied", {"project_navigation_source": _source(packet)}
            if isinstance(packet, _Withdraw):
                proof = packet.previous
                row = db.execute("""SELECT heads.revision FROM versions JOIN heads USING(package_id)
                    WHERE versions.package_id=? AND versions.version=? AND versions.registration_id=?
                    AND versions.revision=? AND versions.operation_id=? AND heads.revision>versions.revision
                    AND (heads.withdrawn=1 OR heads.registration_id!=versions.registration_id)""",
                    (packet.package, proof.skill.version, proof.registration_id, proof.registration_revision,
                     _op(proof.operation_id))).fetchone()
                if row is not None:
                    action, body["observed_revision"] = "project_original_absent", row[0]
            with fence():
                db.execute("INSERT OR IGNORE INTO operations VALUES(?,?,?,?)", (_op(packet.operation_id),
                    action, fingerprint, json.dumps(body)))
                db.commit()
        return self._outcome(packet, self._record(packet.operation_id), fingerprint)

    def dispatch(self, packet, fence):
        source_scope = fence

        @contextmanager
        def fence():
            with source_scope():
                if isinstance(packet, (_Register, _Withdraw)):
                    remaining = packet.commit_deadline_unix_ms - time_ns() // 1_000_000
                    if not 0 < remaining <= 4000:
                        raise RuntimeError("Native project commit deadline expired")
                yield

        with fence():
            pass
        if isinstance(packet, _Archive):
            proof = packet.registration
            if not self._matches(packet, proof):
                raise ValueError("Project Skill changed")
            head = self.author.read_current_owned_head(packet.package, ToolBindingKind.SKILL)
            if (head is None or head.registration_id != proof.registration_id
                    or self.author.binding_hash(head.definition, head.manifest) != proof.skill.content_pin):
                raise ValueError("Project Skill changed")
            original = read_owned_standard_skill(head.definition, head.materials)
            if original is None or [item.path for item in original.manifest] != ["SKILL.md"]:
                raise ValueError("Not a passive navigation-only original")
            leaf = original.resource("SKILL.md").decode("utf-8")
            _, sep, navigation = leaf[4:].partition("\n---\n\n")
            if not leaf.startswith("---\n") or not sep or not navigation.strip():
                raise ValueError("Invalid navigation material")
            with fence():
                if not self._matches(packet, proof):
                    raise ValueError("Project Skill changed")
                return {"summary":original.metadata["description"],"navigation":navigation.rstrip("\n")}
        if isinstance(packet, _Current):
            if not self._matches(packet, packet.registration):
                return {"state": "not_current", "reason": "skill_replaced_or_withdrawn"}
            head = self.author.read_current_owned_head(packet.package, ToolBindingKind.SKILL)
            if (head is None or head.registration_id != packet.registration.registration_id or
                    self.author.binding_hash(head.definition, head.manifest) != packet.registration.skill.content_pin):
                return {"state": "not_current", "reason": "skill_not_loaded"}
            # Management proves the registered material, not a particular
            # harness's permission to start a child or touch a project file.
            with fence():
                if not self._matches(packet, packet.registration):
                    return {"state": "not_current", "reason": "skill_replaced_or_withdrawn"}
                return {"state": "current", "revision": packet.registration.registration_revision}
        fingerprint = None if isinstance(packet, _Receipt) else canonical_json_hash(
            packet.model_dump(mode="json", exclude={"identity_epoch", "worker_generation", "commit_deadline_unix_ms"}))
        record = self._record(packet.operation_id)
        if isinstance(packet, _Receipt) or record is not None:
            return self._outcome(packet, record, fingerprint)
        if not self._matches(packet, packet.previous):
            return self._decline(packet, fingerprint, fence)
        try:
            if isinstance(packet, _Withdraw):
                result = self.author._commit_withdrawal(packet.package, packet.previous.registration_revision,
                    _op(packet.operation_id), fingerprint, project_source=_source(packet), commit_scope=fence)
                action = "unregister"
            else:
                try:
                    definition, materials = prepare_project_plugin_navigation(packet.plugin_id,
                        summary=packet.summary, navigation=packet.navigation)
                except ValueError:
                    # The exact delivered draft was rejected before even staging a candidate.
                    return self._decline(packet, fingerprint, fence)
                _, candidate = self.author.store.save_tool_candidate(definition, materials=materials,
                                                                     required_paths=list(materials))
                definition, manifest, files = load_tool_candidate(self.author.store, candidate.name)
                registry = self.author.registry
                if registry is None:
                    raise RuntimeError("Original Sequence registry unavailable")
                generation = registry.generation
                for item in registry.directory_inventory():
                    if ((item.capability_id == packet.package and packet.previous is None)
                            or (item.llm_name == definition.llm_name and item.capability_id != packet.package)):
                        return self._decline(packet, fingerprint, fence)
                resolution = self.author.binding_resolver.resolve(definition=definition, manifest=manifest,
                                                                  materials=files, context=None)
                if not manifest.content_complete or not resolution.execution_admissible or resolution.effect_profile is None:
                    raise RuntimeError("Original passive Skill owner unavailable")
                accepted = self.author.derive_definition(definition, manifest, resolution.effect_profile)
                result = self.author._commit_registration(candidate.name, definition, manifest, accepted,
                    packet.previous.registration_revision if packet.previous else None, _op(packet.operation_id),
                    fingerprint, catalog_generation=generation, project_source=_source(packet), commit_scope=fence)
                action = "register"
        except HubRuntimeError as error:
            if error.code != REVISION_CONFLICT:
                raise
            return self._decline(packet, fingerprint, fence)
        return self._outcome(packet, (action, fingerprint, result), fingerprint)
