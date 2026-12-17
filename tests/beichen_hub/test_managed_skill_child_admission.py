from __future__ import annotations

from collections import Counter
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    BeichenApplication,
    HubRunStatus,
    HubRuntimeError,
    HubRuntimeConfig,
    LLMCoreMaintenanceConfig,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.connectors.napcat import NapCatQQConnector
from core.beichen_hub.connectors.native import bind_native_expression_reply
from core.beichen_hub.contracts import (
    LLMInvocationOutcome,
    LLMInvocationResult,
    MessagePayload,
    TextContentPart,
    new_event_id,
    new_execution_id,
    new_invocation_id,
    utc_now,
)
from core.beichen_hub.contracts.managed_child import ManagedChildBinding
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.framework_pdi import admission_ack_for
from core.beichen_hub.information_control.repository import INFORMATION_STATE_CONFLICT
from core.beichen_hub.information_control.state import InformationRecordStatus
from core.beichen_hub.managed_child import terminal_receipt_for_record
from core.beichen_hub.native_frontend import NativeFrontendAdapter
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import _prepare_llm_config
from core.llm_core import ChatOutput, EventType, LLMEvent, Operation, TextOutputItem
from tests.conftest import install_test_placeholder_adapter
from tests.conversation_framework.test_project_bound_skills import (
    OWNER, SUBJECT, WORKSPACE, frame, live, mutation, native, project, standard_zip,
)

from .test_framework_pdi_ack_recovery import frozen_event
from .test_managed_skill_children import _calls, _request, _wait_terminal
from .test_sidecar_application import _pin_test_primary_chat, resource_fixture


@pytest.fixture
def graph(tmp_path, native, monkeypatch):
    install_test_placeholder_adapter(monkeypatch)
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    app = BeichenApplication(
        project_root=roots.data_root,
        resource_root=roots.resource_root,
        core_config_dir=_prepare_llm_config(roots),
        hub_config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.01),
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
        project_skill_catalog=native[0].root,
        project_skill_owner_person=OWNER,
    )
    app.start()
    try:
        yield SimpleNamespace(app=app, state=app.runtime_state, tools=app.tool_package_author,
                              protocols=app.sequence_protocols, registry=app.capability_registry)
    finally:
        app.stop()


class _ReadSkillModel:
    """Only the model is scripted; the actual tool owner reads the project file."""

    def __init__(self, skill, results):
        self.skill = skill
        self.results = results
        self.parent_run = None
        self.steps = Counter()

    def invoke(self, request, *, run_id, invocation_id, **_kwargs):
        self.parent_run = self.parent_run or run_id
        self.steps[run_id] += 1
        step = self.steps[run_id]
        if run_id == self.parent_run:
            if step == 1:
                output = _calls(("beichen_describe_capability", {"name": self.skill.package_id}))
            elif step == 2:
                output = _calls((self.skill.llm_name, {"input": {"request": "Read the project notes."}}))
            elif step == 3:
                prior = next(result for result in self.results if result.llm_name == self.skill.llm_name)
                assert any("managed-terminal:" in (part.text or "")
                           for message in request.input.messages for part in message.content)
                output = _calls((self.skill.llm_name, {"resume_invocation_id": prior.output["protocol_invocation_id"]}))
            else:
                assert step == 4
                output = ChatOutput(items=[TextOutputItem(text="Project notes read.")])
        elif step == 1:
            output = _calls(("beichen_describe_capability", {"name": "beichen.sequence.read_skill_resource"}))
        elif step == 2:
            output = _calls(("beichen_sequence_read_skill_resource", {"path": "references/notes.md"}))
        else:
            assert step == 3
            read = next(result for result in self.results if result.llm_name == "beichen_sequence_read_skill_resource")
            assert read.output["text"] == "Only the accepted project may read this.\n"
            output = ChatOutput(items=[TextOutputItem(text='{"result":"notes read"}')])
        now = utc_now()
        completed = LLMEvent(
            event_type=EventType.TASK_COMPLETED, task_id=f"fixture:{run_id}:{step}",
            request_id=request.request_id, trace_id=run_id, route=request.route, operation=Operation.CHAT,
            sequence=1, attempt=1, data=output.to_event_data(),
            timing={"submitted_at": now, "started_at": now, "completed_at": now},
            usage={"input_tokens": 40, "output_tokens": 10, "total_tokens": 50},
        )
        return LLMInvocationResult(
            run_id=run_id, invocation_id=invocation_id, llm_task_id=completed.task_id,
            request_id=completed.request_id, outcome=LLMInvocationOutcome.COMPLETED,
            terminal_event=completed, events=[completed],
        )


def test_native_owned_skill_child_claims_distinct_information_and_resumes_parent(project, graph, monkeypatch):
    app = graph.app
    project.source.write_bytes(standard_zip("managed-child-admission"))
    assert frame(project.host, "plugin.skill.add", mutation(project))["status"] == "committed"
    attached, = live(project).project_plugin.archive_skills
    skill = app.tool_package_author.read_current_owned_head(attached.registration.skill.package_id, ToolBindingKind.SKILL)
    results, original_events = [], []
    record_result = app.xingshi_graph.recorder.record_tool_execution_result

    def record_tool_result(result, **kwargs):
        record_result(result, **kwargs)
        results.append(result)

    def submit(event):
        original_events.append(event.model_dump(mode="json"))
        return app.runtime.submit_event(bind_native_expression_reply(event))

    model = _ReadSkillModel(skill.definition, results)
    monkeypatch.setattr(app.xingshi_graph.recorder, "record_tool_execution_result", record_tool_result)
    monkeypatch.setattr(app.agent_runner, "_gateway", model)
    result = NativeFrontendAdapter(app, event_submitter=submit).submit_message(
        text="Read the project notes.", channel_id="local_test", model_id="local_all",
        session_id="fixture-session", workspace_id=WORKSPACE, actor_id=OWNER,
        external_event_id="fixture-local-native-skill", work_mode_id=None,
        trusted_host_scope={
            "owner_id": OWNER, "principal_id": SUBJECT, "workspace_id": WORKSPACE,
            "desktop_session_id": "fixture-session", "desktop_worker_generation": 1,
        },
    )
    state = app.runtime_state
    parent_id = result["run_id"]
    assert result["accepted"] and not result["duplicate"]
    assert _wait_terminal(state, parent_id) == HubRunStatus.COMPLETED
    parent = state.run_repository.get(parent_id)
    child_id, = parent.managed_child_run_ids
    child = state.run_repository.get(child_id)
    parent_event, child_event = parent.root_event, child.root_event
    parent_info = state.information_control.query(event_id=parent_event.event_id)
    child_info = state.information_control.query(event_id=child_event.event_id)

    assert parent_event.metadata == original_events[0]["metadata"]
    assert child_event.metadata == {**parent_event.metadata, "standard_information": {
        **parent_event.metadata["standard_information"], "information_id": child_event.event_id,
    }}
    assert child.scheduling_key == child.managed_child_binding.correlation_id != parent.scheduling_key
    assert child_info.idempotency_key == child_event.deduplication_key != parent_info.idempotency_key
    assert child_info.information_id == child_event.event_id != parent_info.information_id
    assert child_info.run_id == child_id and parent_info.run_id == parent_id
    assert parent_info.status == child_info.status == InformationRecordStatus.JOURNALED
    assert child_info.path_key == parent_info.path_key
    assert child_info.channel_information.source_proof == parent_info.channel_information.source_proof
    assert child_event.source == parent_event.source and child_event.actor == parent_event.actor
    assert child_event.session == parent_event.session and child_event.execution == parent_event.execution
    assert child_event.reply_target is None and not child_event.direct_user_interaction
    assert child.admission_ack_classified and child.admission_ack_key is None
    assert not app.runtime.inspect_run_responses(child_id)
    receipt = terminal_receipt_for_record(child)
    assert receipt.outcome == "completed" and receipt.output == {"result": "notes read"}
    assert model.steps == {parent_id: 4, child_id: 3}


@pytest.fixture
def state(tmp_path):
    runtime_state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path)))
    runtime_state.start()
    runtime_state.run_repository.configure_admission_acknowledgements(admission_ack_for)
    try:
        yield runtime_state
    finally:
        runtime_state.stop()


def _register_parent_and_build_child(state, event):
    repo = state.run_repository
    parent = repo.register_event(
        event, scheduling_key=scheduling_key_for_event(event), confirmation_policy=SameActorConfirmationPolicy(),
    )
    claimed = repo.claim_for_execution(parent.run_id, generation=1, lease_id="parent-lease")
    binding = ManagedChildBinding(
        request=_request(), correlation_id="managed-child:fixture", parent_run_id=parent.run_id,
        parent_invocation_id=new_invocation_id(), parent_execution_id=new_execution_id(),
        admitted_generation=1, budget_owner_run_id=parent.run_id,
    )
    child = event.model_copy(update={
        "event_id": new_event_id(), "deduplication_key": binding.correlation_id,
        "reply_target": None, "direct_user_interaction": False,
    })
    return claimed, binding, child


def _register_child(state, child, binding):
    return state.run_repository.register_managed_child_event(
        child, scheduling_key=binding.correlation_id, confirmation_policy=SameActorConfirmationPolicy(), binding=binding,
    )


def _assert_no_child_admission(state, parent, parent_info, attempted_child):
    assert state.run_repository.get(parent.state.run_id) == parent
    assert state.information_control.query(event_id=parent.root_event.event_id) == parent_info
    assert state.run_repository.find_by_deduplication_key(attempted_child.deduplication_key) is None
    assert state.information_control.query(event_id=attempted_child.event_id) is None
    assert state._database.read_one("SELECT count(*) FROM runs")[0] == 1
    assert state._database.read_one("SELECT count(*) FROM inbound_events")[0] == 1


def test_inherited_qq_information_id_rolls_back_conflict_and_parent_link(state):
    connector = NapCatQQConnector()
    info = connector.information_from_onebot_event({
        "post_type": "message", "message_type": "private", "message_id": 44,
        "user_id": 20002, "self_id": 30003, "sender": {"user_id": 20002, "nickname": "Fixture"},
        "message": [{"type": "text", "data": {"text": "Original QQ message"}}],
    }, channel_id="fixture", model_id="fixture")
    event = connector.bridge.to_inbound_event(info)
    parent, binding, child = _register_parent_and_build_child(state, event)
    parent_info = state.information_control.query(event_id=event.event_id)
    attempted_child = child.model_copy(update={
        "payload": MessagePayload(content=[TextContentPart(text="Independent Skill input")]),
    })

    # Reconstruct the old error: a different message appears to own the original QQ information ID.
    with pytest.raises(HubRuntimeError) as caught:
        _register_child(state, attempted_child, binding)
    assert caught.value.code == INFORMATION_STATE_CONFLICT
    _assert_no_child_admission(state, parent, parent_info, attempted_child)


@pytest.mark.parametrize("copy_original_payload", [False, True], ids=["synthetic-body", "original-ack-proof"])
def test_managed_child_cannot_use_or_acknowledge_original_pdi_delivery(state, copy_original_payload):
    event = frozen_event()
    parent, binding, child = _register_parent_and_build_child(state, event)
    parent_info = state.information_control.query(event_id=event.event_id)
    assert parent.admission_ack_key == admission_ack_for(event) and parent.admission_ack_key is not None
    update = {"metadata": {**child.metadata, "standard_information": {
        **child.metadata["standard_information"], "information_id": child.event_id,
    }}}
    if not copy_original_payload:
        update["payload"] = MessagePayload(content=[TextContentPart(text="Independent Skill input")])
    attempted_child = child.model_copy(update=update)

    with pytest.raises(ValueError, match="cannot acknowledge" if copy_original_payload else "framework.pdi_scope_invalid"):
        _register_child(state, attempted_child, binding)
    _assert_no_child_admission(state, parent, parent_info, attempted_child)
    pending = state.run_repository.list_pending_admission_acknowledgements(scope_key=parent.admission_ack_key.scope_key)
    assert [record.state.run_id for record in pending.records] == [parent.state.run_id]
