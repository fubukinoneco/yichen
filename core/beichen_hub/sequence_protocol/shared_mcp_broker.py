"""Supervised Workbench MCP ingress into the original Sequence owner."""
from __future__ import annotations

import json
from dataclasses import dataclass, field
from hashlib import sha256
from secrets import token_hex
from threading import Event, Lock, Thread
from time import monotonic
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, JsonValue

from core.shared.sequence_mcp_wire import MCP_GATE_OPERATION, MCP_GATE_ROUTE, _interactive_recovery_digest, task_mcp_receipt
from core.shared.sequence_tool_groups import (
    BEICHEN_BROWSER_GROUP, BROWSER_PACKAGE_ID, BROWSER_PACKAGE_SHA256, BROWSER_PACKAGE_VERSION, DATA_CHART_PACKAGE_ID,
    ENGINEERING_PACKAGE_ID, WORKBENCH_BROWSER_GROUP, WORKBENCH_ENGINEERING_GROUP,
)
from core.shared.workbench_control_wire import (
    WORKBENCH_CONVERSATION_RESOURCE, WORKBENCH_CONTROL_GROUP, WORKBENCH_CONTROL_GUIDE_ID, WORKBENCH_SCHEDULE_GROUP,
)

from ..contracts import canonical_json_hash
from .dispatcher import ProtocolNodeDispatchStatus
from .external_contract import ExternalSequenceScope
from .managed_mcp_client import McpSessionBlocked
from .managed_mcp_owner import ManagedMcpExecution, mcp_operation_id
from .shared_mcp_authority import SharedMcpTargets, _AcceptedTarget


_Id = Annotated[str, Field(pattern=r"^[a-f0-9]{32}$")]
_Sha = Annotated[str, Field(pattern=r"^[a-f0-9]{64}$")]
_Package = Annotated[str, Field(max_length=128, pattern=r"^user\.tools\.[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$")]
_MAX_ARGUMENT_BYTES = 64 * 1024
_MAX_REPLY_BYTES = 256 * 1024
_MAX_RETAINED = 32
_RETAIN_SECONDS = 300


class _Wire(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


class _TaskScope(_Wire):
    owner_person_id: str = Field(min_length=1, max_length=192)
    subject_id: str = Field(min_length=1, max_length=192)
    workspace_id: str = Field(min_length=1, max_length=192)
    identity_epoch: str = Field(min_length=1, max_length=192)
    workbench_worker: str = Field(min_length=1, max_length=192)
    module_id: str = Field(min_length=1, max_length=128)
    module_scope_ref: str = Field(min_length=1, max_length=192)


class _Offer(_Wire):
    scope: ExternalSequenceScope | _TaskScope
    package_id: _Package | None


class _PluginDependency(_Wire):
    """Native authenticated pin observation, never a conversation or Task loan."""

    owner_person_id: str = Field(min_length=1, max_length=192)
    subject_id: str = Field(min_length=1, max_length=192)
    workspace_id: str = Field(min_length=1, max_length=192)
    identity_epoch: str = Field(min_length=1, max_length=192)
    workbench_worker_generation: int = Field(ge=1)
    package_id: _Package
    version: str = Field(min_length=1, max_length=128)
    resource_sha256: _Sha


class _PluginResourceDependency(_Wire):
    owner_person_id: str = Field(min_length=1, max_length=192)
    subject_id: str = Field(min_length=1, max_length=192)
    workspace_id: str = Field(min_length=1, max_length=192)
    identity_epoch: str = Field(min_length=1, max_length=192)
    workbench_worker_generation: int = Field(ge=1)
    kind: Literal['tool_group', 'skill']
    ref_id: Annotated[str, Field(pattern=r'^[a-z][a-z0-9_.-]{0,127}$')]
    version: Annotated[str, Field(pattern=r'^[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}$')] | None


class _ToolGroupCheck(_Wire):
    owner_person_id: str = Field(min_length=1, max_length=192)
    subject_id: str = Field(min_length=1, max_length=192)
    workspace_id: str = Field(min_length=1, max_length=192)
    identity_epoch: str = Field(min_length=1, max_length=192)
    workbench_worker_generation: int = Field(ge=1)
    scope: str | None = Field(max_length=512)
    package_id: Literal['browser.service', 'workbench.engineering']
    package_sha256: _Sha | Literal['']
    execution_id: str | None = Field(min_length=1, max_length=192)
    attempt_ref: str | None = Field(min_length=1, max_length=192)
    expected_revision: int | None = Field(ge=0, le=2**53 - 1)


class _WorkbenchControlCheck(_Wire):
    scope: ExternalSequenceScope
    resource: Literal["schedule", "guide", "conversation"]


class _GroupFact(_Wire):
    phase: Literal['start', 'terminal']
    package_id: Literal['browser.service', 'workbench.engineering', 'workbench.tools.schedule',
                        'yichen.workbench.use_guide', 'beichen.tools.workbench_control']
    version_sha256: _Sha
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    execution_harness: Literal['beichen', 'workbench']
    browser_lane: Literal['beichen_desktop', 'beichen_sidebar'] | None = None
    outcome: Literal['succeeded', 'failed', 'cancelled', 'denied', 'unknown'] | None = None
    elapsed_ms: int | None = Field(default=None, ge=0, le=(1 << 63) - 1)
    artifact_refs: list[str] = Field(default_factory=list, max_length=16)


class _GroupObservation(_Wire):
    owner_person_id: str = Field(min_length=1, max_length=192)
    observation: _GroupFact


class _Lookup(_Wire):
    scope: ExternalSequenceScope | _TaskScope
    dispatch_id: _Id
    lease_id: _Sha
    binding_sha256: _Sha
    resource_sha256: _Sha
    controller_request_sha256: _Sha
    arguments_sha256: _Sha
    source: Literal["interactive", "task"]


class _Submit(_Lookup):
    package_id: _Package
    arguments: dict[str, JsonValue]
    task_measurement: dict[str, JsonValue] | None = None


class _Recovery(_Wire):
    scope: ExternalSequenceScope
    dispatch_id: _Id
    controller_request_sha256: _Sha


@dataclass(slots=True)
class _Pending:
    request: _Submit = field(repr=False)
    target: _AcceptedTarget = field(repr=False)
    cancelled: Event = field(default_factory=Event)
    response: dict | None = None
    completed: float | None = None
    worker: Thread | None = field(default=None, repr=False)

    def is_cancelled(self) -> bool:
        return self.cancelled.is_set()


class SharedMcpBroker:
    def __init__(self, application, gateway, *, native_owner_person: str | None = None) -> None:
        from ..sidecar_protocol import SidecarHostGateway

        if type(gateway) is not SidecarHostGateway:
            raise TypeError("Shared MCP requires the supervised native pipe")
        self._owner = application.managed_mcp_owner
        self._native_owner_person = native_owner_person
        self._targets = SharedMcpTargets(application.tool_package_author, self._owner, application.runtime_state,
                                        access=getattr(application, 'sequence_resources_access', None))
        self._access = getattr(application, 'sequence_resources_access', None)
        self._application = application
        self._monitor = getattr(self._owner, 'monitoring', None)
        self._gateway = gateway
        self._lock = Lock()
        self._pending: dict[str, _Pending] = {}
        self._group_observations: dict[str, tuple[str, str, float]] = {}
        self._closed = False

    def handle(self, action, payload) -> dict:
        try:
            if action == "mcp_offer":
                if type(payload) is dict and 'tool_group_observation' in payload:
                    if payload.keys() != {'tool_group_observation'}:
                        return {'state': 'rejected'}
                    return self._observe_tool_group(_GroupObservation.model_validate(payload['tool_group_observation']))
                if type(payload) is dict and 'tool_group' in payload:
                    if payload.keys() != {'tool_group'}:
                        return {'state': 'rejected'}
                    return self._tool_group_check(_ToolGroupCheck.model_validate(payload['tool_group']))
                if type(payload) is dict and "plugin_dependency" in payload:
                    if payload.keys() != {"plugin_dependency"}:
                        return {"state": "rejected"}
                    return self._plugin_dependency(_PluginDependency.model_validate(payload["plugin_dependency"]))
                if type(payload) is dict and payload.keys() == {'plugin_resource_dependency'}:
                    return self._plugin_resource_dependency(_PluginResourceDependency.model_validate(payload['plugin_resource_dependency']))
                if type(payload) is dict and payload.keys() == {"workbench_control"}:
                    return self._workbench_control(_WorkbenchControlCheck.model_validate(payload["workbench_control"]))
                request = _Offer.model_validate(payload)
                with self._lock:
                    if self._closed:
                        return {"state": "unavailable"}
                if request.package_id is None:
                    if isinstance(request.scope, _TaskScope):
                        return {"state": "rejected"}
                    revision = self._access.visibility_revision() if self._access is not None else None
                    offers = []
                    for offer in self._targets.offers():
                        candidate = {"state": "available", "offers": [*offers, offer]}
                        if len(json.dumps(candidate, ensure_ascii=False).encode("utf-8")) <= _MAX_ARGUMENT_BYTES:
                            offers.append(offer)
                    response = {"state": "available", "offers": offers}
                    alerts = self._alerts(offers)
                    if alerts and len(json.dumps({**response, "monitoring_alerts": alerts}, ensure_ascii=False).encode("utf-8")) <= _MAX_ARGUMENT_BYTES:
                        response["monitoring_alerts"] = alerts
                    if revision is not None and revision != self._access.visibility_revision():
                        return {"state": "unavailable"}
                    return response
                entry = self._targets.resolve(request.package_id, surface="discovery")
                if entry is None:
                    return {"state": "unavailable"}
                offer = entry.offer()
                if isinstance(request.scope, _TaskScope):
                    alerts = self._alerts([offer])
                    if alerts:
                        return {"state": "available", "offer": offer, "monitoring_alerts": alerts}
                return {"state": "available", "offer": offer}
            if action == "mcp_submit":
                return self._submit(_Submit.model_validate(payload))
            if action in {"mcp_read", "mcp_cancel", "mcp_ack"}:
                return self._lookup(action, _Lookup.model_validate(payload))
            if action == "mcp_recover":
                request = _Recovery.model_validate(payload)
                key = _interactive_recovery_digest(request.scope.model_dump(mode="json"),
                                                   request.dispatch_id, request.controller_request_sha256)
                outcome = self._owner._read_delegated_outcome(self._interactive_operation(key), settlement_sha256=key)
                return {"state": "outcome_unknown"} if outcome is None else {
                    "state": outcome.status.value, "receipt_sha256": outcome.result_hash,
                }
        except Exception:
            return {"state": "rejected"}
        return {"state": "rejected"}

    def _plugin_dependency(self, request: _PluginDependency) -> dict:
        with self._lock:
            if self._closed or self._access is None or request.owner_person_id != self._native_owner_person:
                return {"state": "unavailable"}
        revision = self._access.visibility_revision()
        target = self._targets.resolve(request.package_id, surface="use", expected_sha256=request.resource_sha256)
        if (target is None or target.package_version != request.version
                or self._access.visibility_revision() != revision):
            return {"state": "unavailable"}
        return {"state": "current", "availability_revision": revision}

    def _plugin_resource_dependency(self, request: _PluginResourceDependency) -> dict:
        from .caller_access import CallerAccessTarget
        from .external_contract import CHART_DESIGN_ID, MEDIA_PLAN_ID
        from .shared_skill_materials import SharedSkillMaterials

        with self._lock:
            if self._closed or self._access is None or request.owner_person_id != self._native_owner_person:
                return {'state': 'unavailable'}
        app, ref_id = self._application, request.ref_id
        target = CallerAccessTarget(kind=request.kind, id=ref_id)
        revision = self._access.visibility_revision()
        if not self._access.allows('workbench', target, 'use'):
            return {'state': 'unavailable'}
        if request.kind == 'skill':
            if ref_id.startswith('user.tools.'):
                pin = SharedSkillMaterials(app).dependency_pin(ref_id)
                if pin is None:
                    return {'state': 'unavailable'}
                version, content_pin = pin.version, pin.content_pin
            elif ref_id in {CHART_DESIGN_ID, MEDIA_PLAN_ID}:
                pin = self._fixed_export_dependency(ref_id)
                if pin is None:
                    return {'state': 'unavailable'}
                version, content_pin = pin.version, pin.definition_hash
            elif ref_id == WORKBENCH_CONTROL_GUIDE_ID:
                from .guidance_reader import StandardGuidanceReader

                if not self._access.allows('workbench', CallerAccessTarget(kind='ability', id=ref_id), 'use'):
                    return {'state': 'unavailable'}
                read = StandardGuidanceReader().read(ref_id)
                current = app.sequence_protocols.pin(app.sequence_protocols.get(ref_id))
                version, content_pin = current.version, current.definition_hash
                if (version, content_pin) != (read['version'], read['definition_hash']):
                    return {'state': 'unavailable'}
            else:
                return {'state': 'unavailable'}
        elif ref_id == WORKBENCH_BROWSER_GROUP:
            version, content_pin = str(BROWSER_PACKAGE_VERSION), BROWSER_PACKAGE_SHA256
        elif ref_id == DATA_CHART_PACKAGE_ID:
            pin = self._fixed_export_dependency(CHART_DESIGN_ID)
            if pin is None:
                return {'state': 'unavailable'}
            version, content_pin = pin.version, pin.definition_hash
        elif ref_id in {WORKBENCH_ENGINEERING_GROUP, WORKBENCH_SCHEDULE_GROUP}:
            # Workbench owns the installed descriptor versions of these groups.
            # This side of the read reports only live Sequence availability.
            version, content_pin = None, None
        else:
            return {'state': 'unavailable'}
        if self._closed or self._access.visibility_revision() != revision:
            return {'state': 'unavailable'}
        if version is not None and request.version not in {None, version}:
            return {'state': 'version_mismatch'}
        return {'state': 'current', 'availability_revision': revision, 'version': version, 'content_pin': content_pin}

    def _fixed_export_dependency(self, ref_id):
        from .caller_access import CallerAccessTarget
        from .external_contract import CHART_DESIGN_ID
        from .external_owner import read_fixed_release_pin

        def allowed(identifier, surface):
            targets = [('skill', identifier), ('ability', identifier)]
            if identifier == CHART_DESIGN_ID:
                targets.append(('tool_group', DATA_CHART_PACKAGE_ID))
            return all(self._access.allows('workbench', CallerAccessTarget(kind=kind, id=target), surface)
                       for kind, target in targets)

        app = self._application
        return read_fixed_release_pin(app.sequence_runtime, app.data_chart_service, allowed, ref_id, 'use')

    def _workbench_control(self, request: _WorkbenchControlCheck) -> dict:
        from .caller_access import CallerAccessTarget
        from .guidance_reader import StandardGuidanceReader
        from .monitoring_owner import owned_monitoring_resource, protocol_monitoring_resource

        if self._closed or self._access is None or request.scope.owner_person_id != self._native_owner_person:
            return {"state": "unavailable"}
        guide = request.resource == "guide"
        conversation = request.resource == WORKBENCH_CONVERSATION_RESOURCE
        group = WORKBENCH_CONTROL_GROUP if conversation else WORKBENCH_SCHEDULE_GROUP
        target = (CallerAccessTarget(kind="skill", id=WORKBENCH_CONTROL_GUIDE_ID) if guide
                  else CallerAccessTarget(kind="tool_group", id=group))
        if not guide:
            check_revision = (self._access.workbench_conversation_use_revision if conversation
                              else self._access.workbench_schedule_use_revision)
            revision = check_revision()
            if revision is None:
                return {"state": "unavailable"}
        else:
            check_revision = self._access.visibility_revision
            found = self._access.inspect(target)
            if found.flags is None or not found.flags.workbench or not self._access.allows("workbench", target, "use"):
                return {"state": "unavailable"}
            revision = found.revision
        response = {"state": "current", "revision": revision}
        if guide:
            if not self._access.allows("workbench", CallerAccessTarget(kind="ability", id=WORKBENCH_CONTROL_GUIDE_ID), "use"):
                return {"state": "unavailable"}
            read = StandardGuidanceReader().read(WORKBENCH_CONTROL_GUIDE_ID)
            response.update(content=read['content'], definition_hash=read['definition_hash'])
        if self._monitor is not None:
            try:
                from .monitoring_control import project_dynamic_monitoring

                resource = (protocol_monitoring_resource(WORKBENCH_CONTROL_GUIDE_ID) if guide else
                            owned_monitoring_resource('tool_group', group))
                alerts = project_dynamic_monitoring(self._monitor, ((resource, ''),), harness='workbench')
                if alerts:
                    response['monitoring_alerts'] = alerts
            except Exception:
                pass
        return response if not self._closed and check_revision() == revision else {"state": "unavailable"}

    def _tool_group_check(self, request: _ToolGroupCheck) -> dict:
        from .caller_access import CallerAccessTarget

        with self._lock:
            if self._closed or self._access is None or request.owner_person_id != self._native_owner_person:
                return {'state': 'unavailable'}
        proof = (request.execution_id, request.attempt_ref, request.expected_revision)
        if ((request.package_id, request.package_sha256) == (BROWSER_PACKAGE_ID, BROWSER_PACKAGE_SHA256)
                and (all(item is None for item in proof) or all(item is not None for item in proof))):
            group_id = WORKBENCH_BROWSER_GROUP
        elif (request.package_id == ENGINEERING_PACKAGE_ID and request.package_sha256 == ''
                and request.scope is not None and all(item is None for item in proof)):
            group_id = WORKBENCH_ENGINEERING_GROUP
        else:
            return {'state': 'rejected'}
        surface = 'discovery' if request.expected_revision is None else 'use'
        target = CallerAccessTarget(kind='tool_group', id=group_id)
        before = self._access.visibility_revision()
        if ((request.expected_revision is not None and request.expected_revision != before)
                or not self._access.allows('workbench', target, surface)):
            return {'state': 'unavailable'}
        result = {'state': 'current', 'availability_revision': before}
        if surface == 'discovery' and self._monitor is not None:
            try:
                from .monitoring_control import project_dynamic_monitoring
                from .monitoring_owner import owned_monitoring_resource

                alert = project_dynamic_monitoring(self._monitor,
                    ((owned_monitoring_resource('tool_group', group_id), ''),), harness='workbench')
                if alert:
                    result['monitoring_alerts'] = alert
            except Exception:
                pass
        return result if self._access.visibility_revision() == before else {'state': 'unavailable'}

    def _observe_tool_group(self, received: _GroupObservation) -> dict:
        from .monitoring import AttemptFact, Token
        from pydantic import TypeAdapter
        from .monitoring_owner import owned_monitoring_resource, protocol_monitoring_resource

        if self._monitor is None or received.owner_person_id != self._native_owner_person:
            return {'state': 'unavailable'}
        fact = received.observation
        if fact.package_id == BROWSER_PACKAGE_ID and fact.version_sha256 == BROWSER_PACKAGE_SHA256:
            if fact.execution_harness == 'beichen':
                if fact.browser_lane is None or fact.execution_id != 'beichen-browser':
                    return {'state': 'rejected'}
                group = BEICHEN_BROWSER_GROUP if fact.browser_lane == 'beichen_desktop' else WORKBENCH_BROWSER_GROUP
            elif fact.browser_lane is None:
                group = WORKBENCH_BROWSER_GROUP
            else:
                return {'state': 'rejected'}
        elif (fact.package_id in {ENGINEERING_PACKAGE_ID, WORKBENCH_SCHEDULE_GROUP, WORKBENCH_CONTROL_GUIDE_ID,
                                  WORKBENCH_CONTROL_GROUP}
                and fact.execution_harness == 'workbench'
                and fact.browser_lane is None and fact.execution_id.startswith('interactive-')):
            group = WORKBENCH_ENGINEERING_GROUP if fact.package_id == ENGINEERING_PACKAGE_ID else fact.package_id
        else:
            return {'state': 'rejected'}
        digest = canonical_json_hash([received.owner_person_id, group, fact.execution_harness,
                                      fact.execution_id, fact.attempt_ref])
        if group == WORKBENCH_CONTROL_GUIDE_ID:
            resource = protocol_monitoring_resource(group)
            identity = 'inv_' + digest[:32]  # Registry protocol resources use the original opaque shape.
        else:
            resource = owned_monitoring_resource('tool_group', group)
            identity = 'native-tool:' + digest
        with self._lock:
            if self._closed:
                return {'state': 'unavailable'}
            now = monotonic()
            expired = [key for key, (_, _, due) in self._group_observations.items() if due <= now]
            for key in expired:
                del self._group_observations[key]
            if expired:
                self._monitor._mark_gap()
            previous = self._group_observations.get(identity)
            if fact.phase == 'start':
                if previous is not None:
                    return {'state': 'observed'} if previous[:2] == (group, fact.version_sha256) else {'state': 'rejected'}
                if fact.outcome is not None or fact.elapsed_ms is not None or fact.artifact_refs:
                    return {'state': 'rejected'}
                if len(self._group_observations) >= 256:
                    self._monitor._mark_gap()
                    return {'state': 'unavailable'}
                self._group_observations[identity] = (group, fact.version_sha256, now + 900)
                self._monitor.observe_resource_admission(resource=resource,
                    version_sha256=fact.version_sha256, invocation_id=identity,
                    execution_harness=fact.execution_harness,
                    origin_harness=('beichen' if fact.execution_harness == 'beichen' else
                                    'workbench' if fact.execution_id.startswith('interactive-') else None))
            else:
                if previous is None or previous[:2] != (group, fact.version_sha256) or fact.outcome is None:
                    self._monitor._mark_gap()
                    return {'state': 'unavailable'}
                del self._group_observations[identity]
                validate_ref = TypeAdapter(Token).validate_python
                refs = []
                for value in fact.artifact_refs:
                    try:
                        refs.append(validate_ref(value, strict=True))
                    except ValueError:
                        self._monitor._mark_gap()
                self._monitor.observe_resource_terminal(identity, outcome=fact.outcome,
                    attempts=(AttemptFact(attempt_id=identity, outcome=fact.outcome, elapsed_ms=fact.elapsed_ms),),
                    artifact_refs=tuple(dict.fromkeys(refs)))
        return {'state': 'observed'}

    def _alerts(self, offers):
        if self._monitor is None or not offers:
            return ''
        try:
            from .monitoring_control import project_dynamic_monitoring
            from .monitoring_owner import owned_monitoring_resource

            resources = tuple((owned_monitoring_resource('mcp', item['package_id']), '') for item in offers[:8])
            alerts = project_dynamic_monitoring(self._monitor, resources, harness='workbench')
            if alerts and any((current := self._targets.resolve(item['package_id'], surface='discovery')) is None
                              or current.resource_sha256 != item['resource_sha256'] for item in offers[:8]):
                return ''
            return alerts
        except Exception:
            return ''  # A broken monitor does not make any live target available or unavailable.

    def _prune(self) -> None:
        cutoff = monotonic() - _RETAIN_SECONDS
        for key, item in tuple(self._pending.items()):
            if item.completed is not None and item.completed < cutoff:
                del self._pending[key]

    @staticmethod
    def _interactive_operation(key: str) -> str:
        return mcp_operation_id("workbench.shared-mcp.interactive.v1", key)

    @classmethod
    def _identity(cls, request: _Lookup) -> tuple[str, str]:
        if request.source == "interactive" and isinstance(request.scope, ExternalSequenceScope):
            key = _interactive_recovery_digest(request.scope.model_dump(mode="json"),
                                               request.dispatch_id, request.controller_request_sha256)
            return cls._interactive_operation(key), key
        key = canonical_json_hash(request.model_dump(mode="json", include=set(_Lookup.model_fields)))
        return mcp_operation_id("workbench.shared-mcp.v1", request.source,
            request.scope.owner_person_id, request.scope.subject_id, request.scope.workbench_worker,
            request.controller_request_sha256, request.resource_sha256), key

    def _submit(self, request: _Submit) -> dict:
        arg_bytes = json.dumps(request.arguments, ensure_ascii=False, allow_nan=False, sort_keys=True,
                               separators=(",", ":")).encode("utf-8")
        if (len(arg_bytes) > _MAX_ARGUMENT_BYTES
                or (request.source == "interactive" and sha256(arg_bytes).hexdigest() != request.arguments_sha256)
                or (request.source == "task") != isinstance(request.scope, _TaskScope)
                or (request.source == "task") != (request.task_measurement is not None)):
            return {"state": "rejected"}
        with self._lock:
            self._prune()
            previous = self._pending.get(request.dispatch_id)
            if previous is not None:
                return self._view(previous) if previous.request == request else {"state": "rejected"}
            if self._closed or len(self._pending) >= _MAX_RETAINED or any(
                item.worker is not None and item.worker.is_alive() for item in self._pending.values()
            ):
                return {"state": "busy"}
        target = self._targets.resolve(request.package_id, surface="use", expected_sha256=request.resource_sha256)
        if target is None:
            return {"state": "rejected"}
        operation, key = self._identity(request)
        if (self._owner._operation_directory(operation) / "admission.json").exists():
            return {"state": "outcome_unknown"}
        item = _Pending(request, target)
        item.worker = Thread(target=self._run, args=(item, operation, key), name="sequence-shared-mcp", daemon=True)
        with self._lock:
            if self._closed or request.dispatch_id in self._pending or len(self._pending) >= _MAX_RETAINED or any(
                row.worker is not None and row.worker.is_alive() for row in self._pending.values()
            ):
                return {"state": "busy"}
            self._pending[request.dispatch_id] = item
            try:
                item.worker.start()
            except RuntimeError:
                del self._pending[request.dispatch_id]
                return {"state": "unavailable"}
        return {"state": "accepted"}

    def _lookup(self, action: str, request: _Lookup) -> dict:
        with self._lock:
            self._prune()
            item = self._pending.get(request.dispatch_id)
            if item is None:
                if action != "mcp_read" or request.source != "interactive":
                    return {"state": "absent"}
            else:
                if any(getattr(item.request, field) != getattr(request, field) for field in _Lookup.model_fields):
                    return {"state": "rejected"}
                if action == "mcp_cancel":
                    item.cancelled.set()
                if action == "mcp_ack":
                    if item.completed is None:
                        return {"state": "running"}
                    # ACK only releases the delivery lease. The receipt stays durable.
                    del self._pending[request.dispatch_id]
                    return {"state": "acknowledged"}
                return self._view(item)
        operation, key = self._identity(request)
        outcome = self._owner._read_delegated_outcome(operation, settlement_sha256=key)
        if outcome is None or outcome.receipt.get("delivery_sha256") != self._delivery_digest(request):
            return {"state": "outcome_unknown"}
        return self._project(outcome)

    @staticmethod
    def _delivery_digest(request: _Lookup) -> str:
        return canonical_json_hash(request.model_dump(mode="json", include=set(_Lookup.model_fields)))

    @staticmethod
    def _view(item: _Pending) -> dict:
        return item.response if item.response is not None else {"state": "running"}

    def _checkpoint(self, item: _Pending, phase: str) -> None:
        request = item.request
        if item.cancelled.is_set() or self._targets.resolve(
            request.package_id, surface="use", expected_sha256=request.resource_sha256,
        ) != item.target:
            raise McpSessionBlocked("mcp_shared_target_revoked")
        challenge = token_hex(16)
        challenge_body = request.model_dump(mode="json", exclude={"arguments", "package_id"})
        challenge_body.pop("task_measurement", None)
        challenge_body.update(phase=phase, challenge_id=challenge)
        try:
            reply = self._gateway.request(parent_request_id=MCP_GATE_ROUTE, operation=MCP_GATE_OPERATION,
                                          payload=challenge_body, timeout_seconds=2.6)
        except Exception:
            raise McpSessionBlocked("mcp_workbench_authority_unavailable") from None
        if reply != {"state": "admitted", "challenge_id": challenge, "binding_sha256": request.binding_sha256}:
            raise McpSessionBlocked("mcp_workbench_authority_denied")
        if item.cancelled.is_set() or self._targets.resolve(
            request.package_id, surface="use", expected_sha256=request.resource_sha256,
        ) != item.target:
            raise McpSessionBlocked("mcp_shared_target_revoked")

    def _run(self, item: _Pending, operation: str, settlement_sha256: str) -> None:
        request = item.request
        target = item.target.target

        def connect() -> None:
            self._checkpoint(item, "pre_connect")

        def initial() -> None:
            if item.cancelled.is_set():
                raise McpSessionBlocked("mcp_cancelled_at_safe_boundary")
            # Keep this passive. The pinned server verifies its own runtime
            # before loading any registered code, after the real launch fence.
            self._owner.server_runtime.validate_connection_profile(target.connection)

        try:
            outcome = self._owner._run_operation(target, request.arguments, operation_id=operation,
                parent_operation_id=request.controller_request_sha256, initial=initial, connect=connect,
                call=lambda: self._checkpoint(item, "business_call"), cancelled=item.cancelled.is_set,
                owned_registration=(item.target.package_id, item.target.version_sha256, item.target.registration_revision),
                lineage={"origin_harness": "workbench", "caller_surface": request.source,
                         "package_id": item.target.package_id, "package_version": item.target.package_version,
                         "resource_sha256": item.target.resource_sha256,
                         "controller_request_sha256": request.controller_request_sha256,
                         "settlement_sha256": settlement_sha256, "delivery_sha256": self._delivery_digest(request)})
            response = self._project(outcome)
            if request.task_measurement is not None:
                response = self._task_projection(request.task_measurement, outcome, response)
        except Exception:
            response = {"state": "outcome_unknown"}
        with self._lock:
            item.response = response
            item.completed = monotonic()

    @staticmethod
    def _project(outcome: ManagedMcpExecution) -> dict:
        if outcome.status == ProtocolNodeDispatchStatus.UNCERTAIN or outcome.result_ref is None:
            return {"state": "outcome_unknown"}
        mcp = outcome.receipt.get("mcp_receipt", {})
        transport = mcp.get("transport", {})
        result = {"state": outcome.status.value, "call_started": mcp.get("call_started") is True,
                  "connection_opened": transport.get("opened") is True, "receipt_ref": outcome.result_ref,
                  "receipt_sha256": outcome.result_hash, "output": outcome.output,
                  "duration_seconds": mcp.get("duration_seconds")}
        if len(json.dumps(result, ensure_ascii=False, allow_nan=False).encode("utf-8")) > _MAX_REPLY_BYTES:
            return {"state": "outcome_unknown"}
        return result

    @staticmethod
    def _task_projection(tool: dict, outcome: ManagedMcpExecution, projection: dict) -> dict:
        from time import time_ns

        if set(tool) != {"attempt_ref", "generation"}:
            return {"state": "outcome_unknown"}
        if projection["state"] == "outcome_unknown":
            return projection
        receipt = outcome.result_ref
        executed = projection["call_started"] is True or projection["connection_opened"] is True
        success = projection["state"] == "completed"
        elapsed = outcome.receipt.get("mcp_receipt", {}).get("duration_seconds")
        if type(elapsed) not in {int, float} or not 0 <= elapsed <= 190:
            return {"state": "outcome_unknown"}
        result = task_mcp_receipt(attempt_ref=tool['attempt_ref'], generation=tool['generation'],
            receipt_ref=receipt, receipt_sha256=outcome.result_hash, measured_at_unix_ms=time_ns() // 1_000_000,
            elapsed_ms=int(elapsed * 1000), succeeded=success, executed=executed, output=outcome.output)
        return {"state": "task_completed", "result": result}

    def close(self) -> None:
        with self._lock:
            self._closed = True
            items = tuple(self._pending.values())
            if self._group_observations and self._monitor is not None:
                self._monitor._mark_gap()
            self._group_observations.clear()
        for item in items:
            item.cancelled.set()
        for item in items:
            if item.worker is not None:
                item.worker.join(timeout=3)
