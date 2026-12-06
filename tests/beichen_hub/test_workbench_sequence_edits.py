from __future__ import annotations

import json
from dataclasses import replace
from shutil import copytree
from threading import Event
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.beichen_hub.capabilities.disclosure_directory import CapabilityDisclosureDirectory
from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate
from core.beichen_hub.contracts import ToolExecutionStatus, new_execution_id
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.governance import (
    BEICHEN_SOFTWARE_PRINCIPAL, CORE_ADMIN_GROUP_ID, CredentialState, EffectAuthorizationRequest, HardPermission,
)
from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
from core.beichen_hub.sequence_protocol.workbench_edits import WorkbenchSequenceEdits
from core.shared.sequence_edit_wire import (
    EDIT_HOST_OPERATION, EDIT_HOST_ROUTE, EDIT_OPERATION, EditIssuer, EditReference, EditScope, EditTarget,
)

from .test_governance_domain import core_admin, make_service, person
from .test_standard_skill_integration import _import, _skill_files, graph  # noqa: F401
from .test_tool_package_lifecycle import owned_runtime  # noqa: F401


TARGET = {"kind": "tool", "package_id": "user.tools.synthetic_reader"}
ACCESS = {"kind": "tool_group", "id": "beichen.tools.authored"}


def enable_groups(access, registry, identifier, *, exclude=()):
    directory = registry.disclosure_directory
    data = directory.inspect(registry.directory_inventory())
    parents = {item["package_id"]: item["parent_package_id"] for item in data["packages"]}
    group = next(item["package_id"] for item in data["tools"] if item["capability_id"] == identifier)
    while group:
        if group not in exclude:
            access.set_flags(operation_id=uuid4().hex, actor_id="fixture-person", caller="native_admin",
                target={"kind": "tool_group", "id": group}, flags={"beichen": True, "workbench": True},
                expected_revision=access.visibility_revision(), authorize=lambda *_: True)
        group = parents[group]


@pytest.fixture
def edit_runtime(owned_runtime):
    host = owned_runtime
    candidate = host.public("create", {"definition": host.definition()}).output["candidate_id"]
    host.describe("engineering.fs.read_text")
    result = host.public("register", {"candidate_id": candidate})
    assert result.status == ToolExecutionStatus.SUCCEEDED and result.output["catalog_loaded"]
    host.registry.disclosure_directory = CapabilityDisclosureDirectory(host.state.capability_directory)
    access = SequenceResourcesAccess(host.state, host.author, None, host.registry)
    enable_groups(access, host.registry, TARGET["package_id"], exclude={ACCESS["id"]})
    repository, governance = make_service(voters=1)
    now = [10.0]
    owner = WorkbenchSequenceEdits(host.author, access, clock=lambda: now[0])
    actor = person(1)
    scope = EditScope(owner_person_id="native-owner", subject_id="native-principal", workspace_id="workspace",
        identity_epoch="login-1", project_id="project", conversation_id="conversation", owner_epoch=1,
        workbench_worker="worker:1", preference_revision=0)

    def authorizes(kind):
        principal = BEICHEN_SOFTWARE_PRINCIPAL if kind == "beichen" else actor
        decisions = [governance.authorize_effect(EffectAuthorizationRequest(principal, permission))
                     for permission in (HardPermission.SYSTEM_SETTINGS, HardPermission.WORKSPACE_WRITE)]
        if not all(item.allowed and item.group_id == CORE_ADMIN_GROUP_ID for item in decisions):
            return None
        assert decisions[0].governance_revision == decisions[1].governance_revision
        revision = decisions[0].governance_revision
        return EditIssuer(kind=kind, principal_id=principal.principal_id, governance_revision=revision,
                          authority_sha256=f"{revision:064x}")

    def authorize(kind, actual, phase=None):
        return authorizes(kind) if actual.key() == scope.key() else None

    live = [True]

    def wb(action, body, source=scope):
        return ws(owner, action, body, source, authorize, lambda: live[0], TARGET)

    def admin(action, body, *, viewer=scope, software_operation_id=None):
        return owner.administration(action, body, viewer=viewer, current=lambda: live[0],
            authorize_issuer=authorize, software_operation_id=software_operation_id)

    def flags(on, operation):
        return access.set_flags(operation_id=operation, actor_id="native-owner", caller="native_admin",
            target=ACCESS, flags={"beichen": True, "workbench": on}, expected_revision=access.visibility_revision(),
            authorize=lambda *_: True)

    def prepare():
        base = wb("inspect", {"target": TARGET})["base"]
        response = wb("prepare", {"target": TARGET, "base": base, "new_version": "2.0.0",
            "reason": "Preserve the same file contract but clarify the read semantics.",
            "description": "Original read-only file owner, with a clearer description."})
        return {key: response[key] for key in ("proposal_id", "candidate_sha256")}

    return SimpleNamespace(host=host, wb=wb, admin=admin, flags=flags, prepare=prepare, actor=actor,
        original_candidate=candidate, repository=repository, now=now, live=live, scope=scope,
        access=access, owner=owner, authorizes=authorizes)


def ws(owner, action, body, scope, authorize, live, target):
    def call(kind, data, dispatch=None):
        return owner.workbench(kind, data, scope, current=live, authorize_issuer=authorize, dispatch_id=dispatch)

    if action == "authorize":
        return call(action, {**body, "target": target}, uuid4().hex)
    if action != "apply":
        return call(action, body)
    token = uuid4().hex
    request = {**body, "target": target}
    staged = call("stage", request, token)
    issuer = authorize(staged["issuer"]["kind"], scope, "publish")
    if issuer is None or issuer.model_dump() != staged["issuer"]:
        raise HubRuntimeError("test.native_authority_changed", "Native owner rejected publication")
    return call("commit", {**request, "stage_id": staged["stage_id"], "issuer": staged["issuer"]}, token)


def test_real_beichen_model_run_can_issue_exact_grant_but_frozen_capability_cannot(edit_runtime, graph):
    from core.automation.free_plan_script_port import (
        FreePlanScriptRequest, FreePlanScriptExecutionStatus, canonical_frozen_capability_call, canonical_script_sha256,
    )
    from core.beichen_hub import AgentConfig, AgentRunner, BeichenHubRuntime, HubRunStatus, HubRuntimeConfig, PromptManager
    from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
    from core.beichen_hub.contracts import ControlMode, ExecutionContext, LLMInvocationOutcome, LLMInvocationResult, utc_now
    from core.beichen_hub.scheduling.capability_script_runner import CapabilityFreePlanScriptRunner
    from core.beichen_hub.sequence_protocol.workbench_edit_capability import WorkbenchEditGrantProvider
    from core.llm_core import ChatOutput, EventType, LLMEvent, Operation, TextOutputItem, TimingInfo, UsageInfo
    from .test_managed_skill_children import _calls
    from .test_schedule_authority import self_event
    from .test_sequence_owned_async import _wait_graph_terminal

    f = edit_runtime
    f.flags(True, "allow")
    f.repository.set_beichen_core_enabled(True)
    reference = f.prepare()
    definition_id, llm_name = "beichen.tools.grant_workbench_edit", "beichen_grant_workbench_sequence_edit"
    issued = []

    def authorize(kind, scope):
        issued.append((kind, scope))
        return f.authorizes(kind) if scope == f.scope else None

    provider = WorkbenchEditGrantProvider(lambda: f.owner, authorize, lambda: True, lambda: graph.state.run_repository)
    graph.registry._providers += (provider,)
    graph.registry.reload()
    graph.executor._policy = BeichenAuthorizationCapabilityPolicy(
        beichen_effect_authorizer=lambda perm: perm == HardPermission.SYSTEM_SETTINGS and f.authorizes("beichen") is not None)

    content = canonical_frozen_capability_call(definition_id, reference)
    attack = CapabilityFreePlanScriptRunner(registry=graph.registry, executor=graph.executor, persona_store=graph.persona)
    outcome = attack.run(FreePlanScriptRequest(schedule_id="sched_" + "1" * 32, schedule_revision=1,
        occurrence_key="2026-11-14T12:00:00Z", script_content=content, script_sha256=canonical_script_sha256(content),
        execution=ExecutionContext(control_mode=ControlMode.WORKSPACE), goal="Try to mint a management grant."))
    assert outcome.status in {FreePlanScriptExecutionStatus.BLOCKED, FreePlanScriptExecutionStatus.FAILED}
    assert outcome.receipt["capability_id"] == definition_id and outcome.reason_code == "beichen.sequence.edit_denied"
    assert not issued and f.admin("list", {})["proposals"][0]["state"] == "awaiting_authority"

    steps = []

    class Gateway:
        def invoke(self, request, *, run_id, invocation_id, cancellation_check):
            assert not cancellation_check()
            steps.append((run_id, invocation_id))
            if len(steps) == 1:
                output = _calls(("beichen_describe_capability", {"name": definition_id}))
            elif len(steps) == 2:
                assert llm_name in {item.name for item in request.tools}
                output = _calls((llm_name, reference))
            else:
                output = ChatOutput(items=[TextOutputItem(text="Done.")])
            now = utc_now()
            event = LLMEvent(event_type=EventType.TASK_COMPLETED, task_id=f"sequence-edit:{invocation_id}",
                request_id=request.request_id, trace_id=run_id, route=request.route, operation=Operation.CHAT,
                sequence=1, attempt=1, data=output.to_event_data(), usage=UsageInfo(input_tokens=40, output_tokens=10, total_tokens=50),
                timing=TimingInfo(submitted_at=now, started_at=now, completed_at=now))
            return LLMInvocationResult(run_id=run_id, invocation_id=invocation_id, llm_task_id=event.task_id,
                request_id=event.request_id, outcome=LLMInvocationOutcome.COMPLETED, terminal_event=event, events=[event])

    runner = AgentRunner(prompt_manager=PromptManager(persona_store=graph.persona, tool_navigation_provider=graph.registry,
        disclosure_repository=graph.state.capability_disclosures), gateway=Gateway(), capability_executor=graph.executor,
        recorder=graph.recorder, session_repository=graph.state.agent_sessions, budget_controller=graph.budget,
        config=AgentConfig(max_model_invocations=5, max_active_seconds=20), model_invocation_timeout_seconds=2,
        default_tool_timeout_seconds=5, allow_legacy_unprojected_input=True, allow_legacy_event_model_route=True)
    runtime = BeichenHubRuntime(processor=runner, repository=graph.state.run_repository, recorder=graph.recorder,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005), logical_work_threads=graph.state.logical_work_threads)
    graph.box["runtime"] = runtime
    runtime.start()
    incoming = self_event()
    execution = incoming.execution.model_copy(update={"model_route": graph.event.execution.model_route})
    submission = runtime.submit_event(incoming.model_copy(update={"execution": execution}))
    assert _wait_graph_terminal(graph.state, submission.run_id) == HubRunStatus.COMPLETED, graph.recorder.errors
    [result] = [item for item in graph.recorder.results if item.run_id == submission.run_id and item.llm_name == llm_name]
    assert result.status == ToolExecutionStatus.SUCCEEDED, result
    assert issued == [("beichen", f.scope)] and result.output["state"] == "granted"
    assert f.wb("apply", reference)["state"] == "published"


def test_grant_publishes_once_and_preserves_original_author_bytes(edit_runtime):
    fixture = edit_runtime
    with pytest.raises(HubRuntimeError):
        fixture.wb("inspect", {"target": TARGET})
    fixture.flags(True, "allow")
    ref = fixture.prepare()
    assert fixture.admin("list", {})["proposals"][0]["state"] == "awaiting_authority"
    with pytest.raises(HubRuntimeError):
        fixture.wb("apply", ref)
    with pytest.raises(HubRuntimeError):
        fixture.wb("authorize", ref)
    assert fixture.host.author.registered_candidate(TARGET["package_id"]) == fixture.original_candidate
    assert fixture.admin("grant", ref)["state"] == "granted"
    assert fixture.wb("authorize", ref) == {"state": "authorized"}
    result = fixture.wb("apply", ref)
    assert result["state"] == "published" and result["revision"] == 2 and result["catalog_loaded"]
    operation = fixture.owner._operation(fixture.scope, EditReference.model_validate(ref),
                                         EditTarget.model_validate(TARGET))
    durable = fixture.host.author._read_workbench_revision_receipt(*operation)
    assert "authority_sha256" not in durable["workbench_revision_source"]["issuer"]
    current_id = fixture.host.author.registered_candidate(TARGET["package_id"])
    old, _, old_files = load_tool_candidate(fixture.host.author.store, fixture.original_candidate)
    new, _, new_files = load_tool_candidate(fixture.host.author.store, current_id)
    assert (old.version, new.version) == ("1.0.0", "2.0.0")
    assert old.binding == new.binding
    assert old_files != new_files and old.description != new.description
    with pytest.raises(HubRuntimeError):
        fixture.wb("apply", ref)
    restarted = WorkbenchSequenceEdits(fixture.host.author, fixture.access)
    receipt = restarted.workbench("receipt", {**ref, "target": TARGET},
        fixture.scope.model_copy(update={"workbench_worker": "worker:2"}),
        current=lambda: True, authorize_issuer=lambda *_: None)
    assert receipt["registration_id"] == result["registration_id"]
    fixture.flags(False, "close")
    with pytest.raises(HubRuntimeError):
        fixture.wb("receipt", {**ref, "target": TARGET})


@pytest.mark.parametrize("drift", ["revoke", "expiration", "credential", "identity", "candidate", "flags", "old_head", "unbound_worker"])
def test_grant_is_not_transferable_or_revivable(edit_runtime, drift):
    fixture = edit_runtime
    fixture.flags(True, "allow")
    ref = fixture.prepare()
    fixture.admin("grant", ref)
    source = fixture.scope
    head = fixture.original_candidate
    if drift == "revoke":
        assert fixture.admin("revoke", ref) == {"state": "revoked"}
    elif drift == "expiration":
        fixture.now[0] += 181
    elif drift == "credential":
        fixture.repository.upsert_external_core_admin(core_admin(fixture.actor, credential_state=CredentialState.LOCKED))
    elif drift == "identity":
        source = source.model_copy(update={"identity_epoch": "login-2"})
    elif drift == "candidate":
        ref = {**ref, "candidate_sha256": "d" * 64}
    elif drift == "flags":
        fixture.flags(False, "close")
        fixture.flags(True, "reopen")
    elif drift == "old_head":
        host = fixture.host
        head = host.public("create", {"definition": host.definition(version="1.1.0")}).output["candidate_id"]
        host.describe("engineering.fs.read_text")
        assert host.public("register", {"candidate_id": head, "expected_revision": 1}).status == ToolExecutionStatus.SUCCEEDED
    elif drift == "unbound_worker":
        source = source.model_copy(update={"workbench_worker": "worker:2"})
    with pytest.raises(HubRuntimeError):
        fixture.wb("apply", ref, source)
    assert fixture.host.author.registered_candidate(TARGET["package_id"]) == head


@pytest.mark.parametrize("cutoff", ["software_disabled", "credential_locked", "live_source_retired"])
def test_live_effect_rechecks_issuer_after_material_staging(edit_runtime, monkeypatch, cutoff):
    from core.beichen_hub.capabilities import tool_package_storage

    fixture = edit_runtime
    fixture.flags(True, "allow")
    ref = fixture.prepare()
    if cutoff == "software_disabled":
        with pytest.raises(HubRuntimeError):
            fixture.admin("grant", ref, viewer=None, software_operation_id="original-executor-fixture")
        fixture.repository.set_beichen_core_enabled(True)
        assert fixture.admin("grant", ref, viewer=None, software_operation_id="original-executor-fixture")["state"] == "granted"
    else:
        fixture.admin("grant", ref)
    assert fixture.wb("authorize", ref) == {"state": "authorized"}
    original = tool_package_storage._save_files

    def stage(*args):
        saved = original(*args)
        if cutoff == "software_disabled":
            fixture.repository.set_beichen_core_enabled(False)
        elif cutoff == "credential_locked":
            fixture.repository.upsert_external_core_admin(core_admin(fixture.actor, credential_state=CredentialState.LOCKED))
        else:
            fixture.live[0] = False
        return saved

    with monkeypatch.context() as patch:
        patch.setattr(tool_package_storage, "_save_files", stage)
        with pytest.raises(HubRuntimeError):
            fixture.wb("apply", ref)
    assert fixture.host.author.registered_candidate(TARGET["package_id"]) == fixture.original_candidate
    assert len(list(fixture.host.author.store.root.glob("tool_*"))) == 2
    fixture.live[0] = True
    assert fixture.wb("receipt", {**ref, "target": TARGET}) == {"state": "unconfirmed"}


def test_stage_must_still_be_live_after_the_last_visibility_read(edit_runtime, monkeypatch):
    from contextlib import contextmanager

    f = edit_runtime
    f.flags(True, "allow")
    reference = f.prepare()
    f.admin("grant", reference)
    request, dispatch = {**reference, "target": TARGET}, uuid4().hex
    staged = f.owner.workbench("stage", request, f.scope, current=lambda: True, dispatch_id=dispatch,
        authorize_issuer=lambda kind, *_: f.authorizes(kind))
    fence, visibility = f.access.workbench_edit_visibility_fence, f.owner._visibility
    reading_in_commit = [False]

    @contextmanager
    def last_fence():
        with fence():
            reading_in_commit[0] = True
            yield

    def final_read(target):
        result = visibility(target)
        if reading_in_commit[0]:
            f.now[0] += 3
        return result

    with monkeypatch.context() as patch:
        patch.setattr(f.access, "workbench_edit_visibility_fence", last_fence)
        patch.setattr(f.owner, "_visibility", final_read)
        with pytest.raises(HubRuntimeError):
            f.owner.workbench("commit", {**request, "stage_id": staged["stage_id"], "issuer": staged["issuer"]},
                f.scope, current=lambda: True, dispatch_id=dispatch, authorize_issuer=lambda *_: pytest.fail("commit entered a host callback"))
    assert f.host.author.registered_candidate(TARGET["package_id"]) == f.original_candidate
    assert f.wb("receipt", request) == {"state": "unconfirmed"}


def test_owned_standard_skill_revision_changes_real_instructions_and_passive_members(graph, edit_runtime):
    from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill

    f = edit_runtime
    files = _skill_files(body="Previous bounded instruction.", flow=True)
    imported = _import(graph, files)
    first = graph.call("beichen_tools_register_package", {"candidate_id": imported["candidate_id"]}).output
    assert first["catalog_loaded"]
    author = graph.tools
    if graph.registry.disclosure_directory is None:
        graph.registry.disclosure_directory = CapabilityDisclosureDirectory(graph.state.capability_directory)
    access = SequenceResourcesAccess(graph.state, author, graph.protocols, graph.registry)
    assert access.workbench_edit_placement(imported["package_id"]) is None
    owner = WorkbenchSequenceEdits(author, access)
    access.set_flags(operation_id="enable-edit-skill", actor_id=f.scope.owner_person_id, caller="native_admin",
        target={"kind": "skill", "id": imported["package_id"]}, flags={"beichen": True, "workbench": True},
        expected_revision=access.visibility_revision(), authorize=lambda *_: True)
    target = {"kind": "skill", "package_id": imported["package_id"]}
    scope = f.scope

    def wb(action, args):
        return ws(owner, action, args, scope, lambda kind, *_: f.authorizes(kind), lambda: True, target)

    before = load_tool_candidate(author.store, first["candidate_id"])
    old_intro = b"Previous bounded instruction."
    changed = files["foreign-demo/SKILL.md"].replace(old_intro, b"Improved candidate instruction.").decode()
    graph_text = files["foreign-demo/flow.json"].replace(b"Example", b"New display node").decode()
    form = {"target": target, "base": wb("inspect", {"target": target})["base"], "reason": "Make the method exact.",
            "material_text": changed, "skill_materials": [{"path": "flow.json", "text": graph_text},
                {"path": "references/rule.md", "text": "Use the new result."},
                {"path": "references/new-rule.txt", "text": "One new passive text member."}]}
    with pytest.raises(ValueError):
        wb("prepare", {**form, "material_text": changed.replace("name: foreign-demo", "name: wrong")})
    with pytest.raises(HubRuntimeError):
        wb("prepare", {**form, "new_version": "invented-label"})
    with pytest.raises(HubRuntimeError):
        wb("prepare", {**form, "skill_materials": [{"path": "../outside", "text": "forbidden"}]})
    with pytest.raises(HubRuntimeError):
        wb("prepare", {**form, "skill_materials": [{"path": "flow.json", "text": '{"schema_version":2}'}]})
    candidate = wb("prepare", form)
    ref = {key: candidate[key] for key in ("proposal_id", "candidate_sha256")}
    preview = owner.administration("preview", ref, viewer=scope, current=lambda: True,
                                   authorize_issuer=lambda kind, _: f.authorizes(kind))
    assert preview["skill_materials"] == form["skill_materials"]
    assert preview["preview"]["members"][2]["previous_sha256"] is None
    owner.administration("grant", ref, viewer=scope, current=lambda: True,
                         authorize_issuer=lambda kind, _: f.authorizes(kind))
    result = wb("apply", ref)
    after = load_tool_candidate(author.store, author.registered_candidate(imported["package_id"]))
    assert result["version"] == after[0].version != before[0].version
    prefix = after[0].binding.material_path.removesuffix("SKILL.md")
    changed_paths = {name for name, data in after[2].items() if data != before[2].get(name)}
    assert changed_paths == {"tool.json", "tool_manifest.json", after[0].binding.material_path,
                             *(prefix + member["path"] for member in form["skill_materials"])}
    assert load_tool_candidate(author.store, first["candidate_id"]) == before
    skill = read_owned_standard_skill(after[0], after[2])
    assert skill.graph()["nodes"][0]["title"] == "New display node" and skill.graph()["display_only"]
    assert skill.resource("references/new-rule.txt") == b"One new passive text member."
    assert read_owned_standard_skill(after[0], after[2]).body.strip() == "Improved candidate instruction."
    assert before == load_tool_candidate(author.store, first["candidate_id"])
    access.set_flags(operation_id="disable-edit-skill", actor_id=scope.owner_person_id, caller="native_admin",
        target={"kind": "skill", "id": imported["package_id"]}, flags={"beichen": True, "workbench": False},
        expected_revision=access.visibility_revision(), authorize=lambda *_: True)
    with pytest.raises(HubRuntimeError):
        wb("inspect", {"target": target})


def test_passive_ability_uses_original_graph_cas_and_one_alias_control(graph, edit_runtime):
    from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget
    from core.conversation_framework.sequence_edits import valid_sequence_edit_receipt

    f = edit_runtime
    inherited = {"materials/readme.txt": b"Original inert manual, not a runtime dependency."}
    graph.author.material_capture_provider = lambda protocol, _context: graph.author.store.save_portable_candidate(
        protocol, materials=inherited, references=[], required_paths=list(inherited), requirements=[])
    identifier = "user.passive_graph"
    target = {"kind": "ability", "package_id": identifier}
    node = {"node_id": "done", "node_type": "output", "title": "Done"}
    body = {"protocol_id": identifier, "protocol_name": "Passive graph", "version": "1",
        "description": "Return a declared result.", "entry_node": "done", "nodes": [node]}
    access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
    owner = WorkbenchSequenceEdits(graph.tools, access, protocol_author=graph.author)

    def wb(action, args):
        return ws(owner, action, args, f.scope, lambda kind, *_: f.authorizes(kind), lambda: True, target)

    def admin(action, reference):
        return owner.administration(action, reference, viewer=f.scope, current=lambda: True,
                                    authorize_issuer=lambda kind, _: f.authorizes(kind))

    def options(expected, on=True):
        return {"operation_id": uuid4().hex, "actor_id": f.scope.owner_person_id, "caller": "native_admin",
            "target": {"kind": "skill", "id": identifier}, "flags": {"beichen": True, "workbench": on},
            "expected_revision": expected, "authorize": lambda *_: True, "changed_field": "workbench"}

    pin = graph.describe("fixture.left")["content_pin"]
    earlier_tool = {"node_id": "external", "node_type": "tool", "title": "Existing owner",
        "interface_ref": {"kind": "tool", "ref_id": "fixture.left"},
        "metadata": {"owner_binding": {"kind": "tool", **pin},
                     "argument_bindings": {"value": {"literal": 2}}}}
    earlier_graph = {**body, "version": "0.9", "entry_node": "external", "nodes": [earlier_tool, node],
                     "bindings": [{"from_node": "external", "to_node": "done"}]}
    earlier = graph.call("beichen_sequence_create_protocol", {"definition": earlier_graph}).output
    previous = graph.call("beichen_sequence_register_protocol", {"candidate_id": earlier["candidate_id"]}).output
    assert previous["catalog_loaded"]
    alias = CallerAccessTarget(kind="ability", id=identifier)
    assert access.set_flags(**{**options(0), "changed_field": None})["revision"] == 1  # Legacy one-sided state.
    old_denial = {**options(1, False), "target": alias, "changed_field": None, "flags": {"beichen": False, "workbench": False}}
    assert access.set_flags(**old_denial)["revision"] == 2
    toggle = options(2)  # Snapshot predates the original owner's effectful-to-passive revision.
    assert access.passive_protocol_workbench_alias(alias) is None
    original = graph.call("beichen_sequence_create_protocol", {"definition": body}).output
    first = graph.call("beichen_sequence_register_protocol", {"candidate_id": original["candidate_id"],
        "expected_revision": previous["revision"]}).output
    assert first["catalog_loaded"] and access.visibility_revision() == 2
    before = graph.author.store.inspect_portable_candidate(original["candidate_id"])
    with pytest.raises(HubRuntimeError):
        wb("inspect", {"target": target})
    opened = access.set_flags(**toggle)
    assert opened["revision"] == 3 and not opened["flags"]["beichen"] and opened["flags"]["workbench"]
    assert access.inspect(alias).flags.workbench and not access.inspect(alias).flags.beichen
    assert access.set_flags(**toggle) == opened
    beichen_only = {**options(3, False), "changed_field": "beichen"}
    presented = access.set_flags(**beichen_only)["flags"]
    assert presented["beichen"] and presented["workbench"]
    assert access.inspect(alias).flags.beichen

    inspected = wb("inspect", {"target": target})
    assert inspected["protocol_graph"]["entry_node"] == "done"
    candidate = {"entry_node": "choose", "nodes": [{"node_id": "choose", "node_type": "condition", "title": "Route"},
        {**node, "metadata": {"argument_bindings": {"result": {"literal": "after"}}}}],
        "bindings": [{"from_node": "choose", "to_node": "done"}]}
    pending = {"target": target, "base": inspected["base"], "new_version": "2", "reason": "Tune passive wiring.",
               "protocol_graph": candidate}
    illegal = {**candidate, "nodes": [{"node_id": "choose", "node_type": "tool", "title": "Real owner required",
        "interface_ref": {"kind": "tool", "ref_id": "fixture.left"}}, candidate["nodes"][1]]}
    with pytest.raises(HubRuntimeError, match="not current"):
        wb("prepare", {**pending, "protocol_graph": illegal})

    def prepare():
        value = wb("prepare", pending)
        ref = {key: value[key] for key in ("proposal_id", "candidate_sha256")}
        assert json.loads(admin("preview", ref)["material_text"])["entry_node"] == "choose"
        assert admin("grant", ref)["state"] == "granted"
        return ref

    ref = prepare()
    request, dispatch = {**ref, "target": target}, uuid4().hex
    staged = owner.workbench("stage", request, f.scope, current=lambda: True, dispatch_id=dispatch,
        authorize_issuer=lambda kind, *_: f.authorizes(kind))
    assert access.set_flags(**options(4, False))["revision"] == 5 and not access.inspect(alias).flags.workbench
    with pytest.raises(HubRuntimeError):
        owner.workbench("commit", {**request, "stage_id": staged["stage_id"], "issuer": staged["issuer"]}, f.scope,
            current=lambda: True, dispatch_id=dispatch, authorize_issuer=lambda *_: pytest.fail("host callback"))
    assert graph.author.registered_candidate(identifier) == original["candidate_id"]
    assert access.set_flags(**options(5))["revision"] == 6
    with pytest.raises(HubRuntimeError):
        wb("apply", ref)
    reference = prepare()
    result = wb("apply", reference)
    assert result["catalog_loaded"] and result["revision"] == first["revision"] + 1
    assert graph.author.inspect(identifier)["definition"]["entry_node"] == "choose"
    assert graph.author.store.inspect_portable_candidate(original["candidate_id"]) == before
    from core.beichen_hub.sequence_protocol.package_portable import candidate_path, directory_files

    active_candidate = graph.author.registered_candidate(identifier)
    active_manifest = graph.author.store.inspect_portable_candidate(active_candidate)
    assert active_manifest.required_paths == before.required_paths == list(inherited)
    assert {name: data for name, data in directory_files(candidate_path(graph.author.store, active_candidate)).items()
            if name.startswith("materials/")} == inherited
    restarted = WorkbenchSequenceEdits(graph.tools, access, protocol_author=graph.author)
    lookup = {**reference, "target": target}
    readback = restarted.workbench("receipt", lookup, f.scope.model_copy(update={"workbench_worker": "worker:2"}),
        current=lambda: True, authorize_issuer=lambda *_: None)
    assert valid_sequence_edit_receipt(lookup, readback) and readback["registration_id"] == result["registration_id"]


def test_relocated_tool_cannot_use_the_other_tools_still_enabled_group(edit_runtime):
    f, host = edit_runtime, edit_runtime.host
    b = {**host.definition(), "package_id": "user.tools.second_reader", "llm_name": "user_tool_second_reader"}
    candidate = host.public("create", {"definition": b}).output["candidate_id"]
    host.describe("engineering.fs.read_text")
    assert host.public("register", {"candidate_id": candidate}).status == ToolExecutionStatus.SUCCEEDED
    f.flags(True, "allow")
    ref = f.prepare()
    f.admin("grant", ref)
    directory = host.registry.disclosure_directory
    mutation = lambda group: directory.edit({
        "expected_revision": directory.store.load().revision,
        "changes": [{"kind": "move_tool", "capability_id": TARGET["package_id"], "package_id": group}],
    }, replace(host.fresh(), current_execution_id=new_execution_id()))
    mutation("beichen.behavior.information.documents")
    assert f.access.inspect(ACCESS).flags.workbench
    assert f.wb("inspect", {"target": {"kind": "tool", "package_id": b["package_id"]}})["state"] == "current"
    with pytest.raises(HubRuntimeError):
        f.wb("inspect", {"target": TARGET})
    with pytest.raises(HubRuntimeError):
        f.wb("apply", ref)
    mutation(ACCESS["id"])
    with pytest.raises(HubRuntimeError):
        f.wb("apply", ref)


def test_cold_script_revision_uses_accepted_import_closure_not_process_authority(edit_runtime, tmp_path):
    from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
    from .test_managed_script_runtime import SOURCE, make_owner, package

    f, host = edit_runtime, edit_runtime.host
    script, process = make_owner(tmp_path)
    host.author.binding_resolver.script_owner = script
    definition, _, _ = package(tmp_path)
    source = host.public("create", {"definition": definition.model_dump(mode="json"), "script_text": SOURCE}).output
    prepared = host.public("prepare", {"candidate_id": source["candidate_id"]}).output
    first = host.public("register", {"candidate_id": prepared["candidate_id"]})
    assert first.status == ToolExecutionStatus.SUCCEEDED and len(process.commands) == 1 and process.execution_count() == 0
    cold, cold_process = make_owner(tmp_path)
    host.author.binding_resolver.script_owner = cold
    f.flags(True, "allow")
    target = {"kind": "tool", "package_id": definition.package_id}

    def wb(action, arguments):
        return ws(f.owner, action, arguments, f.scope, lambda kind, *_: f.authorizes(kind), lambda: True, target)

    base = wb("inspect", {"target": target})["base"]
    patch = {"target": target, "base": base, "new_version": "2", "reason": "Fix owned calculation."}
    changed = wb("prepare", {**patch, "material_text": "import math\n" + SOURCE})
    denied = {key: changed[key] for key in ("proposal_id", "candidate_sha256")}
    f.admin("grant", denied)
    with pytest.raises(ValueError, match="import closure"):
        wb("apply", denied)
    fixed = wb("prepare", {**patch, "material_text": SOURCE.replace("+ 1", "+ 2")})
    accepted = {key: fixed[key] for key in ("proposal_id", "candidate_sha256")}
    f.admin("grant", accepted)
    result = wb("apply", accepted)
    assert result["catalog_loaded"] and result["runtime_revalidated"] is False and not cold_process.commands
    assert load_tool_candidate(host.author.store, prepared["candidate_id"])[2]["materials/entry.py"] == SOURCE.encode()
    host.executor._policy = BeichenAuthorizationCapabilityPolicy()
    host.describe(definition.package_id)
    result = host.call(definition.llm_name, {"value": 10})
    assert result.status == ToolExecutionStatus.DENIED and not cold_process.commands


def test_mcp_revision_keeps_real_connection_admission_and_never_launches_for_edit(edit_runtime, tmp_path):
    from .test_shared_sequence_mcp_integration import _registered

    f = edit_runtime
    _, original, definition = _registered(f.host, tmp_path)
    assert f.access.workbench_edit_placement(definition.package_id) is None
    target = {"kind": "mcp", "package_id": definition.package_id}

    def wb(action, arguments):
        return ws(f.owner, action, arguments, f.scope, lambda kind, *_: f.authorizes(kind), lambda: True, target)

    base = wb("inspect", {"target": target})["base"]
    form = {"target": target, "base": base, "new_version": "2", "reason": "Clarify the existing connection."}
    with pytest.raises(HubRuntimeError, match="not current"):
        wb("prepare", {**form, "material_text": "{}"})
    row = wb("prepare", {**form, "description": "Original accepted MCP node; clearer contract."})
    ref = {key: row[key] for key in ("proposal_id", "candidate_sha256")}
    f.admin("grant", ref)
    result = wb("apply", ref)
    assert result["state"] == "published" and result["version"] == "2"
    assert len(original.outcomes) == 1 and original.outcomes[0].call_started is False
    f.access.set_flags(operation_id="disable-edit-mcp", actor_id=f.scope.owner_person_id, caller="native_admin",
        target={"kind": "mcp", "id": definition.package_id}, flags={"beichen": True, "workbench": False},
        expected_revision=f.access.visibility_revision(), authorize=lambda *_: True)
    with pytest.raises(HubRuntimeError):
        wb("inspect", {"target": target})


@pytest.mark.parametrize("mode", ["success", "revoke", "preference", "lost_response"])
def test_real_interactive_review_never_grants_and_revocation_precedes_publication(edit_runtime, tmp_path, monkeypatch, mode):
    from core.beichen_hub.capabilities import tool_package_storage
    from core.beichen_hub.sidecar_application import SidecarApplicationRuntime, _SidecarYichenHostBridge
    from core.beichen_hub.sidecar_protocol import SidecarHostGateway
    from core.conversation_framework.contracts import FrameworkError
    from core.conversation_framework.sequence_edits import check_supervised_sequence_edit
    from core.conversation_framework.sequence_preference import SET_SEQUENCE_PREFERENCE
    from core.shared.sequence_edit_wire import EDIT_HISTORY_FIELD
    from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
    from tests.yichen_llm_workbench.test_conversation_framework import scope
    from .test_shared_sequence_mcp_integration import _Loopback, _native

    f = edit_runtime
    f.flags(True, "allow")
    gateway = SidecarHostGateway()
    bridge = _SidecarYichenHostBridge(gateway)
    runtime = SimpleNamespace(application=SimpleNamespace(workbench_sequence_edits=f.owner), yichen_bridge=bridge,
        _native_owner_person_id="fixture-person", shared_services_ready=lambda: True,
        _bootstrap_effects_gate=SimpleNamespace(snapshot=lambda: SimpleNamespace(worker_generation=3)))
    native_viewer = {"owner_person_id": "fixture-person", "subject_id": "fixture-principal",
                     "workspace_id": "fixture-workspace", "identity_epoch": "fixture-epoch"}
    active_dispatch = {}

    def checkpoint(lease, phase):
        challenge = uuid4().hex
        assert check_supervised_sequence_edit({**lease, "phase": phase, "challenge_id": challenge}) == {
            "state": "admitted", "challenge_id": challenge, "binding_sha256": lease["binding_sha256"]}

    def authorize(request):
        assert request["parent_request_id"] == "beichen-sequence-edit-authority"
        assert request["operation"] == "beichen.host.sequence_edit.issuer"
        assert request["payload"]["viewer"] == native_viewer
        dispatch = request["payload"]["dispatch_id"]
        assert dispatch is None or dispatch in active_dispatch
        if request["payload"]["phase"] == "stage":
            checkpoint(active_dispatch[dispatch], "stage")
        authority = f.authorizes(request["payload"]["kind"])
        return {} if authority is None else authority.model_dump()

    gateway.bind(_Loopback(gateway, authorize))

    class Reply:
        value = None

        def complete(self, body):
            self.value = body

        def fail(self, code):
            self.value = {"state": "rejected", "code": code}

    def settings(action, **arguments):
        reply = Reply()
        SidecarApplicationRuntime._handle_sequence_edit_settings(runtime, SimpleNamespace(payload={
            "viewer": native_viewer, "worker_generation": 3, "action": action, "arguments": arguments,
        }), reply, Event())
        return reply.value

    edges, results, steps = [], {}, []
    worker_name = ["fixture:1"]

    def transport(request):
        if request["operation"] != EDIT_HOST_OPERATION:
            return {"state": "unavailable"}
        assert request["parent_request_id"] == EDIT_HOST_ROUTE
        data = request["payload"]
        assert set(data) == {"action", "scope", "arguments", "preference_revision"} | ({"lease"} if data["action"] == "apply" else set())
        marker = uuid4().hex
        packet = {"arguments": data["arguments"], "action": data["action"],
                  "scope": {**data["scope"], "workbench_worker": worker_name[0], "preference_revision": data["preference_revision"]}}
        if data["action"] in {"authorize", "apply"}:
            packet["dispatch_id"] = marker
            active_dispatch[marker] = data.get("lease")
        if data["action"] == "apply":
            packet["action"] = "stage"

        def worker(value):
            reply = Reply()
            SidecarApplicationRuntime._handle_workbench_sequence_edit(runtime,
                SimpleNamespace(operation=EDIT_OPERATION, payload=value), reply, Event())
            assert reply.value is not None
            return reply.value

        try:
            result = worker(packet)
            if result["state"] == "staged":
                try:
                    checkpoint(data["lease"], "publish")
                except FrameworkError:
                    result = {"state": "rejected"}
                else:
                    result = worker({**packet, "action": "commit", "arguments": {**packet["arguments"],
                        "stage_id": result["stage_id"], "issuer": result["issuer"]}})
        finally:
            active_dispatch.pop(marker, None)
        edges.append((data["action"], result["state"]))
        results[data["action"]] = result
        return {"state": "outcome_unknown"} if mode == "lost_response" and data["action"] == "apply" else result

    def respond(request):
        payload = json.loads(request.content)
        if not steps:
            return httpx.Response(200, json={"choices": [{"message": {"content": "Done."}, "finish_reason": "stop"}]})
        action = steps.pop(0)
        description = {"inspect": "Read the current exact editable", "prepare": "Prepare one immutable revision",
                       "apply": "Publish one previously prepared", "receipt": "Read the original Sequence publication"}[action]
        [selected] = [item["function"] for item in payload["tools"] if description in item["function"]["description"]]
        if action == "inspect":
            arguments = {"target": TARGET}
        elif action == "prepare":
            arguments = {"target": TARGET, "base": results["inspect"]["base"], "new_version": "2.0.1",
                         "reason": "Tighten synthetic documentation.", "description": "Read an exact synthetic file."}
        else:
            arguments = {key: results["prepare"][key] for key in ("proposal_id", "candidate_sha256")}
            arguments["target"] = TARGET
        message = {"content": "", "tool_calls": [{"id": uuid4().hex, "type": "function",
            "function": {"name": selected["name"], "arguments": json.dumps(arguments)}}]}
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": "tool_calls"}]})

    with current_kernel_fixture(tmp_path / "wb", monkeypatch, respond, sidecar_facade=True) as current:
        native_gateway = current.sidecar._host_gateway
        native_gateway.bind(_Loopback(native_gateway, transport))

        def native(operation, **arguments):
            return _native(current, operation, **arguments)

        row = native("conversation.framework.session.create", mutation_id=uuid4().hex,
                     project_id=None, title="Exact Sequence edit", permission_mode="user_approval")["session"]
        target = scope(row)
        cursor = 0

        def run(*actions):
            nonlocal cursor
            steps.extend(actions)
            turn = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Use the exact owner edit tools.")
            approvals = []
            limit = monotonic() + 20
            while monotonic() < limit:
                page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
                cursor = page["next_sequence"]
                for event in page["events"]:
                    data = event["payload"]
                    if event["kind"] == "approval.requested":
                        approvals.append(data["ref"])
                        native("conversation.framework.approval.resolve", **target, decision="approve", **{
                            key: data[key] for key in ("approval_id", "action_sha256", "permission_revision")})
                    if (event["kind"] == "turn.state" and data.get("turn_id") == turn["turn_id"]
                            and data["state"] in {"completed", "failed", "unknown", "interrupted"}):
                        assert data["state"] == "completed", (data, edges, steps)
                        return approvals
            pytest.fail(f"No terminal Workbench turn: {edges}")

        assert run("inspect", "prepare", "apply") == []
        assert edges == [("inspect", "current"), ("prepare", "awaiting_authority"), ("authorize", "rejected")]
        assert f.host.author.registered_candidate(TARGET["package_id"]) == f.original_candidate
        ref = {key: results["prepare"][key] for key in ("proposal_id", "candidate_sha256")}
        assert settings("list")["proposals"][0]["conversation_id"] == target["conversation_id"]
        assert settings("preview", **ref)["preview"]["previous_description"] != ""
        assert settings("grant", **ref)["state"] == "granted"
        original_save = tool_package_storage._save_files

        def stage(*args):
            saved = original_save(*args)
            if mode == "revoke":
                assert settings("revoke", **ref) == {"state": "revoked"}
            elif mode == "preference":
                assert native(SET_SEQUENCE_PREFERENCE, enabled=False, expected_revision=0)["enabled"] is False
            return saved

        with monkeypatch.context() as patch:
            patch.setattr(tool_package_storage, "_save_files", stage)
            assert run("apply") == ["workbench.common.sequence-edit-apply.v1"]
        if mode != "preference":
            assert run("receipt") == []
        if mode in {"revoke", "preference"}:
            assert f.host.author.registered_candidate(TARGET["package_id"]) == f.original_candidate
            assert ("apply", "rejected") in edges
            if mode == "revoke":
                assert results["receipt"] == {"state": "unconfirmed"}
        else:
            assert f.host.author.registered_candidate(TARGET["package_id"]) != f.original_candidate
            assert results["receipt"]["registration_id"] == results["apply"]["registration_id"]
            assert run("apply") == []  # No automatic retry or second reviewer request.
            if mode == "lost_response":
                position = edges.index(("apply", "published"))
                assert edges[position + 1] == ("receipt", "published")
                assert edges.count(("apply", "published")) == 1
    if mode == "lost_response":
        history = tmp_path / "wb/data/conversation_framework"
        relative = "history/" + target["conversation_id"] + "/events.jsonl"
        log = (history / relative).read_bytes().splitlines(keepends=True)
        [dispatch] = [i for i, line in enumerate(log) if EDIT_HISTORY_FIELD in json.loads(line)["payload"]]
        root = tmp_path / "restart"
        copied = root / "data/conversation_framework"
        copytree(history, copied, ignore=lambda _, names: {item for item in names if item.endswith(".lock")})
        (copied / relative).write_bytes(b"".join(log[:dispatch + 1]))
        runtime.application.workbench_sequence_edits = WorkbenchSequenceEdits(f.host.author, f.access)
        worker_name[0] = "fixture:2"
        with current_kernel_fixture(root, monkeypatch, lambda *_: pytest.fail("recovery entered a model"),
                                    sidecar_facade=True) as current:
            native_gateway = current.sidecar._host_gateway
            native_gateway.bind(_Loopback(native_gateway, transport))
            page = _native(current, "llm.interactive.events.read", **target, after_sequence=dispatch + 1)
            observed = [event["payload"] for event in page["events"] if event["kind"] == "effect.state"
                        and event["payload"].get("state") == "resolved"]
            assert len(observed) == 1 and observed[0]["physical_outcome"] == "succeeded"
            assert observed[0]["result_delivery"] == "unconfirmed"
            assert "_sequence_edit_receipt_sha256" not in observed[0]
            assert any(event["kind"] == "turn.state" and event["payload"]["state"] == "unknown"
                and event["payload"]["code"] == "conversation.framework.reopened_without_execution" for event in page["events"])
            assert not current.calls and edges.count(("apply", "published")) == 1
