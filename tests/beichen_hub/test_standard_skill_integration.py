"""Standard Skill import, real owner execution, and current projection contracts."""
from __future__ import annotations

import base64
from collections import Counter
import io
import json
import stat
from threading import Event, RLock
from types import SimpleNamespace
from urllib.error import HTTPError
from urllib.parse import urlencode
import zipfile

import pytest

from core.beichen_hub import (
    AgentConfig, AgentRunner, BeichenApplication, BeichenHubRuntime, HubRunStatus, HubRuntimeConfig,
    LLMCoreMaintenanceConfig, PromptManager,
)
from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference,
    LLMInvocationOutcome, LLMInvocationResult, ToolExecutionStatus, utc_now,
)
from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget
from core.beichen_hub.sequence_protocol.guidance_reader import StandardGuidanceReader
from core.beichen_hub.sequence_protocol.official_skills import read_official_skill
from core.beichen_hub.sequence_protocol.package_archive import archive_bytes, read_archive
from core.beichen_hub.sequence_protocol.resource_frontend import NativeSequenceResources
from core.beichen_hub.sequence_protocol.shared_mcp_broker import SharedMcpBroker
from core.beichen_hub.sequence_protocol.shared_skill_materials import SharedSkillMaterials
from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill
from core.beichen_hub.sidecar_protocol import SidecarHostGateway
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.schedule_tools import GUIDE_DESCRIPTOR_REF
from core.shared.note_skill_contract import NOTE_SKILL_ID, NOTE_TOOLS_GROUP
from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GUIDE_ID, WORKBENCH_SCHEDULE_GROUP
from core.llm_core import ChatOutput, EventType, LLMEvent, Operation, TextOutputItem, TimingInfo, UsageInfo

from .sequence_package_fixtures import empty_core_config
from .test_managed_skill_children import _calls
from .test_sequence_owned_async import graph, _wait_graph_terminal  # noqa: F401
from .test_sequence_package_frontend import TOKEN, request
from .test_sequence_public_author_lifecycle import _invoke


def _skill_files(body="Return the requested result after reading references/rule.md.", *, flow=False):
    graph_field = "  yichen-flow: flow.json\n" if flow else ""
    files = {"foreign-demo/SKILL.md": ("---\nname: foreign-demo\ndescription: A plain foreign package\n"
        f"metadata:\n  version: 'upstream-v1'\n{graph_field}allowed-tools: 'Bash(*)'\n---\n{body}\n").encode(),
        "foreign-demo/references/rule.md": b"Use the known result 42.\n",
        "foreign-demo/assets/input.bin": b"\x00\xffbinary data",
        "foreign-demo/scripts/never-run.py": b"raise SystemExit('not invoked')\n"}
    if flow:
        files["foreign-demo/flow.json"] = b'{"schema_version":1,"nodes":[{"id":"a","type":"output","title":"Example"}],"edges":[]}'
    return files


def _with_current_archive(graph, data):
    attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename="foreign-demo.zip",
        size_bytes=len(data), locators=[AttachmentLocator(kind=AttachmentLocatorKind.BASE64,
        value=base64.b64encode(data).decode("ascii"))])
    attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [*graph.event.payload.content, AttachmentContentPart(attachment=attachment)]})})
    return {"attachment_id": attachment.attachment_id}, graph.context(attached)


def _import(graph, files):
    arguments, context = _with_current_archive(graph, archive_bytes(files))
    return graph.call("beichen_tools_import_package", arguments, context).output


def test_plain_standard_import_register_update_preserves_bytes_and_cas(graph):
    files = _skill_files()
    imported = _import(graph, files)
    assert imported["content_complete"] and not imported["registered"] and not imported["auto_registered"]
    assert graph.tools.registered_candidate(imported["package_id"]) is None
    definition, manifest, raw = load_tool_candidate(graph.tools.store, imported["candidate_id"])
    skill = read_owned_standard_skill(definition, raw)
    assert imported["version"] == definition.binding.version == skill.tree_hash
    assert definition.version != skill.metadata["metadata"]["version"]
    assert skill.graph()["status"] == "absent"
    assert files == {"foreign-demo/" + entry.path: skill.resource(entry.path) for entry in skill.manifest}
    inspection = graph.call("beichen_tools_inspect_package", {"candidate_id": imported["candidate_id"]}).output
    assert inspection["binding_preparation"]["owner_pin"]["material_count"] == len(files)
    assert graph.call("beichen_tools_validate_package", {"candidate_id": imported["candidate_id"]}).output["valid"]
    first = graph.call("beichen_tools_register_package", {"candidate_id": imported["candidate_id"]}).output
    assert first["catalog_loaded"] and first["revision"] == 1
    new = _import(graph, _skill_files("Updated instructions.", flow=True))
    assert new["package_id"] == first["package_id"] and new["version"] != first["version"]
    refused = _invoke(graph, "beichen_tools_register_package", {"candidate_id": new["candidate_id"]})
    assert refused.status != ToolExecutionStatus.SUCCEEDED
    assert graph.tools.registered_candidate(first["package_id"]) == first["candidate_id"]
    assert graph.call("beichen_tools_register_package", {"candidate_id": new["candidate_id"],
        "expected_revision": first["revision"]}).output["revision"] == 2
    assert load_tool_candidate(graph.tools.store, first["candidate_id"]) == (definition, manifest, raw)
    current = graph.tools.read_current_owned_head(first["package_id"], definition.binding.kind)
    assert current.candidate_id == new["candidate_id"]
    assert read_owned_standard_skill(current.definition, current.materials).graph()["status"] == "available"


@pytest.mark.parametrize("alias", ["case", "link", "two-roots", "invalid-frontmatter"])
def test_malformed_standard_inputs_leave_neither_candidate_nor_head(graph, alias):
    files = _skill_files()
    if alias == "case":
        files["foreign-demo/skill.md"] = b"other"
    elif alias == "two-roots":
        files["other/SKILL.md"] = files["foreign-demo/SKILL.md"]
    elif alias == "invalid-frontmatter":
        files["foreign-demo/SKILL.md"] = b"---\nname: other\ndescription: no\n---\n"
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        for path, content in files.items():
            archive.writestr(path, content)
        if alias == "link":
            link = zipfile.ZipInfo("foreign-demo/ref.md")
            link.create_system = 3
            link.external_attr = (stat.S_IFLNK | 0o777) << 16
            archive.writestr(link, "../../outside")
    arguments, context = _with_current_archive(graph, stream.getvalue())
    result = _invoke(graph, "beichen_tools_import_package", arguments, context)
    assert result.status != ToolExecutionStatus.SUCCEEDED
    assert not list(graph.tools.store.root.glob("tool_*"))
    assert graph.tools.load() == ()


class _StandardGateway:
    def __init__(self, graph, definition):
        self.graph, self.definition, self.parent, self.steps = graph, definition, None, Counter()

    def invoke(self, request, *, run_id, invocation_id, cancellation_check):
        self.parent = self.parent or run_id
        self.steps[run_id] += 1
        step = self.steps[run_id]
        name = self.definition.llm_name
        resource = "beichen_sequence_read_skill_resource"
        describe = "beichen_describe_capability"
        if run_id == self.parent:
            if step == 1:
                output = _calls((describe, {"name": self.definition.package_id}))
            elif step == 2:
                output = _calls((name, {"input": {"request": "Find the result."}}))
            elif step == 3:
                prior = next(item for item in reversed(self.graph.recorder.results) if item.llm_name == name)
                assert prior.protocol_continuation is not None
                output = _calls((name, {"resume_invocation_id": prior.output["protocol_invocation_id"]}))
            else:
                prior = next(item for item in reversed(self.graph.recorder.results) if item.llm_name == name)
                assert prior.output["output"] == {"result": "42"}
                output = ChatOutput(items=[TextOutputItem(text="done")])
        else:
            if step == 1:
                body = "\n".join(part.text or "" for message in request.input.messages for part in message.content)
                assert "after reading references/rule.md" in body and resource in body
                assert "Use the known result 42" not in body and "Bash(*)" not in body and "not invoked" not in body
                output = _calls((describe, {"name": "beichen.sequence.read_skill_resource"}))
            elif step == 2:
                output = _calls((resource, {"path": "references/rule.md"}))
            else:
                evidence = next(item for item in reversed(self.graph.recorder.results) if item.llm_name == resource)
                assert evidence.output["text"] == "Use the known result 42.\n"
                output = ChatOutput(items=[TextOutputItem(text='{"result":"42"}')])
        now = utc_now()
        event = LLMEvent(event_type=EventType.TASK_COMPLETED, task_id=f"skill-test:{run_id}:{step}",
            request_id=request.request_id, trace_id=run_id, route=request.route, operation=Operation.CHAT, sequence=1,
            attempt=1, data=output.to_event_data(), usage=UsageInfo(input_tokens=40, output_tokens=10, total_tokens=50),
            timing=TimingInfo(submitted_at=now, started_at=now, completed_at=now))
        return LLMInvocationResult(run_id=run_id, invocation_id=invocation_id, llm_task_id=event.task_id,
            request_id=event.request_id, outcome=LLMInvocationOutcome.COMPLETED, terminal_event=event, events=[event])


def test_graphless_standard_skill_runs_in_one_original_child_and_reads_only_on_demand(graph):
    imported = _import(graph, _skill_files())
    graph.call("beichen_tools_register_package", {"candidate_id": imported["candidate_id"]})
    definition, _, _ = load_tool_candidate(graph.tools.store, imported["candidate_id"])
    unavailable = _invoke(graph, "beichen_sequence_read_skill_resource", {"path": "references/rule.md"})
    assert unavailable.status != ToolExecutionStatus.SUCCEEDED and "Use the known result" not in str(unavailable)
    gateway = _StandardGateway(graph, definition)
    runner = AgentRunner(prompt_manager=PromptManager(persona_store=graph.persona, tool_navigation_provider=graph.registry,
        sequence_protocol_provider=graph.protocols, disclosure_repository=graph.state.capability_disclosures), gateway=gateway,
        capability_executor=graph.executor, recorder=graph.recorder, session_repository=graph.state.agent_sessions,
        budget_controller=graph.budget, config=AgentConfig(max_model_invocations=12, max_active_seconds=30),
        model_invocation_timeout_seconds=2, default_tool_timeout_seconds=5,
        allow_legacy_unprojected_input=True, allow_legacy_event_model_route=True)
    runtime = BeichenHubRuntime(processor=runner, repository=graph.state.run_repository,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005), recorder=graph.recorder,
        logical_work_threads=graph.state.logical_work_threads,
        terminal_run_observer=graph.state.logical_work_threads.settle_managed_child_run_if_terminal)
    graph.box["runtime"] = runtime
    runtime.start()
    submitted = runtime.submit_event(graph.event)
    assert _wait_graph_terminal(graph.state, submitted.run_id) == HubRunStatus.COMPLETED, graph.recorder.errors
    child_id, = graph.state.run_repository.get(submitted.run_id).managed_child_run_ids
    binding = graph.state.run_repository.get(child_id).managed_child_binding
    assert binding.request.skill_candidate_id == imported["candidate_id"]
    assert binding.request.materials == {}
    assert gateway.steps == {submitted.run_id: 4, child_id: 3}


def test_real_loopback_official_skill_projection_has_exact_passive_views(tmp_path):
    app = BeichenApplication(project_root=tmp_path, core_config_dir=empty_core_config(tmp_path),
                            maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    frontend = app.create_native_frontend(port=0, access_token=TOKEN)
    app.start()
    frontend.start()
    try:
        with request(frontend.url + "/api/sequence/resources") as response:
            page = json.load(response)
        assert set(page["views"]) == {"tools", "mcp", "skills"}
        assert page["summary"]["counts"]["skills"] == len(page["views"]["skills"]) == 7
        assert len(page["snapshot_hash"]) == 64 and page["summary"]["count_scope"] == "visible_projection"
        current = NativeSequenceResources(app)
        for row in page["views"]["skills"]:
            identity = row["identity"]
            query = "?" + urlencode({**identity, "expected": page["snapshot_hash"]})
            with request(frontend.url + "/api/sequence/skill" + query) as response:
                detail = json.load(response)
            assert detail["identity"] == identity and detail["graph"]["display_only"]
            assert set(detail["graph"]["nodes"][0]) == {"id", "type", "title"}
            protocol = app.sequence_protocols.get(identity["ref_id"])
            assert detail["content_pin"] == app.sequence_protocols.pin(protocol).definition_hash
            skill_name, skill = read_official_skill(protocol)
            assert {file["path"] for file in detail["files"]} == {"SKILL.md", "flow.json"}
            for file in detail["files"]:
                selection = {"identity": identity, "content_pin": detail["content_pin"],
                             "ordinal": file["ordinal"], "sha256": file["sha256"]}
                assert current.reveal_locator(selection) == {
                    "root_kind": "official", "relative_path": f"{skill_name}/{file['path']}",
                    "size_bytes": file["size"], "sha256": file["sha256"],
                }
                with pytest.raises(ValueError):
                    current.reveal_locator({**selection, "sha256": "1" * 64})
                with pytest.raises(ValueError):
                    current.reveal_locator({**selection, "path": "C:/outside"})
            archive_query = "?" + urlencode({**identity, "content_pin": detail["content_pin"]})
            with request(frontend.url + "/api/sequence/skill/package" + archive_query) as response:
                assert response.headers["Content-Disposition"] == f'attachment; filename="{skill_name}.zip"'
                assert read_archive(response.read()) == {f"{skill_name}/{item.path}": skill.resource(item.path) for item in skill.manifest}
            with pytest.raises(HTTPError) as error:
                request(frontend.url + "/api/sequence/skill" + query, token="wrong")
            assert error.value.code == 401
        projected = current.page_for_monitoring("workbench")
        assert {item["identity"]["ref_id"] for item in projected["views"]["skills"]} == {
            "beichen.data_chart.design", "beichen.media.reading", NOTE_SKILL_ID, "yichen.workbench.use_guide"}
        notes_tools = [row for row in page["views"]["tools"] if NOTE_TOOLS_GROUP in row["group_ids"]]
        assert {row["identity"]["ref_id"] for row in notes_tools} == {
            "beichen.notes.inspect", "beichen.notes.convert", "beichen.notes.read_page", "beichen.notes.export",
            "beichen.notes.get_default", "beichen.notes.set_default"}
        materials = SharedSkillMaterials(app)
        scope = {"owner_person_id": "person-a", "subject_id": "native-a", "workspace_id": "workspace-a",
                 "identity_epoch": "login-a", "workbench_worker": "workbench:1", "call_id": "call_" + "1" * 32}
        def material(action, **payload):
            return materials.handle("skill_" + action, {"scope": scope, **payload}, Event())

        offers = material("offer")["offers"]
        assert {row["pin"]["package_id"] for row in offers} == {
            row["identity"]["ref_id"] for row in projected["views"]["skills"]} - {NOTE_SKILL_ID}
        guide = next(row for row in offers if row["pin"]["package_id"] == WORKBENCH_CONTROL_GUIDE_ID)
        protocol = app.sequence_protocols.get(WORKBENCH_CONTROL_GUIDE_ID)
        _, guide_package = read_official_skill(protocol)
        assert guide["pin"]["version"] == protocol.version
        assert guide_package.body not in json.dumps(guide, ensure_ascii=False)
        request_body = {"pin": guide["pin"], "revision": guide["revision"], "child_execution_id": "child-" + "b" * 32}
        assert material("activate", **request_body)["material"] == guide_package.body
        for path in ("flow.json", "SKILL.md", "../other/SKILL.md"):
            assert material("read", **request_body, path=path, start_line=1) == {"state": "unavailable"}
        for wrong in ({"version": "stale"}, {"content_pin": "0" * 64}):
            assert material("check", pin={**guide["pin"], **wrong}) == {"state": "unavailable"}
        conversation_scope = {key: value for key, value in scope.items() if key != "call_id"}
        conversation_scope.update(project_id="d" * 32, conversation_id="e" * 32, owner_epoch=0)
        conversation_offers = materials.handle("skill_offer", {"scope": conversation_scope}, Event())["offers"]
        assert [offer["pin"]["package_id"] for offer in conversation_offers] == [NOTE_SKILL_ID]
        notes, = conversation_offers
        note_arguments = {"scope": conversation_scope, "pin": notes["pin"]}
        assert material("check", pin=notes["pin"]) == {"state": "unavailable"}
        assert materials.handle("skill_check", note_arguments, Event())["revision"] == notes["revision"]
        note_activation = {**note_arguments, "revision": notes["revision"],
                           "child_execution_id": "interactive-" + "a" * 32}
        note_result = materials.handle("skill_activate", note_activation, Event())
        _, note_package = read_official_skill(app.sequence_protocols.get(NOTE_SKILL_ID))
        assert note_result["material"] == note_package.body
        assert all(mark in note_result["material"] for mark in ("模型视觉路径", "beichen.notes.read_page", "runs: []"))
        assert materials.handle("skill_activate", {**note_activation, "child_execution_id": "child-" + "a" * 32},
                                Event()) == {"state": "unavailable"}
        assert materials.handle("skill_check", {"scope": conversation_scope, "pin": guide["pin"]}, Event()) == {
            "state": "unavailable"}
        access = app.sequence_resources_access
        schedule = CallerAccessTarget(kind="tool_group", id=WORKBENCH_SCHEDULE_GROUP)
        broker = SharedMcpBroker(app, SidecarHostGateway(), native_owner_person=conversation_scope["owner_person_id"])

        def schedule_access():
            return broker.handle("mcp_offer", {"workbench_control": {"scope": conversation_scope, "resource": "schedule"}})

        def edit_schedule_switch(operation_id, *, beichen, workbench):
            access.set_flags(operation_id=operation_id, actor_id="test-owner", caller="native_admin", target=schedule,
                flags={"beichen": beichen, "workbench": workbench}, expected_revision=access.inspect(schedule).revision,
                authorize=lambda *_: True)

        try:
            workbench_read = StandardGuidanceReader().read(WORKBENCH_CONTROL_GUIDE_ID)
            binding = object()

            def guide_access(source, resource):
                assert source is binding and resource == "guide"
                return broker.handle("mcp_offer", {"workbench_control": {
                    "scope": conversation_scope, "resource": resource}})

            source = guide_access(binding, "guide")
            assert source["state"] == "current"
            assert source["content"] == workbench_read["content"]
            assert source["definition_hash"] == workbench_read["definition_hash"]
            assert 0 < len(source["content"].encode("utf-8")) <= 12 * 1024
            admitted = []
            # Supply an isolated issued context; exercise the native host's real admission gate.
            host = SimpleNamespace(_guard=RLock(), _issued={binding: SimpleNamespace(child=None, actor=object())},
                                   workbench_control_access=guide_access, local_expression_enabled=lambda _: False)
            result = NativeConversationHost.execute_workbench_control(
                host, binding, "guide", {}, expected_revision=source["revision"], operation_id="read-guide",
                current=lambda: True, on_admitted=lambda: admitted.append(True), descriptor_ref=GUIDE_DESCRIPTOR_REF)
            assert admitted == [True]
            assert result == {"content": workbench_read["content"], "definition_hash": workbench_read["definition_hash"]}

            initial_access = schedule_access()
            assert initial_access == {"state": "current", "revision": 0}
            edit_schedule_switch("schedule-hide-beichen", beichen=False, workbench=True)
            assert not access.allows("beichen", schedule, "default_injection")
            assert access.allows("beichen", schedule, "use")
            assert schedule_access() == initial_access
            edit_schedule_switch("schedule-disable-workbench", beichen=False, workbench=False)
            assert schedule_access() == {"state": "unavailable"}
            edit_schedule_switch("schedule-enable-workbench", beichen=False, workbench=True)
            renewed_access = schedule_access()
            assert renewed_access["state"] == "current" and renewed_access["revision"] > initial_access["revision"]
            edit_schedule_switch("schedule-show-beichen", beichen=True, workbench=True)
            assert access.allows("beichen", schedule, "default_injection")
            assert schedule_access() == renewed_access
        finally:
            broker.close()

        target = CallerAccessTarget(kind="skill", id="beichen.data_chart.design")
        start = access.inspect(target)
        access.set_flags(operation_id="test-skill-scope", actor_id="test-owner", caller="native_admin", target=target,
             flags={"beichen": False, "workbench": False}, expected_revision=start.revision, authorize=lambda *_: True)
        filtered = current.page_for_monitoring("workbench")
        assert filtered["snapshot_hash"] != projected["snapshot_hash"]
        assert [item["identity"]["ref_id"] for item in filtered["views"]["skills"]] == [
            "beichen.media.reading", NOTE_SKILL_ID, "yichen.workbench.use_guide"]
        def tool_ids(view):
            return {row["identity"]["ref_id"] for row in view["views"]["tools"]}

        assert WORKBENCH_SCHEDULE_GROUP in tool_ids(filtered)
        assert {identifier for identifier in tool_ids(projected) if "data_chart" not in identifier} == tool_ids(filtered)
        assert '"beichen.data_chart.design"' not in json.dumps(filtered)
        for kind, identifier in (("skill", WORKBENCH_CONTROL_GUIDE_ID), ("tool_group", WORKBENCH_SCHEDULE_GROUP)):
            resource = CallerAccessTarget(kind=kind, id=identifier)
            before = access.inspect(resource)
            assert before.flags is not None and before.flags.beichen and before.flags.workbench
            access.set_flags(operation_id=f"control-{kind}", actor_id="test-owner", caller="native_admin", target=resource,
                flags={"beichen": True, "workbench": False}, expected_revision=before.revision, authorize=lambda *_: True)
        filtered = current.page_for_monitoring("workbench")
        assert WORKBENCH_CONTROL_GUIDE_ID not in json.dumps(filtered)
        assert WORKBENCH_CONTROL_GUIDE_ID not in json.dumps(material("offer"))
        assert material("activate", **request_body) == {"state": "unavailable"}
        materials.close()
        assert WORKBENCH_SCHEDULE_GROUP not in json.dumps(filtered)
        assert WORKBENCH_CONTROL_GUIDE_ID in json.dumps(current.page_for_monitoring("beichen"))
        assert current.page()["summary"]["counts"]["skills"] == page["summary"]["counts"]["skills"]
    finally:
        frontend.stop()
        app.stop()
