"""Real managed child and project filesystem owner, deterministic model and native transport."""
from contextlib import contextmanager, nullcontext
from time import time_ns
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.beichen_hub import AgentConfig, AgentRunner, BeichenHubRuntime, HubRunStatus, HubRuntimeConfig, PromptManager
from core.beichen_hub.contracts import LLMInvocationOutcome, LLMInvocationResult, utc_now
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol.project_file_reader import ProjectFileReader
from core.beichen_hub.sequence_protocol.project_navigation_owner import PACKET, ProjectNavigationOwner
from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.conversation_framework.contracts import FrameworkError
from core.shared.project_skill_file_wire import CHECK, OPERATION, PREFIX
from core.shared.project_navigation_wire import ProjectPluginRegistration
from core.llm_core import ChatOutput, EventType, LLMEvent, Operation, TextOutputItem
from tests.conversation_framework.test_project_plugin_files import linked, native
from .test_managed_skill_children import _calls
from .test_sequence_owned_async import graph, _wait_graph_terminal
from .test_standard_skill_integration import _StandardGateway
from .test_automation_event_policy import _failure_event
from core.beichen_hub.capabilities.provider import CapabilityRegistration
from core.beichen_hub.contracts import CapabilityDefinition, CapabilitySideEffect
from core.beichen_hub.sequence_protocol.project_file_write_authority import CREATE_CAPABILITY, _principal, hold_project_skill_create
from core.shared.project_skill_file_wire import CreateText
from core.beichen_hub.governance import BEICHEN_SOFTWARE_PRINCIPAL, CORE_ADMIN_GROUP_ID, HardPermission
from .test_governance_domain import make_service, person
from .runtime_factories import message_event


def test_project_skill_write_uses_only_the_original_governance_principal():
    human = person(1)
    parent = SimpleNamespace(managed_child_binding=None, root_event=message_event("project:human"))
    caller = SimpleNamespace(principal_id=human.principal_id, permission_group_id=CORE_ADMIN_GROUP_ID, governance_revision=1)
    assert _principal(caller, parent) == human
    caller.permission_group_id = "core_admin"
    with pytest.raises(ValueError):
        _principal(caller, parent)
    caller.principal_id = None
    with pytest.raises(ValueError):
        _principal(caller, parent)
    parent.root_event = _failure_event()
    assert _principal(caller, parent) == BEICHEN_SOFTWARE_PRINCIPAL
    parent.root_event = parent.root_event.model_copy(update={"deduplication_key":"copied"})
    with pytest.raises(ValueError):
        _principal(caller, parent)


@pytest.mark.parametrize("local_commit", [False, True])
def test_managed_project_skill_reads_only_its_real_project(linked, native, graph, monkeypatch, local_commit):
    issuer, rw, readonly, writable, _ = linked
    host, gateway, invoke, _ = native
    access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
    owner = ProjectNavigationOwner(graph.tools, access)
    registered = owner.dispatch(PACKET.validate_python(dict(action="register", plugin_id=issuer.plugin_id,
        owner_person_id="local-person", workspace_id="workspace", identity_epoch="fixture", worker_generation=1,
        operation_id="a"*64, previous=None, summary="Reference", navigation="Read notes.txt",
        commit_deadline_unix_ms=time_ns()//1_000_000+3000)), nullcontext)
    proof = ProjectPluginRegistration.model_validate(registered["registration"])
    project = issuer.project
    host._catalog.state.projects[project.project_id] = project.model_copy(update={"project_plugin":
        project.project_plugin.model_copy(update={"registration":proof, "skill_access_revision":proof.registration_revision})})
    head = graph.tools.read_current_owned_head(proof.skill.package_id, ToolBindingKind.SKILL)
    challenge = uuid4().hex
    open_gate = False
    def check(*, parent_request_id, operation, payload, timeout_seconds):
        assert (parent_request_id, operation, payload) == (PREFIX+challenge, CHECK, {})
        return {"current":open_gate}
    monkeypatch.setattr(gateway, "request", check)
    with pytest.raises(FrameworkError, match="file_denied"):
        invoke(OPERATION, owner_person_id="local-person", workspace_id="workspace", registration=registered["registration"],
               arguments={"action":"roots"}, challenge=challenge)

    with pytest.raises(ValueError):
        invoke(OPERATION, owner_person_id="local-person", workspace_id="workspace", registration=registered["registration"],
               arguments={"action":"create", "grant_ref":readonly, "path":"new.txt","content":"denied"}, challenge=challenge)

    def bridge(parent, packet):
        nonlocal open_gate
        assert parent == model.parent
        open_gate = True
        try:
            return invoke(OPERATION, **packet, challenge=challenge)
        finally:
            open_gate = False
    app = SimpleNamespace(managed_skill_owner=graph.skill, sequence_resources_access=access, tool_package_author=graph.tools)
    reader = ProjectFileReader(lambda: app, SimpleNamespace(read_project_skill_files=bridge))
    contexts = []
    governance, policy = make_service()
    class LocalWriter:
        provider_id = CREATE_CAPABILITY
        def load(self):
            return (CapabilityRegistration(definition=CapabilityDefinition(capability_id=CREATE_CAPABILITY,
                llm_name="fixture_project_create", description="Local staged file creation fixture.",
                input_schema=CreateText.model_json_schema(), output_schema={"type":"object"},
                side_effect=CapabilitySideEffect.WRITE), handler=self),)

        def execute(self, arguments, context):
            staged = CreateText.model_validate(arguments)
            contexts.append((context, staged))
            issuer.project = host._catalog.state.projects[issuer.project.project_id]
            issuer.skill = proof.skill
            issuer.grant_revision = proof.registration_revision
            issuer.enable()
            @contextmanager
            def guard(receipt, ref, path, content):
                assert (ref, path, content) == (staged.grant_ref, staged.path, staged.content)
                governance.set_beichen_core_enabled(path != "revoked.txt")
                @contextmanager
                def native_core(owner, ws, request):
                    assert (owner, ws, request.principal, request.permission) == (
                        "local-person", "workspace", BEICHEN_SOFTWARE_PRINCIPAL, HardPermission.WORKSPACE_WRITE)
                    with governance.transaction():
                        yield policy.authorize_effect(request)
                with hold_project_skill_create(app, context, registration=proof, staged=staged, hold_native_core=native_core):
                    yield
            issuer.files._hold_create = guard
            if staged.path == "revoked.txt":
                with pytest.raises(ValueError):
                    issuer.create(rw, staged.path, staged.content)
                assert not (writable / staged.path).exists()
                return {"created":False}
            return issuer.create(rw, staged.path, staged.content)
    monkeypatch.setattr(graph.registry, "_providers", (*graph.registry._providers, reader,
        *((LocalWriter(),) if local_commit else ())))
    if local_commit:
        from core.beichen_hub.capabilities import packages
        original_package = packages.package_id_for_capability
        monkeypatch.setattr(packages, "package_id_for_capability",
                            lambda uid: original_package(reader.provider_id if uid == CREATE_CAPABILITY else uid))
    graph.registry.reload()
    with pytest.raises(HubRuntimeError):
        reader.execute({"action":"roots"}, graph.context())

    class Model(_StandardGateway):
        def invoke(self, request, *, run_id, invocation_id, cancellation_check):
            if self.parent is None or run_id == self.parent:
                return super().invoke(request, run_id=run_id, invocation_id=invocation_id, cancellation_check=cancellation_check)
            self.steps[run_id] += 1
            step = self.steps[run_id]
            tool = "beichen_project_skill_files"
            if step == 1:
                output = _calls(("beichen_describe_capability", {"name":reader.provider_id}))
            elif step == 2:
                output = _calls((tool, {"action":"roots"}))
            elif step == 3:
                result = next(r for r in reversed(graph.recorder.results) if r.llm_name == tool)
                assert {"grant_ref":readonly, "access":"read"} in result.output["roots"]
                output = _calls((tool, {"action":"read", "grant_ref":readonly, "path":"notes.txt"}))
            elif local_commit and step == 4:
                output = _calls(("beichen_describe_capability", {"name":CREATE_CAPABILITY}))
            elif local_commit and step in (5, 6):
                output = _calls(("fixture_project_create", {"action":"create","grant_ref":rw,
                    "path":"revoked.txt" if step == 5 else "published.txt","content":"bound child"}))
            else:
                result = next(r for r in reversed(graph.recorder.results) if r.llm_name == tool)
                assert result.output["content"] == "source"
                output = ChatOutput(items=[TextOutputItem(text='{"result":"42"}')])
            now = utc_now()
            event = LLMEvent(event_type=EventType.TASK_COMPLETED, task_id=f"read:{run_id}:{step}",
                request_id=request.request_id, trace_id=run_id, route=request.route, operation=Operation.CHAT,
                sequence=1, attempt=1, data=output.to_event_data(), timing={"submitted_at":now,"started_at":now,"completed_at":now},
                usage={"input_tokens":40,"output_tokens":10,"total_tokens":50})
            return LLMInvocationResult(run_id=run_id, invocation_id=invocation_id, llm_task_id=event.task_id,
                request_id=event.request_id, outcome=LLMInvocationOutcome.COMPLETED, terminal_event=event, events=[event])

    model = Model(graph, head.definition)
    runner = AgentRunner(prompt_manager=PromptManager(persona_store=graph.persona, tool_navigation_provider=graph.registry,
        sequence_protocol_provider=graph.protocols, disclosure_repository=graph.state.capability_disclosures), gateway=model,
        capability_executor=graph.executor, recorder=graph.recorder, session_repository=graph.state.agent_sessions,
        budget_controller=graph.budget, config=AgentConfig(max_model_invocations=12, max_active_seconds=30),
        model_invocation_timeout_seconds=2, default_tool_timeout_seconds=5, allow_legacy_unprojected_input=True,
        allow_legacy_event_model_route=True)
    runtime = BeichenHubRuntime(processor=runner, repository=graph.state.run_repository,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005), recorder=graph.recorder,
        logical_work_threads=graph.state.logical_work_threads,
        terminal_run_observer=graph.state.logical_work_threads.settle_managed_child_run_if_terminal)
    graph.box["runtime"] = runtime
    runtime.start()
    event = _failure_event().model_copy(update={"execution":graph.event.execution}) if local_commit else graph.event
    submitted = runtime.submit_event(event)
    assert _wait_graph_terminal(graph.state, submitted.run_id) == HubRunStatus.COMPLETED, (graph.recorder.errors,
        [(r.llm_name,r.error_code,r.error_message) for r in graph.recorder.results])
    child, = graph.state.run_repository.get(submitted.run_id).managed_child_run_ids
    assert model.steps[child] == (7 if local_commit else 4)
    if local_commit:
        assert (writable / "published.txt").read_text() == "bound child"
        old, staged = contexts[-1]
        with pytest.raises(ValueError), hold_project_skill_create(app, old, registration=proof, staged=staged,
                hold_native_core=lambda *_: pytest.fail("finished child reached governance")):
            pytest.fail("finished child published")
