"""Only the original accepted Skill owner supplies Workbench child material."""
from __future__ import annotations

from dataclasses import dataclass
import json
from threading import RLock
from time import monotonic
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, model_validator

from core.shared.note_skill_contract import NOTE_SKILL_ID
from core.shared.project_bound_skill_wire import bound_skill_package
from core.shared.provider_observation import ModelRequestCollection
from core.shared.sequence_skill_wire import (
    SKILL_BODY_MAX_BYTES, SKILL_METADATA_MAX_BYTES, SKILL_OFFER_LIMIT, SKILL_PAGE_MAX_BYTES,
    BeichenTaskSkillScope, OfficialSkillMaterialPin, SkillMaterialPin,
)

from ..capabilities.tool_package_contracts import ToolBindingKind
from ..contracts import canonical_json_hash
from .external_contract import ExternalSequenceScope
from .skill_resources import read_standard_resource
from .standard_skill_package import read_owned_standard_skill, uses_standard_skill_namespace


_Ref = Annotated[str, Field(min_length=1, max_length=192, pattern=r"^[A-Za-z0-9_.:@-]+$")]
_Child = Annotated[str, Field(pattern=r"^(?:interactive|child)-[a-f0-9]{32}$")]
_Observation = Annotated[str, Field(pattern=r"^[a-f0-9]{64}$")]


class _Wire(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid", frozen=True)


class _TaskScope(_Wire):
    owner_person_id: _Ref
    subject_id: _Ref
    workspace_id: _Ref
    identity_epoch: _Ref
    workbench_worker: _Ref
    module_id: _Ref
    module_scope_ref: _Ref


class _Offer(_Wire):
    scope: ExternalSequenceScope | BeichenTaskSkillScope


class _Check(_Wire):
    scope: ExternalSequenceScope | _TaskScope | BeichenTaskSkillScope
    pin: SkillMaterialPin | OfficialSkillMaterialPin

    @model_validator(mode="after")
    def matching_material(self):
        if isinstance(self.pin, OfficialSkillMaterialPin):
            required = ExternalSequenceScope if self.pin.package_id == NOTE_SKILL_ID else BeichenTaskSkillScope
            if not isinstance(self.scope, required):
                raise ValueError("Official material requires its original native scope")
        return self


class _Activation(_Check):
    child_execution_id: _Child
    revision: int = Field(ge=0)


class _Read(_Activation):
    path: str = Field(min_length=1, max_length=512)
    start_line: int = Field(ge=1, le=1_000_000)


class _Terminal(_Check):
    child_execution_id: _Child
    observation: _Observation
    outcome: Literal["succeeded", "failed", "cancelled", "unknown"]
    composite: bool
    provider_observation: ModelRequestCollection | None


@dataclass(frozen=True, slots=True)
class _Observed:
    identity: str
    started: float
    expires: float


@dataclass(frozen=True, slots=True)
class _ResolvedMaterial:
    source: object
    pin: SkillMaterialPin | OfficialSkillMaterialPin
    revision: int
    name: str
    description: str
    owner_revision: int | None

    def read(self):
        if isinstance(self.pin, OfficialSkillMaterialPin):
            return self.source
        return read_owned_standard_skill(self.source.definition, self.source.materials)


class SharedSkillMaterials:
    def __init__(self, application) -> None:
        self._app = application
        self._author = application.tool_package_author
        self._access = application.sequence_resources_access
        self._monitor = application.managed_skill_owner.runtime.monitoring
        self._observed: dict[str, _Observed] = {}
        self._lock = RLock()
        self._closed = False

    def close(self):
        with self._lock:
            self._closed = True
            if self._observed and self._monitor is not None:
                self._monitor._mark_gap()
            self._observed.clear()

    def _head(self, package_id, surface, *, expected=None, scope=None, project_state=None):
        if not uses_standard_skill_namespace(package_id):
            return None
        if bound_skill_package(package_id):
            project_skills = getattr(self._app, "project_bound_skills", None)
            if project_skills is None or not isinstance(scope, ExternalSequenceScope):
                return None  # No full-project Skill through generic Tasks or dependency lookup.
            head = project_skills.workbench_head(package_id, scope, state=project_state)
        else:
            head = self._author.read_current_owned_head(package_id, ToolBindingKind.SKILL)
        if head is None or not head.manifest.content_complete or head.manifest.missing_materials:
            return None
        pin = SkillMaterialPin(package_id=package_id, version=head.definition.version,
            content_pin=self._author.binding_hash(head.definition, head.manifest))
        if expected is not None and pin != expected:
            return None
        # Both surfaces use the same accepted original scope. Neither offers
        # nor version pins expand the child's ordinary Workbench tool grants.
        revision = self._access.workbench_skill_read_revision(package_id, surface, head)
        if revision is None:
            return None
        return head, pin, revision

    def current(self, package_id, *, surface):
        return self._head(package_id, surface) is not None

    def dependency_pin(self, package_id):
        resolved = self._head(package_id, 'use')
        return None if resolved is None else resolved[1]

    def _official(self, surface, *, package_id=None):
        if getattr(self._app, "sequence_protocols", None) is None:
            return (), None
        from .resource_frontend import NativeSequenceResources

        return NativeSequenceResources(self._app)._workbench_official_skill_materials(surface, package_id=package_id)

    def _offers(self, cancelled, *, scope):
        registry = self._author.registry
        if registry is None:
            return {"state": "unavailable"}
        revision = self._access.visibility_revision()
        generation = registry.generation
        conversation = isinstance(scope, ExternalSequenceScope)
        official, official_current = self._official("discovery", package_id=NOTE_SKILL_ID if conversation else None)
        project_owner = getattr(self._app, "project_bound_skills", None) if conversation else None
        project_state = project_owner.snapshot() if project_owner is not None else None

        def offered():
            inventory = sorted(registry.directory_inventory(), key=lambda item: item.capability_id)
            if project_state is not None:
                # Prioritize exact bindings of the active project. Bound descriptions
                # do not crowd the other local Skills out of the metadata budget.
                for item in inventory:
                    if cancelled.is_set():
                        return
                    if not bound_skill_package(item.capability_id):
                        continue
                    resolved = self._head(item.capability_id, "discovery", scope=scope, project_state=project_state)
                    if resolved is not None:
                        head, pin, access_revision = resolved
                        desc = head.definition.description.encode("utf-8")[:128].decode("utf-8", errors="ignore")
                        yield pin, head.definition.display_name, desc, access_revision
            for pin, name, description, access_revision, _ in official:
                if (pin.package_id == NOTE_SKILL_ID) == conversation:
                    yield pin, name, description, access_revision
            for item in inventory:
                if cancelled.is_set():
                    return
                resolved = self._head(item.capability_id, "discovery")
                if resolved is not None:
                    head, pin, access_revision = resolved
                    yield pin, head.definition.display_name, head.definition.description, access_revision

        offers = []
        for pin, name, description, access_revision in offered():
            offer = {"pin": pin.model_dump(mode="json"), "name": name[:64],
                     "description": description[:512], "revision": access_revision}
            if len(json.dumps([*offers, offer], ensure_ascii=False).encode("utf-8")) > SKILL_METADATA_MAX_BYTES:
                break
            offers.append(offer)
            if len(offers) == SKILL_OFFER_LIMIT:
                break
        alerts = self._alerts(tuple((row['pin']['package_id'], row['name']) for row in offers))
        if (cancelled.is_set() or self._access.visibility_revision() != revision or registry.generation != generation
                or project_state is not None and project_owner.snapshot() != project_state
                or official_current is not None and not official_current()):
            return {"state": "unavailable"}
        return {"state": "available", "offers": offers, **({'monitoring_alerts': alerts} if alerts else {})}

    def _material_source(self, request):
        if isinstance(request.pin, OfficialSkillMaterialPin):
            matches, _ = self._official("use", package_id=request.pin.package_id)
            for pin, name, description, revision, material in matches:
                if pin == request.pin:
                    return _ResolvedMaterial(material, pin, revision, name, description, None)
            return None
        resolved = self._head(request.pin.package_id, "use", expected=request.pin, scope=request.scope)
        if resolved is None:
            return None
        head, pin, revision = resolved
        return _ResolvedMaterial(head, pin, revision, head.definition.display_name,
                                 head.definition.description, head.revision)

    @staticmethod
    def _monitoring_resource(identifier):
        from .monitoring_owner import owned_monitoring_resource, protocol_monitoring_resource

        if uses_standard_skill_namespace(identifier):
            return owned_monitoring_resource('skill', identifier)
        return protocol_monitoring_resource(identifier)

    def _alerts(self, skills):
        if self._monitor is None or not skills:
            return ''
        try:
            from .monitoring_control import project_dynamic_monitoring
            return project_dynamic_monitoring(self._monitor,
                tuple((self._monitoring_resource(identifier), name) for identifier, name in skills[:8]),
                harness='workbench')
        except Exception:
            return ''  # Optional observations never change access to the original material.

    @staticmethod
    def _execution_key(request):
        task = isinstance(request.scope, (_TaskScope, BeichenTaskSkillScope))
        if request.child_execution_id.startswith("child-") != task:
            raise ValueError("Material invocation belongs to another harness")
        return canonical_json_hash(["sequence.workbench.skill.child.v1", request.scope.model_dump(mode="json"),
            request.child_execution_id, request.pin.model_dump(mode="json")])

    def _admit_observation(self, request, source):
        if self._monitor is None:
            return None

        token = self._execution_key(request)
        with self._lock:
            now = monotonic()
            expired = tuple(ref for ref, row in self._observed.items() if row.expires <= now)
            for ref in expired:
                del self._observed[ref]
            if expired:
                self._monitor._mark_gap()
            if self._closed or token in self._observed or len(self._observed) >= 128:
                self._monitor._mark_gap()
                return None
            identity = "skill-workbench:" + token
            self._observed[token] = _Observed(identity, now, now + 3600)
            self._monitor.observe_resource_admission(
                resource=self._monitoring_resource(source.pin.package_id),
                version_sha256=source.pin.content_pin, invocation_id=identity,
                execution_harness="workbench",
                origin_harness="beichen" if isinstance(request.scope, BeichenTaskSkillScope) else "workbench",
                version_revision=source.owner_revision)
        return token

    def _terminal(self, request):
        token = self._execution_key(request)
        if token != request.observation:
            return {"state": "unavailable"}
        with self._lock:
            observed = self._observed.pop(token, None)
        if observed is None or self._monitor is None:
            return {"state": "unavailable"}
        from .provider_monitoring import project_provider_collection

        collection = request.provider_observation
        if collection is None or not collection.complete:
            self._monitor._mark_gap()
        attempts = () if collection is None else (project_provider_collection(
            collection, invocation_id=observed.identity, outcome=request.outcome,
            elapsed_ms=int((monotonic() - observed.started) * 1000)),)
        self._monitor.observe_resource_terminal(observed.identity, outcome=request.outcome, attempts=attempts,
            attribution="composite" if request.composite else "exclusive",
            request_coverage="complete" if collection and collection.complete and not request.composite else "partial")
        return {"state": "observed"}

    def handle(self, action, payload, cancelled):
        try:
            if self._closed or cancelled.is_set():
                return {"state": "unavailable"}
            if action == "skill_offer":
                request = _Offer.model_validate(payload)
                return self._offers(cancelled, scope=request.scope)
            if action == "skill_terminal":
                # No material bytes are returned or new work admitted. A live
                # owner can settle its original observation after withdrawal.
                # JSON mode preserves the strict immutable tuple wire shape.
                return self._terminal(_Terminal.model_validate_json(json.dumps(payload, allow_nan=False)))
            contract = {"skill_check": _Check, "skill_activate": _Activation, "skill_read": _Read}.get(action)
            if contract is None:
                return {"state": "rejected"}
            request = contract.model_validate(payload)
            source = self._material_source(request)
            if source is None:
                return {"state": "unavailable"}
            pin, revision = source.pin, source.revision
            if isinstance(request, _Activation):
                if request.revision != revision:
                    return {"state": "unavailable"}
                self._execution_key(request)
                skill = source.read()
                if skill is None or len(skill.body.encode("utf-8")) > SKILL_BODY_MAX_BYTES:
                    return {"state": "unavailable"}
                result = ({"material": skill.body} if action == "skill_activate" else
                    {"resource": read_standard_resource(skill, path=request.path, start_line=request.start_line,
                                                       version=pin.version, budget_bytes=SKILL_PAGE_MAX_BYTES)})
            else:
                result = {"revision": revision, "name": source.name[:64],
                          "description": source.description[:512]}
            if action == 'skill_activate' or (action == 'skill_check' and isinstance(request.scope, _TaskScope)):
                alerts = self._alerts(((pin.package_id, source.name),))
                if alerts:
                    result['monitoring_alerts'] = alerts
            latest = self._material_source(request)
            if cancelled.is_set() or self._closed or latest != source:
                return {"state": "unavailable"}
            if action == "skill_activate":
                result["observation"] = self._admit_observation(request, source)
            return {"state": "available", **result}
        except (OSError, RuntimeError, ValueError, ValidationError):
            return {"state": "unavailable"}
