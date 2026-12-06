"""Isolated Python production flow; Rust authority and frontend polling are separate.

Only the native host bridge, ledger endpoint, identity projections and physical
model transports are deterministic test endpoints. Task admission, nested owner
execution, terminal reports, ingress, handoff, feedback and delivery are real.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass, field
import hashlib
import json
import re
import threading
import time
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub import (
    AgentConfig,
    AgentRunner,
    BeichenHubRuntime,
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityRegistry,
    CompositeContextProvider,
    FoundationCapabilityProvider,
    HubRunStatus,
    HubRuntimeConfig,
    JsonPersonaStateStore,
    LogicalWorkThreadHostControl,
    PromptManager,
    ResponseDeliveryService,
    RuntimeStateConfig,
    RuntimeStateService,
)
from core.beichen_hub.capabilities.outbound import OutboundMessagingCapabilityProvider
from core.beichen_hub.capabilities.yichen_gateway import (
    CURRENT_CAPABILITIES_TOOL_ID,
    DESCRIBE_OPERATION,
    INVOKE_OPERATION,
    MODULE_COMMANDS_TOOL_ID,
    PREPARE_OPERATION,
    WORKBENCH_TASK_BIND_OPERATION,
    WORKBENCH_TASK_SUBMIT_TOOL_ID,
    YichenGatewayCapabilityProvider,
)
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.agent_tasks.event_factory import AGENT_TASK_FEEDBACK_CONTENT_TYPE
from core.beichen_hub.contracts import OutboundIntentStatus, canonical_json_hash
from core.beichen_hub.conversation_history import ConversationHistoryStore
from core.beichen_hub.experience_journal import ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.information_control import (
    GovernanceProjection,
    IdentityProjection,
    InformationControlService,
    ProjectionEvidence,
    ProjectionStatus,
)
from core.beichen_hub.outbound import OutboundMessagingController, OutboundRouteRegistry
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
    DESKTOP_OUTBOUND_PUBLISH_OPERATION,
    SidecarApplicationRuntime,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError, SidecarRequest
from core.beichen_hub.xingshi_graph.context_provider import HostFormalMemoryContextProvider
from core.llm_core import ChatOutput, ToolCall, ToolCallOutputItem
from core.yichen_llm_workbench.v2.contracts import OwnerRef, TaskOriginEnvelope, TaskOriginKind
from core.yichen_llm_workbench.v2.standard_port_contracts import StandardTaskCallerGrant

from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.current_runtime.test_current_task_flow import (
    proposal_response,
    response,
    task_state,
)
from .test_agent_runner import FakeGateway, RecordingRecorder, final_output
from .test_logical_work_threads import _RecordingLedger
from .test_yichen_gateway_capabilities import FakeBridge


OWNER_ID = "person-isolated-owner"
PRINCIPAL_ID = "native-isolated-channel-principal"
WORKSPACE_ID = "workspace-isolated"
SESSION_ID = "desktop-session-isolated"
ORIGINAL_INPUT = "Delegate 1+2 to a Workbench child, then add 3 and proactively send the final number."
LATER_INPUT = "Acknowledge this change now. When done send only the final digit, not interim progress."
CHANGE_ACK = "Understood. I will send only the final digit when done."
WORKBENCH_GOAL = "Delegate the calculation 1+2 to one child and return that child's result."
CHILD_GOAL = "Calculate 1+2 and return only the number."
SCENARIOS = ("before_dispatch", "after_dispatch_completion_race")


def _call(call_id, name, arguments):
    return ToolCallOutputItem(tool_call=ToolCall(call_id=call_id, name=name, arguments=arguments))


def _submit_arguments():
    return {
        "goal": WORKBENCH_GOAL,
        "acceptance_contract": {"summary": "Return the child's sum", "criteria": ["Return the child's number"]},
        "short_name": "Arithmetic",
        "feedback_prompt": "After verifying the result, add 3 and use current outbound routes to send the final number.",
    }


def _submit_call(call_id):
    return _call(call_id, "yichen_invoke_tool", {
        "call": {"tool_id": WORKBENCH_TASK_SUBMIT_TOOL_ID, "arguments": _submit_arguments()},
    })


def _message_text(request):
    return json.dumps([message.model_dump(mode="json") for message in request.input.messages])


def _wait_until(predicate, *, timeout=15, detail="condition"):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.01)
    raise AssertionError(f"Timed out waiting for {detail}")


@dataclass
class FlowSignals:
    scenario: str
    started_at: float = field(default_factory=time.monotonic)
    source_boundary: threading.Event = field(default_factory=threading.Event)
    release_source: threading.Event = field(default_factory=threading.Event)
    target_boundary: threading.Event = field(default_factory=threading.Event)
    release_target: threading.Event = field(default_factory=threading.Event)
    workbench_entered: threading.Event = field(default_factory=threading.Event)
    release_workbench: threading.Event = field(default_factory=threading.Event)
    source_run_id: str | None = None
    target_run_id: str | None = None
    feedback_run_id: str | None = None
    timeline: list[dict] = field(default_factory=list)
    lock: threading.Lock = field(default_factory=threading.Lock)

    def record(self, stage, **correlation):
        with self.lock:
            self.timeline.append({
                "stage": stage,
                "relative_ms": round((time.monotonic() - self.started_at) * 1000, 3),
                **correlation,
            })

    def release_all(self):
        self.release_source.set()
        self.release_target.set()
        self.release_workbench.set()


class _IdentityPort:
    def resolve_identity(self, request):
        assert request.actor.channel_account_id == PRINCIPAL_ID
        return IdentityProjection(
            status=ProjectionStatus.RESOLVED, revision="isolated-identity-1",
            evidence=(ProjectionEvidence(provider="isolated-native-owner", evidence_id="principal-owner-binding"),),
            canonical_subject_id=OWNER_ID, permission_group_id="isolated-group",
        )


class _GovernancePort:
    def project_governance(self, request):
        assert request.identity.canonical_subject_id == OWNER_ID
        return GovernanceProjection(
            status=ProjectionStatus.RESOLVED, revision="isolated-governance-1", governance_revision=1,
            evidence=(ProjectionEvidence(provider="isolated-governance", evidence_id="owner-policy-1"),),
        )


class _Responder:
    def __init__(self):
        self.result = None
        self.error = None

    def complete(self, result):
        self.result = result

    def fail(self, code, **kwargs):
        self.error = (code, kwargs)


class _NativePortBridge(FakeBridge):
    """Explicit replacement for Rust IPC, not for Workbench's production port."""

    def __init__(self, fixture, state, signals):
        super().__init__("ready")
        self.fixture, self.state, self.signals = fixture, state, signals
        self.prepared = {}
        self.bindings = {}
        self.submit_results = []
        self.disclosures = []
        self.submit_schema = {
            "type": "object", "additionalProperties": False,
            "properties": {
                "goal": {"type": "string", "minLength": 1},
                "acceptance_contract": {
                    "type": "object", "additionalProperties": False,
                    "properties": {"summary": {"type": "string"}, "criteria": {"type": "array", "items": {"type": "string"}, "minItems": 1}},
                    "required": ["summary", "criteria"],
                },
                "short_name": {"type": "string", "maxLength": 10},
                "feedback_prompt": {"type": "string", "maxLength": 2048},
            },
            "required": ["goal", "acceptance_contract"],
        }

    def request(self, run_id, operation, payload):
        if operation == "xingshi.business.query":
            # Stand in for the host's committed, same-path formal memory, not
            # an in-flight handoff (which would also carry tool transcripts).
            assert payload["dataset"] == "formal_memory_context"
            records = []
            for original_run in (self.signals.source_run_id, self.signals.target_run_id):
                if original_run is None:
                    continue
                event = self.state.run_repository.get(original_run).root_event
                row = self.state.information_control.query(event_id=event.event_id)
                if row is None or row.journal_receipt is None:
                    continue
                info = row.final_information
                if info.path.activity_scope != payload["activity_scope"]:
                    continue
                records.append({
                    "zone_schema_version": 1, "canonical_memory_id": info.information_id,
                    "path": info.path.model_dump(mode="json", include={"ingress_domain", "stable_endpoint", "activity_scope"}),
                    "memory_type": "inbound.human_message", "revision": 1,
                    "source_identity": {"actor": {"channel_account_id": info.actor.channel_account_id},
                        "source": {"information_id": info.information_id}, "identity_snapshot": None},
                    "body_parts": [{"kind": "text", "text": part.text} for part in info.content if part.kind == "text"],
                    "relations": [], "memory_status": {"state": "complete", "objective_report": None},
                    "experienced_at": row.boundary_at.isoformat(),
                })
            return {"dataset": payload["dataset"], "records": records, "limit": 50, "offset": 0,
                    "next_offset": None, "output_bytes": len(json.dumps(records).encode()), "truncated": False}
        result = super().request(run_id, operation, payload)
        if operation == DESCRIBE_OPERATION:
            schema = self.submit_schema if payload["tool_id"] == WORKBENCH_TASK_SUBMIT_TOOL_ID else {"type": "object"}
            if payload["tool_id"] == MODULE_COMMANDS_TOOL_ID:
                schema = {"type": "object", "properties": {"module_id": {"type": "string"}}, "required": ["module_id"], "additionalProperties": False}
            result["definition"]["input_schema"] = schema
            result["receipt"].update({
                "definition_hash": canonical_json_hash(schema),
                "disclosure_id": f"isolated-disclosure-{len(self.disclosures)}",
                "issued_at_unix_ms": int(time.time() * 1000),
                "expires_at_unix_ms": int(time.time() * 1000) + 120_000,
            })
            self.disclosures.append((run_id, result["receipt"]["disclosure_id"], payload["tool_id"]))
        elif operation == PREPARE_OPERATION:
            preparation_id = "isolated-preparation-" + payload["invocation_id"]
            self.prepared[preparation_id] = (run_id, payload)
            result["preparation_id"] = preparation_id
        elif operation == WORKBENCH_TASK_BIND_OPERATION:
            assert payload["owner_run_id"] == run_id
            ref = self.state.logical_work_threads.thread_for_run(run_id).ref
            assert payload["logical_work_thread_ref"] == ref.model_dump(mode="json")
            digest = hashlib.sha256(f"{run_id}:{payload['call_id']}".encode()).hexdigest()[:32]
            binding = {
                "local_task_id": "batk_" + digest,
                "caller_idempotency_key": "isolated-submit-" + digest,
                "external_task_ref": "external:isolated-" + digest,
            }
            self.bindings[(run_id, payload["call_id"])] = binding
            self.signals.record("native_task_bound", run_id=run_id, local_task_id=binding["local_task_id"])
            return binding
        elif operation == INVOKE_OPERATION:
            prepared_run, prepared = self.prepared[payload["preparation_id"]]
            assert prepared_run == run_id
            if prepared["tool_id"] == CURRENT_CAPABILITIES_TOOL_ID:
                self.signals.record("current_completed", run_id=run_id)
                return {"status": "succeeded", "output": {"content": "Isolated current registry; Workbench task and module commands are available."}}
            assert prepared["tool_id"] == WORKBENCH_TASK_SUBMIT_TOOL_ID
            binding = self.bindings[(run_id, prepared["invocation_id"])]
            local = self.state.agent_tasks.get_task(binding["local_task_id"])
            assert local is not None and local.owner_run_id == run_id
            self.signals.record("beichen_task_registered", run_id=run_id, local_task_id=local.task_id)
            arguments = prepared["arguments"]
            result = self.fixture.task.call({
                "schema_version": "2.0", "operation": "llm.task.submit",
                "caller_idempotency_key": binding["caller_idempotency_key"],
                "external_task_ref": binding["external_task_ref"],
                "task_port_ref": "port:current-kernel-fixture",
                "goal": arguments["goal"], "acceptance_contract": arguments["acceptance_contract"],
            })
            assert result.admitted, result
            self.submit_results.append(result)
            self.signals.record("task_admitted", run_id=run_id, local_task_id=local.task_id, execution_ref=result.execution_ref)
            wire = result.model_dump(mode="json")
            return {"status": "succeeded", "output": {
                "operation": wire["operation"], "local_task_id": local.task_id,
                **{key: wire[key] for key in ("disposition", "admitted", "retryable", "retry_after_unix_ms", "lifecycle_state", "error")},
                "display": arguments.get("short_name"),
            }}
        return result


class _ScriptedBeichenGateway(FakeGateway):
    def __init__(self, state, signals):
        super().__init__([])
        self.state, self.signals = state, signals
        self.invocations = Counter()
        self.request_runs = []
        self.handoff_seeds = {}
        self.result_number = None

    def invoke(self, request, *, run_id, **kwargs):
        run_id = str(run_id)
        self.request_runs.append(run_id)
        self.invocations[run_id] += 1
        index = self.invocations[run_id]
        root = self.state.run_repository.get(run_id).root_event
        if self.signals.source_run_id is None:
            self.signals.source_run_id = run_id
        is_feedback = root.metadata.get("beichen_agent_task_feedback") is True
        if index == 1:
            seed = self.state.agent_sessions.get(run_id)
            if seed.handoff_source_run_id is not None:
                self.handoff_seeds[run_id] = seed
                self.signals.record("handoff_first_freeze", run_id=run_id, source_run_id=seed.handoff_source_run_id)
        if is_feedback:
            self.signals.feedback_run_id = run_id
            output = self._feedback_output(request, root, index)
        elif run_id == self.signals.source_run_id:
            output = self._source_output(index)
        else:
            assert run_id == self.signals.target_run_id
            text = json.dumps([message.model_dump(mode="json") for message in request.input.messages if message.role != "system"])
            assert ORIGINAL_INPUT in text and LATER_INPUT in text
            if self.signals.scenario == "before_dispatch":
                if index == 1:
                    tool = next(tool for tool in request.tools if tool.name == "yichen_invoke_tool")
                    validator = Draft202012Validator(tool.parameters)
                    assert not list(validator.iter_errors(_submit_call("valid").tool_call.arguments))
                    assert list(validator.iter_errors({"call": {"tool_id": "yichen.other.target", "arguments": {}}}))
                    output = ChatOutput(items=[_submit_call("live-submit")])
                else:
                    self.signals.target_boundary.set()
                    assert self.signals.release_target.wait(20), "Feedback was not admitted while the successor was in flight"
                    output = final_output(CHANGE_ACK)
            else:
                assert index == 1
                assert "batk_" in text, "An already executed submission must be retained"
                output = final_output(CHANGE_ACK)
        self.outputs.append(output)
        return super().invoke(request, run_id=run_id, **kwargs)

    def _source_output(self, index):
        if index == 1:
            return ChatOutput(items=[_call("source-current", "yichen_current_capabilities", {})])
        if self.signals.scenario == "after_dispatch_completion_race" and index == 2:
            return ChatOutput(items=[_submit_call("live-submit")])
        active = self.state.run_repository.get(self.signals.source_run_id).state
        self.signals.record("source_waiting_for_native_interruption", run_id=self.signals.source_run_id, status=active.status.value, phase=active.phase.value)
        self.signals.source_boundary.set()
        assert self.signals.release_source.wait(20), "Same-path native input was not admitted"
        return ChatOutput(items=[_submit_call("discarded-source-submit"), _call("old-tail-current", "yichen_current_capabilities", {})])

    def _feedback_output(self, request, root, index):
        text = _message_text(request)
        assert ORIGINAL_INPUT in text and LATER_INPUT in text
        if index == 1:
            assert ORIGINAL_INPUT in request.input.messages[0].content[0].text
            assert LATER_INPUT in request.input.messages[0].content[0].text
            assert not any(message.role == "tool" for message in request.input.messages)
        report_data = next(part.data for part in root.payload.content if getattr(part, "content_type", None) == AGENT_TASK_FEEDBACK_CONTENT_TYPE)
        assert report_data["result_summary"] in text
        self.result_number = int(report_data["result_summary"]) + 3
        if index == 1:
            return ChatOutput(items=[
                _call("describe-routes", "beichen_describe_capability", {"name": "beichen.outbound.list_routes"}),
                _call("describe-send", "beichen_describe_capability", {"name": "beichen.outbound.send_text"}),
            ])
        if index == 2:
            return ChatOutput(items=[_call("list-current-routes", "beichen_outbound_list_routes", {})])
        if index == 3:
            tool_message = next(message for message in reversed(request.input.messages) if message.role == "tool")
            envelope = json.loads(tool_message.content[0].text)
            routes = envelope["output"]["routes"]
            assert len(routes) == 1
            return ChatOutput(items=[_call("send-final-number", "beichen_outbound_send_text", {
                "route_id": routes[0]["route_id"], "text": str(self.result_number),
                "idempotency_key": "isolated-final-number", "reason": "The user requested the final result after Workbench completion.",
            })])
        assert index == 4
        return final_output("The current outbound route acknowledged the final result.")


def run_workbench_shortcut_handoff_flow(tmp_path, monkeypatch, scenario, *, gateway_factory=None, respond=None):
    """Reusable isolated runner; optional endpoints may be replaced by the parent.

    Defaults never perform network I/O. A replacement gateway receives the real
    state and FlowSignals, so it can preserve the deterministic boundary timing.
    """
    assert scenario in SCENARIOS
    signals = FlowSignals(scenario)
    parent_states = []

    def scripted_workbench_response(request):
        state = task_state(request)
        if state["goal"] == CHILD_GOAL:
            expression = re.search(r"(\d+\+\d+)", state["goal"]).group(1)
            result = sum(int(value) for value in expression.split("+"))
            signals.record("child_model_completed")
            return response(str(result))
        assert state["goal"] == WORKBENCH_GOAL
        if not state["history"]:
            signals.workbench_entered.set()
            assert signals.release_workbench.wait(20), "Isolated Workbench transport was not released"
            guidance = state["child_guidance"]
            assert guidance["available_allocations"] >= 1
            return proposal_response({"kind": "progress", "proposal": {
                "summary": "Delegate independent arithmetic.",
                "child_allocations": [{
                    "candidate_ref": "arithmetic-child", "objective": CHILD_GOAL,
                    "completion_contract": {"summary": "Return a number", "criteria": ["Return the arithmetic sum"]},
                    "proposed_model_option_ref": guidance["model_options"][0],
                    "selection_reason": "Independent arithmetic for the parent.", "capability_subset": [],
                }],
            }})
        child_result = next(row["conclusion"] for row in state["history"] if row["kind"] == "child")
        return response(child_result)

    def observed_workbench_response(request):
        state = task_state(request)
        if state["goal"] == WORKBENCH_GOAL:
            parent_states.append(state)
        return (respond or scripted_workbench_response)(request)

    grant = StandardTaskCallerGrant(
        origin=TaskOriginEnvelope(
            envelope_kind="trusted_task_origin", origin_kind=TaskOriginKind.BEICHEN,
            owner=OwnerRef(owner_namespace="person/beichen", owner_id=OWNER_ID),
            caller_ref="caller:isolated-beichen", authenticated=True,
            authentication_context_ref="auth:isolated-beichen", beichen_consultation_allowed=False,
        ),
        allowed_task_port_refs=("port:current-kernel-fixture",),
    )
    with current_kernel_fixture(tmp_path / "workbench", monkeypatch, observed_workbench_response, task_grant=grant) as fixture:
        settings = fixture.kernel.configuration.settings_store.load()
        applied = fixture.control.call({
            "schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "isolated-child-options", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2},
        })
        assert applied.error is None, applied
        state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "beichen-state")))
        state.logical_work_threads.bind_ledger_port(_RecordingLedger())
        journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "experience")))
        information = InformationControlService(state.information_control, journal, identity_port=_IdentityPort(), governance_port=_GovernancePort())
        host_control = LogicalWorkThreadHostControl(state.logical_work_threads)
        sidecar = SidecarApplicationRuntime(SidecarRoots(data_root=tmp_path / "desktop-data", resource_root=tmp_path / "desktop-resources"))
        history = ConversationHistoryStore(sidecar.roots.data_root)
        sidecar.conversation_history = history
        published_intents = []
        wake_calls = []

        class WakeUnavailableBridge:
            def request(self, run_id, operation, payload):
                assert operation == DESKTOP_OUTBOUND_PUBLISH_OPERATION
                persisted = history.list_messages(workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id=OWNER_ID, session_id=SESSION_ID)["messages"]
                assert persisted[-1]["text"] == payload["text"], "The wake must follow durable publication"
                wake_calls.append(payload["intent_id"])
                raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")

        def desktop_sender(run_id, intent):
            assert intent.owner_id == OWNER_ID and intent.principal_id == PRINCIPAL_ID
            receipt = sidecar._publish_desktop_outbound(WakeUnavailableBridge(), run_id, intent)
            published_intents.append(intent.intent_id)
            signals.record("desktop_history_published", run_id=run_id, intent_id=intent.intent_id, delivery_id=receipt["delivery_id"])
            return receipt

        outbound = OutboundMessagingController(state.outbound_intents, OutboundRouteRegistry(), desktop_sender=desktop_sender)
        bridge = _NativePortBridge(fixture, state, signals)
        recorded_handoff_seeds = {}
        first_frozen_runs = set()

        class Recorder(RecordingRecorder):
            def record_process_event(self, event):
                super().record_process_event(event)
                if event.get("event") == "agent.same_path_safe_boundary_handoff":
                    recorded_handoff_seeds[event["target_run_id"]] = state.agent_sessions.get(event["target_run_id"])
                    signals.record("safe_boundary_handoff", source_run_id=event["source_run_id"], run_id=event["target_run_id"])
                elif event.get("event") == "agent.context_budget" and event["run_id"] not in first_frozen_runs:
                    first_frozen_runs.add(event["run_id"])
                    signals.record("first_prompt_frozen", run_id=event["run_id"])

        recorder = Recorder()
        persona = JsonPersonaStateStore(tmp_path / "persona.json")
        registry = CapabilityRegistry(providers=(
            FoundationCapabilityProvider(persona, disclosure_repository=state.capability_disclosures),
            YichenGatewayCapabilityProvider(bridge, disclosure_repository_provider=lambda: state.capability_disclosures, agent_task_registry_provider=lambda: state.agent_tasks),
            OutboundMessagingCapabilityProvider(outbound, qq_available=lambda: False),
        ), persona_store=persona, config=CapabilitiesConfig())
        executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions)
        manager = PromptManager(persona_store=persona, tool_navigation_provider=registry, disclosure_repository=state.capability_disclosures,
            context_retriever=CompositeContextProvider(providers=(HostFormalMemoryContextProvider(bridge),)))
        gateway = (gateway_factory or _ScriptedBeichenGateway)(state, signals)
        runner = AgentRunner(
            prompt_manager=manager, gateway=gateway, capability_executor=executor, recorder=recorder,
            config=AgentConfig(max_active_seconds=60, max_model_invocations=12, publish_progress_candidates=False),
            session_repository=state.agent_sessions,
            primary_route_provider=lambda: {"channel_id": "isolated", "model_id": "scripted-beichen", "configuration_revision": 1},
        )

        def terminal_observer(run_id):
            state.agent_sessions.mark_cleanup_if_unleased(run_id)
            state.logical_work_threads.park_after_terminal_run(run_id)
            host_control.request_goal_completion_release_if_ready(run_id)

        runtime = BeichenHubRuntime(
            processor=runner, repository=state.run_repository,
            config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
            components=(state, journal, information, registry, executor),
            logical_work_threads=state.logical_work_threads, information_control=information,
            response_delivery=ResponseDeliveryService(state.response_outbox),
            terminal_run_observer=terminal_observer,
        )
        application = SimpleNamespace(runtime=runtime, runtime_state=state, runtime_evidence=None, work_thread_host_control=host_control)
        sidecar.application = application
        sidecar.yichen_bridge = None
        connector = NativeInteractionConnector()
        scope = {
            "owner_id": OWNER_ID, "principal_id": PRINCIPAL_ID, "workspace_id": WORKSPACE_ID,
            "desktop_session_id": SESSION_ID, "desktop_worker_generation": 1,
        }

        def submit_native(text, external_id):
            history.record_message(
                workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id=OWNER_ID,
                session_id=SESSION_ID, message_id=external_id + ":user", request_id=external_id,
                role="user", text=text, attachments=[],
            )
            result = connector.submit_text(application, text=text, channel_id="ignored", model_id="ignored", session_id=SESSION_ID,
                workspace_id=WORKSPACE_ID, actor_id=OWNER_ID, external_event_id=external_id, trusted_host_scope=scope)
            assert result["accepted"]
            record = state.run_repository.get(result["run_id"])
            assert "workspace_id" not in record.root_event.source.metadata
            assert record.root_event.source.metadata["source"]["metadata"]["workspace_id"] == WORKSPACE_ID
            assert record.root_event.actor.external_id == PRINCIPAL_ID
            assert record.root_event.session.thread_id is None
            signals.record("native_input_admitted", run_id=result["run_id"], input_kind=external_id)
            return result["run_id"]

        runtime.start()
        try:
            source_run = submit_native(ORIGINAL_INPUT, "original")
            assert signals.source_boundary.wait(15), recorder.errors
            assert signals.source_run_id == source_run
            active_source = state.run_repository.get(source_run).state
            signals.record("interruption_boundary_observed", run_id=source_run, status=active_source.status.value, phase=active_source.phase.value)
            assert active_source.status == HubRunStatus.RUNNING
            target_run = submit_native(LATER_INPUT, "interruption")
            signals.target_run_id = target_run
            if scenario == "before_dispatch":
                assert not bridge.submit_results
                signals.release_source.set()
                assert signals.target_boundary.wait(15), recorder.errors
            assert signals.workbench_entered.wait(15), recorder.errors
            assert len(bridge.submit_results) == 1
            binding = next(iter(bridge.bindings.values()))
            local = state.agent_tasks.get_task(binding["local_task_id"])
            owner_run = target_run if scenario == "before_dispatch" else source_run
            assert local.owner_run_id == owner_run
            signals.release_workbench.set()
            parent = next(session for session in fixture.kernel.coordinator.sessions() if session.spec.parent_execution_id is None)
            assert parent.done.wait(20), (parent.summary, parent.errors)
            assert parent.terminal_disposition.value == "completed", (parent.summary, parent.errors)
            sessions = fixture.kernel.coordinator.sessions()
            assert len(sessions) == 2
            child = next(session for session in sessions if session is not parent)
            assert child.spec.parent_execution_id == parent.execution_id
            assert child.spec.root_execution_id == parent.execution_id
            assert child.owner is not parent.owner
            assert child.owner.snapshot().status.value == parent.owner.snapshot().status.value == "retired"
            assert child.summary == parent.summary == "3"
            assert len(fixture.calls) == 3
            assert any(row["kind"] == "child" and row["conclusion"] == child.summary for row in parent_states[-1]["history"])
            events = fixture.kernel.journal.read(parent.execution_id).events
            assert sum(event.location.kind == "task_admitted" for event in events) == 2
            assert sum(event.location.kind == "task_terminal" for event in events) == 2
            pulled = fixture.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull", "execution_ref": bridge.submit_results[0].execution_ref})
            assert len(pulled.reports) == 1
            report = pulled.reports[0]
            assert report.result_summary == parent.summary
            assert report.external_task_ref == binding["external_task_ref"]
            signals.record("workbench_terminal", run_id=owner_run, execution_ref=report.execution_ref, report_ref=report.report_ref)
            terminal_request = SidecarRequest(
                request_id="isolated-workbench-terminal", operation="beichen.workbench.terminal", trace={}, max_output_bytes=65536,
                payload={
                    "local_task_id": local.task_id, "owner_run_id": owner_run,
                    "logical_work_thread_ref": local.logical_work_thread_ref.model_dump(mode="json"),
                    "execution_ref": report.execution_ref, "report_ref": report.report_ref,
                    "terminal_disposition": report.terminal_disposition.value, "result_summary": report.result_summary,
                    "business_target_ref": None, "finished_at_unix_ms": report.finalized_at_unix_ms,
                },
            )
            terminal_response = _Responder()
            sidecar._handle_workbench_terminal(terminal_request, terminal_response)
            assert terminal_response.error is None, terminal_response.error
            assert terminal_response.result["accepted"] is True
            task_after = state.agent_tasks.get_task(local.task_id)
            assert task_after.feedback_accepted_at is not None
            signals.record("feedback_accepted", run_id=owner_run, local_task_id=local.task_id, event_id=terminal_response.result["event_id"])
            ack = fixture.task.call({
                "schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
                "caller_idempotency_key": "isolated-terminal-ack", "report_ref": report.report_ref, "disposition": "accepted",
            })
            assert ack.acknowledged
            duplicate_response = _Responder()
            sidecar._handle_workbench_terminal(terminal_request, duplicate_response)
            assert duplicate_response.error is None
            assert duplicate_response.result["event_id"] == terminal_response.result["event_id"]
            signals.release_source.set()
            signals.release_target.set()
            _wait_until(lambda: len(published_intents) == 1, detail=f"outbound delivery; errors={recorder.errors}")
            _wait_until(lambda: signals.feedback_run_id is not None and state.run_repository.get(signals.feedback_run_id).state.status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED}, detail="feedback Run terminal")
            feedback_run = signals.feedback_run_id
            assert state.run_repository.get(feedback_run).state.status == HubRunStatus.COMPLETED, recorder.errors
            assert gateway.result_number == 6
            assert gateway.invocations[feedback_run] == 4
            refs = {state.logical_work_threads.thread_for_run(run).ref for run in (source_run, target_run, feedback_run)}
            assert len(refs) == 1
            handoffs = [event for event in recorder.process_events if event.get("event") == "agent.same_path_safe_boundary_handoff"]
            assert [(event["source_run_id"], event["target_run_id"]) for event in handoffs] == [(source_run, target_run)]
            assert recorded_handoff_seeds[target_run].handoff_disclosure_scope_sha256 is not None
            assert recorded_handoff_seeds[target_run].handoff_disclosure_work_thread in refs
            assert target_run in first_frozen_runs
            if scenario == "before_dispatch":
                assert gateway.handoff_seeds[target_run].handoff_disclosure_receipt_ids
            else:
                # A callback queued before the successor's first model call must
                # not consume the acknowledgement the successor still owes.
                assert gateway.invocations[target_run] == 1
            assert feedback_run not in recorded_handoff_seeds
            assert not runtime.inspect_run_responses(feedback_run)
            native_responses = [row.response for row in runtime.inspect_run_responses(target_run)]
            assert len(native_responses) == 1
            assert native_responses[0].reply_target == state.run_repository.get(target_run).root_event.reply_target
            assert [item.text for item in native_responses[0].items] == [CHANGE_ACK]
            assert len(bridge.submit_results) == len(bridge.bindings) == len(published_intents) == len(wake_calls) == 1
            assert len(state.agent_tasks.list_pending_feedback()) == 0
            assert not state.agent_tasks.list_waiting_tasks()
            assert state.run_repository.status_counts()["completed"] == 3
            assert all(result.status.value == "succeeded" for result, _ in recorder.results), recorder.errors
            tool_names = [result.llm_name for result, _ in recorder.results]
            assert tool_names.count("yichen_current_capabilities") == 1
            assert tool_names.count("yichen_invoke_tool") == 1
            assert tool_names.count("beichen_outbound_list_routes") == tool_names.count("beichen_outbound_send_text") == 1
            intent = state.outbound_intents.inspect(published_intents[0])
            assert intent.status == OutboundIntentStatus.ACKED
            signals.record("outbound_ack", run_id=feedback_run, intent_id=intent.intent_id)
            owner_messages = history.list_messages(workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id=OWNER_ID, session_id=SESSION_ID)["messages"]
            principal_messages = history.list_messages(workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id=PRINCIPAL_ID, session_id=SESSION_ID)["messages"]
            assert principal_messages == []
            assert [message["text"] for message in owner_messages if message["role"] == "user"] == [ORIGINAL_INPUT, LATER_INPUT]
            assert [message["text"] for message in owner_messages if message["role"] == "assistant"] == ["6"]
            assert owner_messages[-1]["message_id"] == f"{intent.intent_id}:assistant"
            remaining_reports = fixture.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull", "execution_ref": report.execution_ref})
            assert not remaining_reports.reports
            return {
                "scenario": scenario,
                "runs": {"source": source_run, "interruption": target_run, "feedback": feedback_run},
                "timeline": signals.timeline,
                "counts": {"external_task_admissions": 1, "workbench_owners": len(sessions), "workbench_model_requests": len(fixture.calls), "feedback_events": 1, "outbound_acks": 1, "durable_final_messages": sum(message["role"] == "assistant" for message in owner_messages), "safe_boundary_handoffs": len(handoffs), "interruption_model_requests": gateway.invocations[target_run]},
                "assertions": {"same_logical_thread": True, "unexecuted_tail_cancelled": True, "executed_task_not_resubmitted": True, "new_user_requirement_preserved": True, "real_child_result_used": True, "wake_failure_preserved_ack": True, "owner_history_visible": True},
                "owner_messages": owner_messages, "principal_messages": principal_messages,
            }
        finally:
            signals.release_all()
            runtime.stop()


@pytest.fixture(scope="module", params=SCENARIOS)
def flow_result(request, tmp_path_factory):
    with pytest.MonkeyPatch.context() as monkeypatch:
        return run_workbench_shortcut_handoff_flow(tmp_path_factory.mktemp(request.param), monkeypatch, request.param)


def test_current_native_handoff_real_nested_workbench_and_durable_outbound(flow_result):
    evidence = {key: flow_result[key] for key in ("scenario", "runs", "timeline", "counts", "assertions")}
    print("ISOLATED_HANDOFF_EVIDENCE=" + json.dumps(evidence, sort_keys=True))
    stages = [entry["stage"] for entry in flow_result["timeline"]]
    assert stages.index("task_admitted") < stages.index("workbench_terminal") < stages.index("feedback_accepted") < stages.index("outbound_ack")
    assert flow_result["owner_messages"][-1]["text"] == "6"


def test_final_outbound_is_visible_in_the_actual_owner_history_partition(flow_result):
    assert [message["text"] for message in flow_result["owner_messages"] if message["role"] == "assistant"] == ["6"]
