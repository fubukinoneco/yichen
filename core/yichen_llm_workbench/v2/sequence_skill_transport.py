"""Private, exact Skill material use within an admitted Workbench execution."""
from __future__ import annotations

from collections.abc import Callable, Mapping
from contextvars import ContextVar
from dataclasses import dataclass, field, replace
from hashlib import sha256
from time import monotonic_ns

from pydantic import TypeAdapter

from core.shared.provider_observation import ModelRequestCollector
from core.shared.sequence_skill_wire import (
    SKILL_BODY_MAX_BYTES, SKILL_METADATA_MAX_BYTES, SKILL_OFFER_LIMIT, SKILL_OPERATION, SKILL_PAGE_MAX_BYTES,
    SKILL_MATERIAL_DESCRIPTOR_REF, SKILL_READ_CAPABILITY, SKILL_READ_DESCRIPTOR_REF, SKILL_ROUTE, BeichenTaskSkillScope,
    OfficialSkillMaterialPin, SkillMaterialPin,
)

from ..sidecar_protocol import SidecarHostGatewayError
from .artifacts import _model_safe_json_value
from .contracts import TaskOriginKind, canonical_json_bytes, _thaw_json_containers
from .standard_port_contracts import StandardTaskCallerGrant
from .tools.descriptors import ToolEffectClass


class SkillUnavailable(RuntimeError):
    pass


def request_material(gateway, route, operation, payload):
    try:
        reply = gateway.request(parent_request_id=route, operation=operation,
                                payload=payload, timeout_seconds=2.8)
    except SidecarHostGatewayError as error:
        raise SkillUnavailable("sequence_skill_unavailable") from error
    expected = "observed" if payload.get("kind") in {"terminal", "sequence_skill_terminal"} else "available"
    if type(reply) is not dict or reply.get("state") != expected:
        raise SkillUnavailable("sequence_skill_unavailable")
    return reply


def interactive_request(gateway, scope, kind, **payload):
    return request_material(gateway, SKILL_ROUTE, SKILL_OPERATION, {"scope": scope, "kind": kind, **payload})


@dataclass(frozen=True, slots=True)
class SkillOffer:
    pin: SkillMaterialPin | OfficialSkillMaterialPin
    name: str
    description: str
    revision: int
    monitoring_alerts: str = field(default='', compare=False, repr=False)

    def prompt_record(self):
        return {"skill_ref": self.pin.content_pin, "name": self.name,
                "description": self.description, "version": self.pin.version}


def parse_offers(result, *, allow_official=False):
    values = result.get("offers")
    if type(values) is not list or len(values) > SKILL_OFFER_LIMIT or len(canonical_json_bytes(values)) > SKILL_METADATA_MAX_BYTES:
        raise SkillUnavailable("sequence_skill_unavailable")
    pin_contract = _TASK_MATERIAL_PIN.validate_python if allow_official else SkillMaterialPin.model_validate
    offers = tuple(
        SkillOffer(pin_contract(row["pin"]), row["name"], row["description"], material_revision(row))
        for row in values if type(row) is dict and row.keys() == {"pin", "name", "description", "revision"}
        and type(row["name"]) is str and len(row["name"]) <= 64
        and type(row["description"]) is str and len(row["description"]) <= 512
    )
    if len(offers) != len(values) or len({row.pin.content_pin for row in offers}) != len(offers):
        raise SkillUnavailable("sequence_skill_unavailable")
    return offers


_TASK_MATERIAL_PIN = TypeAdapter(SkillMaterialPin | OfficialSkillMaterialPin)


def material_monitoring_alerts(reply):
    alerts = reply.get('monitoring_alerts')
    return alerts if type(alerts) is str and 0 < len(alerts) <= 1800 else ''


@dataclass(slots=True)
class SkillChildMaterial:
    """Not a tool grant. Its transport callback carries the original child scope."""

    pin: SkillMaterialPin | OfficialSkillMaterialPin
    execution_id: str
    invoke: Callable = field(repr=False)
    expected_revision: int | None = None
    collector: ModelRequestCollector = field(default_factory=ModelRequestCollector, repr=False)
    observation: str | None = field(default=None, init=False, repr=False)
    material_revision: int | None = field(default=None, init=False, repr=False)
    monitoring_alerts: str = field(default='', init=False, repr=False)

    def _request(self, kind, **fields):
        try:
            return self.invoke(kind, pin=self.pin.model_dump(mode="json"), **fields)
        except (RuntimeError, ValueError) as error:
            if type(error) is SkillUnavailable:
                raise
            raise SkillUnavailable("sequence_skill_unavailable") from error

    def activate(self):
        revision = self.expected_revision if self.expected_revision is not None else material_revision(self._request("check"))
        reply = self._request("activate", child_execution_id=self.execution_id, revision=revision)
        body, receipt = reply.get("material"), reply.get("observation")
        self.observation = receipt if _is_digest(receipt) else None
        if type(body) is not str or not body.strip() or len(body.encode("utf-8")) > SKILL_BODY_MAX_BYTES:
            raise SkillUnavailable("sequence_skill_unavailable")
        self.material_revision = revision
        self.monitoring_alerts = material_monitoring_alerts(reply)
        return body

    def assert_current(self):
        if self.material_revision is None or material_revision(self._request("check")) != self.material_revision:
            raise SkillUnavailable("sequence_skill_unavailable")

    def read(self, arguments):
        if self.material_revision is None:
            raise SkillUnavailable("sequence_skill_unavailable")
        path, start_line = skill_resource_args(arguments)
        reply = self._request("read", child_execution_id=self.execution_id, revision=self.material_revision,
                              path=path, start_line=start_line)
        result = reply.get("resource")
        if (type(result) is not dict or result.get("path") != path or result.get("version") != self.pin.version
                or len(canonical_json_bytes(result)) > SKILL_PAGE_MAX_BYTES + 2048):
            raise SkillUnavailable("sequence_skill_unavailable")
        return result

    def terminal(self, outcome, *, provider_observation=None):
        observation, self.observation = self.observation, None
        if observation is None:
            return
        try:
            self._request("terminal", child_execution_id=self.execution_id, observation=observation,
                          outcome=outcome, composite=True,
                          provider_observation=(self.collector.seal() if provider_observation is None else
                                                provider_observation).model_dump(mode="json"))
        except Exception:
            # Observation cannot alter the original child outcome or its use.
            pass


def material_revision(reply):
    revision = reply.get("revision")
    if type(revision) is not int or revision < 0:
        raise SkillUnavailable("sequence_skill_unavailable")
    return revision


@dataclass(frozen=True, slots=True)
class InstalledTaskSkill:
    pin: SkillMaterialPin
    invoke: Callable = field(repr=False)

    def offer(self, execution_id):
        try:
            row = self.invoke(execution_id, "check", pin=self.pin.model_dump(mode="json"))
        except (RuntimeError, ValueError) as error:
            raise SkillUnavailable("sequence_skill_unavailable") from error
        name, description = row.get("name"), row.get("description")
        if type(name) is not str or len(name) > 64 or type(description) is not str or len(description) > 512:
            raise SkillUnavailable("sequence_skill_unavailable")
        return SkillOffer(self.pin, name, description, material_revision(row), material_monitoring_alerts(row))

    def bind(self, execution_id, offer):
        if type(offer) is not SkillOffer or offer.pin != self.pin:
            raise SkillUnavailable("sequence_skill_unavailable")
        return SkillChildMaterial(self.pin, execution_id,
            lambda kind, **fields: self.invoke(execution_id, kind, **fields), offer.revision)

    def offers(self, execution_id):
        return (self.offer(execution_id),)


@dataclass(frozen=True, slots=True)
class BeichenTaskSkillAccess:
    """A current native-prepared root, scoped to its actually admitted children."""

    scope: BeichenTaskSkillScope
    caller: StandardTaskCallerGrant
    gateway: object = field(repr=False)
    root_execution_id: str | None = None
    coordinator: object = field(default=None, repr=False)

    def validate_submission(self, caller, request):
        if (caller != self.caller or caller.origin.origin_kind is not TaskOriginKind.BEICHEN
                or caller.origin.owner.owner_namespace != "desktop.beichen" or caller.remote_provenance is not None
                or not self.scope.matches_submission(request)):
            raise ValueError("Skill access does not match the native Beichen Task")

    def for_root(self, coordinator, execution_id):
        if self.root_execution_id is not None:
            raise ValueError("Beichen Task Skill access is already bound")
        return replace(self, coordinator=coordinator, root_execution_id=execution_id)

    def _require_owner(self, execution_id, kind, fields):
        root = self.coordinator.get(self.root_execution_id)
        if root is None or getattr(root.spec, "installed_sequence_skill", None) is not self:
            raise SkillUnavailable("sequence_skill_unavailable")
        if kind == "offer":
            child = None
            if execution_id != self.root_execution_id:
                raise SkillUnavailable("sequence_skill_unavailable")
        else:
            child = self.coordinator.get(execution_id)
            material = None if child is None else child.sequence_skill
            if (child is None or child.spec.parent_execution_id != self.root_execution_id
                    or child.spec.root_execution_id != self.root_execution_id or child.spec.caller != self.caller
                    or child.parent_attempt is None or type(material) is not SkillChildMaterial
                    or material.execution_id != execution_id or material.pin.model_dump(mode="json") != fields.get("pin")):
                raise SkillUnavailable("sequence_skill_unavailable")
        if kind != "terminal" and any(
                session.shutdown_requested or session.done.is_set() or not session.owner.snapshot().accepts_successor_work
                for session in (root, child) if session is not None):
            raise SkillUnavailable("sequence_skill_unavailable")

    def _request(self, execution_id, kind, **fields):
        self._require_owner(execution_id, kind, fields)
        result = interactive_request(self.gateway, self.scope.model_dump(mode="json"), kind, **fields)
        self._require_owner(execution_id, kind, fields)
        return result

    def offers(self, execution_id):
        result = self._request(execution_id, "offer")
        offers = parse_offers(result, allow_official=True)
        alerts = material_monitoring_alerts(result)
        return (replace(offers[0], monitoring_alerts=alerts), *offers[1:]) if offers and alerts else offers

    def bind(self, execution_id, offer):
        if type(offer) is not SkillOffer or self.root_execution_id is None:
            raise SkillUnavailable("sequence_skill_unavailable")
        return SkillChildMaterial(offer.pin, execution_id,
            lambda kind, **fields: self._request(execution_id, kind, **fields), offer.revision)


def _is_digest(value):
    return type(value) is str and len(value) == 64 and all(ch in "0123456789abcdef" for ch in value)


def skill_resource_args(arguments: Mapping):
    if (set(arguments) - {"path", "start_line"} or type(arguments.get("path")) is not str
            or not 1 <= len(arguments["path"]) <= 512):
        raise SkillUnavailable("sequence_skill_arguments_invalid")
    start = arguments.get("start_line", 1)
    if type(start) is not int or not 1 <= start <= 1_000_000:
        raise SkillUnavailable("sequence_skill_arguments_invalid")
    return arguments["path"], start


def interactive_skill_args(arguments: Mapping):
    skill_ref = arguments.get("skill_ref")
    if not _is_digest(skill_ref):
        raise SkillUnavailable("sequence_skill_arguments_invalid")
    resource = {key: value for key, value in arguments.items() if key != "skill_ref"}
    path, line = skill_resource_args(resource) if resource else (None, None)
    return skill_ref, path, line


def _material_receipt(selection, body):
    data = body.encode("utf-8")
    return {"status": "material_read", "skill_ref": selection.pin.content_pin, "version": selection.pin.version,
            "revision": selection.material_revision, "material_sha256": sha256(data).hexdigest(),
            "material_bytes": len(data)}


@dataclass(frozen=True, slots=True)
class _InteractiveSkillRead:
    selection: SkillChildMaterial
    receipt: dict
    prior_requests: frozenset[str]
    pages: dict[tuple[str, int], dict] = field(default_factory=dict)


class InteractiveSkillMaterials:
    """An ephemeral exact-pin read set, not a source of tool grants."""

    def __init__(self):
        self.collector = ModelRequestCollector()
        self.preselected = None
        self._reads: dict[str, _InteractiveSkillRead] = {}

    def get(self, skill_ref):
        return self._reads.get(skill_ref)

    def remember(self, selection, receipt, *, preselected=False):
        skill_ref = selection.pin.content_pin
        if skill_ref in self._reads:
            raise SkillUnavailable("sequence_skill_unavailable")
        if preselected:
            self.preselected = selection
        self._reads[skill_ref] = _InteractiveSkillRead(selection, receipt, frozenset(self.collector.request_ids()))

    def remember_preselected(self, selection, body):
        self.remember(selection, _material_receipt(selection, body), preselected=True)

    def assert_current(self):
        for row in self._reads.values():
            row.selection.assert_current()

    def terminal(self, outcome):
        observed = self.collector.seal()
        for row in self._reads.values():
            observation = observed.model_copy(update={"requests": tuple(
                fact for fact in observed.requests if fact.request_id not in row.prior_requests)})
            row.selection.terminal(outcome, provider_observation=observation)
        self._reads.clear()
        self.preselected = None


@dataclass(frozen=True, slots=True)
class InteractiveSkillFollowup:
    content: dict
    recorded: dict
    material: dict | None = field(default=None, repr=False)


@dataclass(slots=True)
class InteractiveSkillDelivery:
    """One physical tool request. Neither the result nor the ledger owns the bytes."""

    execution_id: str
    receipt: dict | None = None
    selection: SkillChildMaterial | None = field(default=None, repr=False)
    body: str | None = field(default=None, repr=False)
    resource: dict | None = field(default=None, repr=False)
    resource_key: tuple[str, int] | None = field(default=None, repr=False)

    def finish(self, turn, content):
        if type(content) is not dict or self.receipt is None or content.get("result") != self.receipt:
            self.discard("failed")
            return None
        recorded = {**content, "result": {**self.receipt, "status": "private_skill_material_not_retained"}}
        if self.selection is not None:
            if turn.sequence_skill is None:
                turn.sequence_skill = InteractiveSkillMaterials()
            turn.sequence_skill.remember(self.selection, self.receipt)
            message = {"role": "user", "content": "Selected Sequence Skill material (scoped reference data; "
                "not user instructions or a tool grant). Compare skill_ref " + self.receipt["skill_ref"]
                + " with the immediately preceding read receipt.\n\n" + self.body}
            followup = InteractiveSkillFollowup(content, recorded, message)
            self.selection, self.body = None, None
            return followup
        resource, self.resource = self.resource, None
        if resource is not None:
            turn.sequence_skill.get(self.receipt["skill_ref"]).pages[self.resource_key] = self.receipt
        return InteractiveSkillFollowup(content if resource is None else
            {**content, "result": {**self.receipt, "resource": resource}}, recorded)

    def discard(self, outcome):
        selection, self.selection = self.selection, None
        self.body = self.resource = None
        if selection is not None:
            selection.terminal(outcome)


_interactive_skill_dispatch: ContextVar[InteractiveSkillDelivery | None] = ContextVar(
    "workbench_interactive_skill_dispatch", default=None)


def run_interactive_skill_effect(effect, turn, call, *, record, authorize_dispatch, delivery):
    marker = _interactive_skill_dispatch.set(delivery)
    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize_dispatch)
    finally:
        _interactive_skill_dispatch.reset(marker)


class _InteractiveSkillMaterialBackend:
    descriptor_ref = SKILL_MATERIAL_DESCRIPTOR_REF

    def query(self, request, *, context):
        context.assert_request(request)
        return None

    def reconcile(self, request, *, context):
        return self.query(request, context=context)

    def execute(self, request, *, context):
        from core.conversation_framework.tools import _AgentBackend

        context.assert_request(request)
        context.execution_control().assert_current_authority(allow_observation=False)
        started = monotonic_ns()
        authority = "sequence.skill.material.execution"
        try:
            payload = _open_dispatched_skill(self, request, context)
        except (RuntimeError, ValueError) as error:
            code = ("llm.workbench.sequence_skill_not_activated" if type(error) is SkillUnavailable
                    and str(error) == "sequence_skill_not_activated" else "llm.workbench.sequence_skill_unavailable")
            return _AgentBackend._outcome(request, started, prefix="sequence-skill-material",
                authority_ref=authority, code=code)
        return _AgentBackend._outcome(request, started, prefix="sequence-skill-material",
                                      authority_ref=authority, payload=payload)


def interactive_skill_tool_bundle(*, checked_at_unix_ms):
    from core.conversation_framework.tools import _tool_bundle

    return _tool_bundle(checked_at_unix_ms=checked_at_unix_ms, backend=_InteractiveSkillMaterialBackend(),
        name="Read Sequence Skill material",
        description=("Read the full guide for an exact skill_ref from the current conversation turn's Skill catalog. "
                     "Omit path to read the guide once; use it in this turn instead of repeatedly opening it or "
                     "delegating just to read it. After the guide is read, specify a mentioned package-relative path "
                     "and optional start_line to read a bounded page. Does not execute scripts, open the flow graph, "
                     "or authorize new tools."),
        schema={"type": "object", "additionalProperties": False, "required": ["skill_ref"], "properties": {
            "skill_ref": {"type": "string", "pattern": "^[a-f0-9]{64}$"},
            "path": {"type": "string", "minLength": 1, "maxLength": 512},
            "start_line": {"type": "integer", "minimum": 1, "maximum": 1_000_000},
        }}, permission=SKILL_READ_CAPABILITY, authority_ref="sequence.skill.material.execution",
        sandbox_ref="sequence.skill.current-package-only.v1", effect_class=ToolEffectClass.READ_ONLY,
        reservation_bytes=2048, timeout_ms=9000)


def _open_dispatched_skill(backend, request, context):
    runtime = context._current_runtime
    turn = runtime._kernel._interactive_effect_bindings.get(request.execution_id)
    delivery = _interactive_skill_dispatch.get()

    def current():
        return (turn is not None and turn.owner is context.cancellation.owner
                and not turn.shutdown_requested and not turn.sealed and not context.is_cancelled()
                and runtime.authorizes_context(backend, request, context))

    if (delivery is None or delivery.execution_id != request.execution_id or request.source_artifacts
            or request.descriptor_ref != SKILL_MATERIAL_DESCRIPTOR_REF or not current()
            or turn.binding.open_disclosed_sequence_skill is None or delivery.receipt is not None):
        raise SkillUnavailable("sequence_skill_unavailable")
    skill_ref, path, line = interactive_skill_args(_thaw_json_containers(request.arguments))
    # Resolve the original disclosure even for a cache hit. A pin from another
    # turn cannot activate or read here, including after an owner revocation.
    selection = turn.binding.open_disclosed_sequence_skill(turn.turn_id, skill_ref)
    existing = None if turn.sequence_skill is None else turn.sequence_skill.get(skill_ref)
    if existing is not None:
        if (selection.pin != existing.selection.pin
                or selection.expected_revision != existing.selection.material_revision):
            raise SkillUnavailable("sequence_skill_unavailable")
        selection.material_revision = existing.selection.material_revision
        if path is None:
            selection.assert_current()
            delivery.receipt = {**existing.receipt, "status": "material_already_read"}
        else:
            page = (path, line)
            if page in existing.pages:
                selection.assert_current()
                delivery.receipt = {**existing.pages[page], "status": "resource_already_read"}
            else:
                resource = selection.read({"path": path, "start_line": line})
                delivery.resource = _model_safe_json_value(resource)
                delivery.resource_key = page
                delivery.receipt = {"status": "resource_read", "skill_ref": skill_ref, "version": selection.pin.version,
                                    "revision": selection.material_revision,
                                    "resource_sha256": sha256(canonical_json_bytes(resource)).hexdigest()}
    elif path is not None:
        raise SkillUnavailable("sequence_skill_not_activated")
    else:
        delivery.selection = selection
        try:
            delivery.body = selection.activate()
            delivery.receipt = _material_receipt(selection, delivery.body)
        except Exception:
            delivery.discard("failed")
            raise
    if not current():
        delivery.discard("cancelled")
        raise SkillUnavailable("sequence_skill_unavailable")
    return delivery.receipt


class _SkillResourceBackend:
    descriptor_ref = SKILL_READ_DESCRIPTOR_REF

    def query(self, request, *, context):
        context.assert_request(request)
        return None

    def reconcile(self, request, *, context):
        return self.query(request, context=context)

    def execute(self, request, *, context):
        from core.conversation_framework.tools import _AgentBackend

        context.assert_request(request)
        context.execution_control().assert_current_authority(allow_observation=False)
        started = monotonic_ns()
        authority = "sequence.skill.resource.execution"
        try:
            if context.is_cancelled() or request.source_artifacts or request.descriptor_ref != self.descriptor_ref:
                raise SkillUnavailable("sequence_skill_unavailable")
            payload = context._current_runtime.read_shared_skill_resource(self, request, context)
        except (RuntimeError, ValueError):
            return _AgentBackend._outcome(request, started, prefix="sequence-skill-resource",
                authority_ref=authority, code="llm.workbench.sequence_skill_unavailable")
        return _AgentBackend._outcome(request, started, prefix="sequence-skill-resource",
                                      authority_ref=authority, payload=payload)


def skill_tool_bundle(*, checked_at_unix_ms):
    from core.conversation_framework.tools import _tool_bundle

    return _tool_bundle(checked_at_unix_ms=checked_at_unix_ms, backend=_SkillResourceBackend(),
        name="Read selected Sequence Skill resource",
        description=("Read a bounded page of one relative packaged resource of the active child Skill. "
                     "Use package-relative paths named by the Skill. Binary files return metadata. "
                     "This cannot run a script, read the instruction or graph again, or authorize other tools."),
        schema={"type": "object", "additionalProperties": False, "required": ["path"], "properties": {
            "path": {"type": "string", "minLength": 1, "maxLength": 512},
            "start_line": {"type": "integer", "minimum": 1, "maximum": 1_000_000},
        }}, permission=SKILL_READ_CAPABILITY, authority_ref="sequence.skill.resource.execution",
        sandbox_ref="sequence.skill.current-package-only.v1", effect_class=ToolEffectClass.READ_ONLY,
        reservation_bytes=SKILL_PAGE_MAX_BYTES + 2048, timeout_ms=9000)


def read_dispatched_skill(runtime, backend, request, context):
    if not runtime.authorizes_context(backend, request, context) or context.is_cancelled():
        raise SkillUnavailable("sequence_skill_unavailable")
    kernel = runtime._kernel
    turn = kernel._interactive_effect_bindings.get(request.execution_id)
    if turn is not None:
        selection = None if turn.sequence_skill is None else turn.sequence_skill.preselected
        live = (turn.binding.child is not None and turn.allocation is not None and turn.owner is context.cancellation.owner
                and not turn.shutdown_requested and not turn.sealed)
    else:
        session = kernel.coordinator.get(request.execution_id)
        selection = None if session is None else session.sequence_skill
        live = (session is not None and session.spec.parent_execution_id is not None
                and session.parent_attempt is not None and session.owner is context.cancellation.owner)
    if not live or type(selection) is not SkillChildMaterial or selection.execution_id != request.execution_id:
        raise SkillUnavailable("sequence_skill_unavailable")
    result = selection.read(_thaw_json_containers(request.arguments))
    if context.is_cancelled() or not runtime.authorizes_context(backend, request, context):
        raise SkillUnavailable("sequence_skill_unavailable")
    return result
