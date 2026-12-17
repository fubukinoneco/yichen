"""Private Sequence project resource and cold-owner witnesses."""
from __future__ import annotations

from threading import Event

import pytest

from core.beichen_hub import AgentConfig, AgentRunner, BeichenHubRuntime, HubRunStatus, HubRuntimeConfig, PromptManager
from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.sequence_protocol.material_execution import material_execution_ref
from core.beichen_hub.sequence_protocol.package_archive import archive_bytes
from core.beichen_hub.sequence_protocol.project_bound_skills import ProjectSkillDisclosure
from tests.beichen_hub.runtime_factories import message_event
from tests.beichen_hub.test_sequence_owned_async import _wait_graph_terminal, graph  # noqa: F401
from tests.beichen_hub.test_standard_skill_integration import _skill_files, _StandardGateway
from tests.conversation_framework.test_project_bound_skills import (  # noqa: F401
    OWNER, SUBJECT, WORKSPACE, live, local_event, mutation, native, project,
)
from tests.conversation_framework.test_project_plugin_native_phases import frame


def test_exact_beichen_project_child_reads_without_a_generic_material_address(project, graph, monkeypatch):
    project.source.write_bytes(archive_bytes(_skill_files()))
    assert frame(project.host, "plugin.skill.add", mutation(project))["status"] == "committed"
    bound, = live(project).project_plugin.archive_skills
    package = bound.registration.skill.package_id
    head = graph.tools.read_current_owned_head(package, ToolBindingKind.SKILL)
    assert head.registration_id == bound.registration.registration_id
    with pytest.raises(ValueError, match="accepted project binding"):
        material_execution_ref(head.definition, head.manifest)

    disclosure = ProjectSkillDisclosure(project.owner, None)
    monkeypatch.setattr(graph.registry._providers[0], "_scoped_disclosure", disclosure)
    graph.registry.reload()
    monkeypatch.setattr(graph.skill, "_current_use",
                        lambda definition, context: project.owner.allow_managed_use(
                            definition, context, graph.skill.service))
    trusted = local_event()
    source = dict(adapter=trusted.source.adapter, instance_id=trusted.source.instance_id,
                  module_id=trusted.source.module_id, metadata=trusted.source.metadata)
    event = message_event("project-skill-actual-child", actor_id=SUBJECT, session_id=trusted.session.session_id)
    event = event.model_copy(update={"source": event.source.model_copy(update=source),
                                    "direct_user_interaction": True})
    assert project.owner.allowed_beichen([package], event) == {package}
    assert not project.owner.allowed_beichen([package], local_event(owner_id="wrong-owner"))
    assert not project.owner.allowed_beichen([package], local_event(workspace_id="wrong-workspace"))
    assert not project.owner.allowed_beichen([package], local_event(principal_id="wrong-subject"))

    gateway = _StandardGateway(graph, head.definition)
    runner = AgentRunner(prompt_manager=PromptManager(persona_store=graph.persona,
        tool_navigation_provider=graph.registry, sequence_protocol_provider=graph.protocols,
        disclosure_repository=graph.state.capability_disclosures, scoped_disclosure=disclosure),
        gateway=gateway, capability_executor=graph.executor, recorder=graph.recorder,
        session_repository=graph.state.agent_sessions, budget_controller=graph.budget,
        config=AgentConfig(max_model_invocations=12, max_active_seconds=30),
        model_invocation_timeout_seconds=2, default_tool_timeout_seconds=5,
        allow_legacy_unprojected_input=True, allow_legacy_event_model_route=True)
    runtime = BeichenHubRuntime(processor=runner, repository=graph.state.run_repository,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005), recorder=graph.recorder,
        logical_work_threads=graph.state.logical_work_threads,
        terminal_run_observer=graph.state.logical_work_threads.settle_managed_child_run_if_terminal)
    graph.box["runtime"] = runtime
    runtime.start()
    run_id = runtime.submit_event(event).run_id
    status = _wait_graph_terminal(graph.state, run_id)
    reads = [result for result in graph.recorder.results if result.llm_name == "beichen_sequence_read_skill_resource"]
    assert status == HubRunStatus.COMPLETED, [(r.status, r.error_code, r.error_message) for r in reads]
    child_id, = graph.state.run_repository.get(run_id).managed_child_run_ids
    child = graph.state.run_repository.get(child_id).managed_child_binding
    assert child.request.skill_candidate_id == head.candidate_id
    read, = reads
    assert read.run_id == child_id and read.output["text"] == "Use the known result 42.\n"
    assert gateway.steps == {run_id: 4, child_id: 3}
