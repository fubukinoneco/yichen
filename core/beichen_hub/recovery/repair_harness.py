"""Isolated assembly of the ordinary AgentRunner and its durable effect owners."""
from __future__ import annotations

import hashlib
import json
import threading
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any
from uuid import uuid4

from core.llm_core.runtime import LLMCoreRuntime

from ..agent import AgentConfigStore, AgentRunner
from ..capabilities import CapabilitiesConfig, CapabilityExecutor, CapabilityRegistry
from ..capabilities.backup_repair import (
    BackupRepairCapabilityProvider, REPAIR_NAVIGATION_IDS, RepairCapabilityPolicy,
    RepairHostBridge, REPAIR_CAPABILITY_ACTIONS, REPAIR_OWNER_OPERATION,
)
from ..capabilities.builtins import FoundationCapabilityProvider
from ..confirmation_policy import SameActorConfirmationPolicy
from ..runtime_config import HubConfigStore
from ..connectors.native import NativeInteractionConnector
from ..contracts import (
    ContextFragment, HubResponseKind, HubRunStatus, InboundEvent, RunDirectiveKind,
    TraceCategory, TraceRecord, canonical_json_hash, utc_now,
)
from ..errors import HubRuntimeError
from ..information_control import (
    GovernanceProjection, IdentityProjection, LegacyInboundEventAdapter,
    ModelProjectionDescription, ModelRole, ProjectionEvidence, ProjectionStatus,
    build_final_inbound, build_model_visible_information,
)
from ..lifecycle_budget import RunBudgetController
from ..llm_gateway import LLMCoreGateway
from ..processor import RunContext
from ..prompting import CompositeContextProvider, JsonPersonaStateStore, PromptManager
from ..responsibility import ResponsibilityConfigStore
from ..runtime_evidence import RuntimeEvidenceService
from ..state_store.config import RuntimeStateConfig
from ..state_store.service import RuntimeStateService
from ..xingshi_graph.config import XingshiConfig
from ..xingshi_graph.recorder import XingshiRecorder


class _RepairNavigationProvider:
    provider_id = "repair.navigation"

    def __init__(self, foundation: FoundationCapabilityProvider) -> None:
        self._foundation = foundation

    def load(self):
        return tuple(item for item in self._foundation.load()
                     if item.definition.capability_id in REPAIR_NAVIGATION_IDS)


class _IncidentEvidenceContext:
    provider_id = "repair.incident_evidence"

    def __init__(self, evidence: RuntimeEvidenceService) -> None:
        self._evidence = evidence

    def query(self, query):
        # Only this incident Run's bounded receipts, never the normal journal.
        records = self._evidence.trace_repository.latest_for_run(query.run_id, limit=48)
        selected = [record for record in records if record.name in {
            "repair.turn.completed", "repair.turn.uncertain", "repair.catalog.snapshot",
        } or record.category == TraceCategory.TOOL_RESULT][:8]
        return [ContextFragment(
            fragment_id=record.trace_record_id, provider_id=self.provider_id,
            category="repair_execution_data", priority=10, relevance=1.0,
            content=json.dumps({"name": record.name, "data": record.payload,
                                "data_not_authority": True}, ensure_ascii=False, sort_keys=True),
            provenance=f"repair-runtime-trace:{record.trace_record_id}",
        ) for record in reversed(selected)]


class RepairHarness:
    """One ongoing incident Run/account, with ordinary per-invocation D2/D3.

    A completed answer is a turn boundary, not closure of the repair incident.
    Restart resumes the same durable owner. Terminal owners are never resurrected
    or replaced with a fresh allowance. Recovery uses the original run
    repository and its crash fuse; it never schedules a recovered turn itself.
    """
    def __init__(self, *, repair_root: Path, resource_root: Path, incident_id: str,
                 core_runtime: LLMCoreRuntime, host_bridge: RepairHostBridge,
                 route_provider: Callable[[], dict[str, Any] | None],
                 system_prompt: str) -> None:
        self._root, self._incident_id = repair_root, incident_id
        self._bridge, self._route_provider = host_bridge, route_provider
        self._home = repair_root / "repair-runtime" / "harness"
        if not repair_root.is_absolute() or repair_root.is_symlink() or not repair_root.is_dir():
            raise ValueError("repair harness container is not owned")
        parent = repair_root / "repair-runtime"
        if parent.is_symlink() or (parent.exists() and not parent.is_dir()):
            raise ValueError("repair harness parent is not owned")
        for path in (self._home, self._home / "state", self._home / "evidence",
                     self._home / "evidence" / "system_events"):
            if path.is_symlink() or (path.exists() and not path.is_dir()):
                raise ValueError("repair harness storage is not owned")
        for path in (self._home / "repair_persona.json", self._home / "state" / "runtime_state.sqlite3",
                     self._home / "evidence" / "full_trace.sqlite3"):
            for candidate in (path, Path(str(path) + "-wal"), Path(str(path) + "-shm"), Path(str(path) + "-journal")):
                if candidate.is_symlink() or (candidate.exists() and not candidate.is_file()):
                    raise ValueError("repair harness file is not owned")
        self._home.mkdir(parents=True, exist_ok=True)
        if self._home.is_symlink() or self._home.resolve() != repair_root.resolve() / "repair-runtime" / "harness":
            raise ValueError("repair harness root is not owned")
        # The owner may install its ordinary ResponsibilityConfig here before
        # the first dispatch (including bounded synthetic-test hard limits).
        budget_dir = repair_root / "repair-runtime"
        budget_path = budget_dir / "responsibility.json"
        if budget_path.exists():
            if budget_path.is_symlink() or not budget_path.is_file():
                raise ValueError("repair budget configuration is not owned")
            responsibility = ResponsibilityConfigStore(budget_dir).load()
        else:
            responsibility = ResponsibilityConfigStore().load()
        self.state = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(self._home / "state")),
            responsibility_config=responsibility,
        )
        self.evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(self._home / "evidence")))
        self.recorder = XingshiRecorder(self.evidence.trace_repository)
        self.persona = JsonPersonaStateStore(self._home / "repair_persona.json")
        self.persona.update_personality(system_prompt)
        self._available_ids: frozenset[str] = frozenset()
        self.registry = CapabilityRegistry(
            providers=(
                _RepairNavigationProvider(FoundationCapabilityProvider(
                    self.persona, disclosure_repository=self.state.capability_disclosures)),
                BackupRepairCapabilityProvider(host_bridge, available_ids=lambda: self._available_ids),
            ), persona_store=self.persona, config=CapabilitiesConfig(),
        )
        self.prompts = PromptManager(
            persona_store=self.persona, tool_navigation_provider=self.registry,
            context_retriever=CompositeContextProvider(providers=(_IncidentEvidenceContext(self.evidence),)),
            snapshot_repository=self.evidence.prompt_snapshots,
            disclosure_repository=self.state.capability_disclosures,
            assistant_name_provider=lambda: "北辰修复",
        )
        self.executor = CapabilityExecutor(
            registry=self.registry, recorder=self.recorder,
            policy=RepairCapabilityPolicy(host_bridge), repository=self.state.tool_executions,
            config=CapabilitiesConfig(),
        )
        hub_config = HubConfigStore().load_runtime()
        self.gateway = LLMCoreGateway(hub_config=hub_config, core_runtime=core_runtime, recorder=self.recorder)
        self.budget = RunBudgetController(self.state.responsibilities, producer_id="beichen.repair.lifecycle_budget")
        self.runner = AgentRunner(
            prompt_manager=self.prompts,
            gateway=self.gateway,
            capability_executor=self.executor, recorder=self.recorder,
            config=AgentConfigStore().load(), session_repository=self.state.agent_sessions,
            primary_route_provider=route_provider, budget_controller=self.budget,
            disclosure_repository=self.state.capability_disclosures,
            model_invocation_timeout_seconds=hub_config.llm_invocation_timeout_seconds,
            interaction_response_supported=lambda _event: False,
        )
        self._started = False
        self._owner = None
        self._generation = 1
        self._lease = uuid4().hex
        self._stop = threading.Event()
        self._connector = NativeInteractionConnector(runtime_adapter="native_repair", runtime_instance_id=incident_id)
        self._adapter = LegacyInboundEventAdapter()

    def start(self) -> None:
        if self._started:
            return
        started = []
        try:
            for component in (self.evidence, self.state, self.registry, self.executor, self.gateway):
                component.start()
                started.append(component)
                if component is self.state:
                    self.state.run_repository.recover_runnable()
        except BaseException:
            for component in reversed(started):
                component.stop()
            raise
        self._started = True

    def stop(self) -> None:
        self._stop.set()
        for component in (self.gateway, self.executor):
            try:
                component.stop()
            except Exception:
                pass
        self._park_owner()
        for component in (self.registry, self.state, self.evidence):
            try:
                component.stop()
            except Exception:
                pass
        self._started = False

    def _event(self, payload: Mapping[str, object], request_id: str) -> InboundEvent:
        information = self._connector.text_information(
            text=str(payload["text"]), channel_id="", model_id="",
            session_id=str(payload["session_id"]), workspace_id=str(payload["workspace_id"]),
            actor_id=str(payload["actor_id"]), actor_name=str(payload["actor_name"]), external_event_id=request_id,
        )
        event = self._connector.bridge.to_inbound_event(information)
        return event.model_copy(update={"event_id": "evt_" + hashlib.sha256(request_id.encode()).hexdigest()[:32],
            "deduplication_key": f"repair-incident:{self._incident_id}",
            "source": event.source.model_copy(update={"metadata": {**event.source.metadata,
                "repair_scope": {key: payload[key] for key in ("actor_id", "session_id", "workspace_id")}}})})

    def _require_owner(self, event: InboundEvent):
        repository = self.state.run_repository
        if self._owner is None:
            result = repository.register_event(event, scheduling_key=f"repair-incident:{self._incident_id}",
                                               confirmation_policy=SameActorConfirmationPolicy())
            record = repository.get(result.run_id)
        else:
            record = repository.get(self._owner.state.run_id)
        if record.root_event.source.metadata.get("repair_scope") != event.source.metadata.get("repair_scope"):
            raise HubRuntimeError("beichen.repair_scope_changed", "The authenticated conversation scope changed; this incident cannot lend its account or authority.")
        if record.state.status == HubRunStatus.QUEUED:
            record = repository.claim_for_execution(record.state.run_id, generation=self._generation, lease_id=self._lease)
        elif record.state.status != HubRunStatus.RUNNING:
            raise HubRuntimeError("beichen.repair_incident_closed", "This incident's original budget owner is terminal or waiting; it cannot be replaced with a fresh Run.")
        elif record.execution_lease_id != self._lease or record.execution_generation != self._generation:
            raise HubRuntimeError("beichen.repair_incident_in_use", "Another runtime lease owns this incident; it cannot lend its active Run or budget.")
        self._owner = record
        self.budget.ensure_segment(record.state.run_id)
        return self._owner

    def _park_owner(self) -> None:
        if self._owner is None:
            return
        record = self.state.run_repository.get(self._owner.state.run_id)
        if (record.state.status == HubRunStatus.RUNNING
            and record.execution_lease_id == self._lease
            and record.execution_generation == self._generation):
            self._owner = self.state.run_repository.replace_state(
                record.state.run_id, expected_revision=record.state.revision,
                state=record.state.transition(HubRunStatus.QUEUED),
                generation=self._generation, lease_id=self._lease)

    def _projection(self, event: InboundEvent, run_id: str):
        channel = self._adapter.adapt(event)
        evidence = (ProjectionEvidence(provider="native_repair", evidence_id=self._incident_id, revision="repair.v1"),)
        # Native authentication is checked in the gateway; damaged social
        # identity/governance metadata must not be invented by this assembly.
        final = build_final_inbound(channel, received_at=event.received_at, experience_order=1,
            standardized_at=utc_now(), source_revision="repair.v1",
            identity=IdentityProjection(status=ProjectionStatus.UNAVAILABLE, revision="repair.v1", evidence=evidence),
            governance=GovernanceProjection(status=ProjectionStatus.UNAVAILABLE, revision="repair.v1", evidence=evidence))
        return build_model_visible_information(
            projection_id=f"repair-projection:{event.event_id}", source=final, role=ModelRole.USER,
            content=final.content, actor_display_name=event.actor.display_name,
            projection=ModelProjectionDescription(projection_version="repair.v1", purpose="isolated_repair_conversation",
                selected_part_ids=tuple(part.part_id for part in final.content),
                limitations=("Social-governance projection is unavailable here. Only current native-scoped tools establish their own authority.",)),
        )

    def handle(self, *, payload: Mapping[str, object], request_id: str, responder,
               cancelled: threading.Event) -> dict[str, object]:
        if not self._started or self._stop.is_set():
            raise HubRuntimeError("beichen.repair_harness_unavailable", "The isolated repair harness is stopped.")
        event = self._event(payload, request_id)
        owner = self._require_owner(event)
        run_id = owner.state.run_id
        turn_hash = canonical_json_hash({"request_id": request_id, "payload": dict(payload)})
        trace_id = "trc_" + hashlib.sha256(request_id.encode()).hexdigest()[:32]
        try:
            previous = self.evidence.trace_repository.get(trace_id)
        except KeyError:
            previous = None
        if previous is not None:
            if previous.payload.get("input_sha256") != turn_hash:
                raise HubRuntimeError("beichen.repair_request_conflict", "The request ID is already bound to another repair input.")
            result = dict(previous.payload["result"])
            self._emit_result(responder, result)
            self._park_owner()
            return result
        marker = "trc_" + hashlib.sha256(("admitted:" + request_id).encode()).hexdigest()[:32]
        try:
            self.evidence.trace_repository.get(marker)
        except KeyError:
            pass
        else:
            raise HubRuntimeError("beichen.repair_request_uncertain", "This request was already admitted and has no final receipt. Do not repeat its model/effects; inspect the original operation status.")
        catalog = self._bridge.request(run_id, REPAIR_OWNER_OPERATION, {"action": "catalog"})
        if not isinstance(catalog, dict) or catalog.get("schema_version") != 1 or not isinstance(catalog.get("tools"), list):
            raise HubRuntimeError("beichen.repair_catalog_invalid", "The current native repair catalog is unavailable.")
        self._available_ids = frozenset(item["capability_id"] for item in catalog["tools"]
            if isinstance(item, dict) and item.get("available") is True
            and item.get("capability_id") in REPAIR_CAPABILITY_ACTIONS)
        self.registry.reload()
        self.evidence.trace_repository.save(TraceRecord(category=TraceCategory.RUNTIME_EVENT,
            name="repair.catalog.snapshot", source_component="beichen.repair_harness", run_id=run_id,
            event_id=event.event_id, payload=catalog))
        self.evidence.trace_repository.save(TraceRecord(trace_record_id=marker, category=TraceCategory.RUNTIME_EVENT,
            name="repair.turn.admitted", source_component="beichen.repair_harness", run_id=run_id,
            event_id=event.event_id, payload={"input_sha256": turn_hash}))
        outputs: list[dict[str, Any]] = []

        def publish(kind, items, metadata, emission_key):
            del emission_key
            encoded = [item.model_dump(mode="json") for item in items]
            outputs.extend(encoded)
            for item in encoded:
                if item.get("kind") == "text" and isinstance(item.get("text"), str):
                    responder.event("delta", {"kind": "text", "text": item["text"]})
                elif kind != HubResponseKind.FINAL:
                    responder.event("status", {"kind": "status", "status": "progress", "phase": "thinking",
                                                "text": str(item.get("text") or item.get("message") or "正在核对原生修复回执")})
            return None

        def advance(phase, invocation_id):
            self._owner = self.state.run_repository.advance_phase(run_id, phase,
                current_invocation_id=invocation_id, generation=self._generation, lease_id=self._lease)
            return self._owner.state

        context = RunContext(
            run_state=owner.state, root_event=owner.root_event, trigger_event=event, generation=self._generation,
            _advance_phase=advance, _publish=publish,
            _is_cancelled=lambda: cancelled.is_set() or self._stop.is_set(),
            model_visible_information=self._projection(event, run_id),
        )
        directive = self.runner.process(context)
        result = {"status": "completed" if directive.kind == RunDirectiveKind.COMPLETE else directive.kind.value,
                  "run_id": run_id, "items": outputs}
        if directive.kind != RunDirectiveKind.COMPLETE:
            result["diagnostic_code"] = directive.failure_code or "beichen.repair_turn_not_completed"
        self.evidence.trace_repository.save(TraceRecord(trace_record_id=trace_id, category=TraceCategory.RUNTIME_EVENT,
            name="repair.turn.completed", source_component="beichen.repair_harness", run_id=run_id,
            event_id=event.event_id, payload={"input_sha256": turn_hash, "user_text": str(payload["text"]), "result": result}))
        self._park_owner()
        return result

    @staticmethod
    def _emit_result(responder, result: Mapping[str, Any]) -> None:
        for item in result.get("items", []):
            if item.get("kind") == "text":
                responder.event("delta", {"kind": "text", "text": item["text"]})

    def snapshot(self) -> dict[str, object]:
        owner = self.state.run_repository.get(self._owner.state.run_id) if self._owner is not None else None
        if owner is None:
            record = self.state.run_repository.find_by_deduplication_key(f"repair-incident:{self._incident_id}")
            owner = record
        account = self.state.responsibilities.get_standalone_run_budget(owner.state.run_id) if owner is not None else None
        budget = None if account is None else {key: value for key, value in account.model_dump(mode="json").items()
            if key in {"account_id", "hard_limits", "consumed", "reserved", "metering_state"}}
        return {"incident_id": self._incident_id, "run_id": owner.state.run_id if owner is not None else None,
                "run_status": owner.state.status.value if owner is not None else None,
                "budget": budget, "capability_count": len(self.registry.directory_inventory())}
