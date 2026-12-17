from __future__ import annotations

from contextlib import nullcontext
from dataclasses import replace
from datetime import timedelta
import os
from pathlib import Path
import subprocess
import threading
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CapabilityExecutor, CapabilityRegistry, CapabilitiesConfig, ControlMode, EngineeringCapabilityProvider,
    InteractionDecision, InteractionKind, JsonPersonaStateStore, LogicalWorkThreadRef,
    RuntimeStateConfig, RuntimeStateService, StaticCapabilityProvider, ToolCallItem, ToolExecutionContext,
    ToolExecutionStatus, work_mode_scope_key,
)
from core.beichen_hub.agent.runner import AgentRunner
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities.engineering import host_profiles
from core.beichen_hub.capabilities import host_command_approval
from core.beichen_hub.capabilities.execution_evidence import ToolEffectStage, ToolEvidenceTier
from core.beichen_hub.capabilities.host_command_approval import pending_host_command_plan
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.capabilities.tool_package_provider import _ForwardToolHandler
from core.beichen_hub.capture_evidence import trusted_desktop_capture_scope
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.contracts import ConfirmationGrant, canonical_json_hash, new_invocation_id, new_run_id, utc_now
from core.beichen_hub.errors import HUB_AGENT_CONFIRMATION_EXPIRED, HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED, HubRuntimeError
from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge, _validate_native_trusted_host_scope
from core.llm_core import ChatMessage, ContentPart, ToolCall
from core.shared.windows_mxc import MxcNotStarted, MxcResult, MxcResultUnknown
from core.shared.windows_mxc_installation import windows_system_directory
from core.shared.windows_powershell import powershell_argv

from .test_capability_executor import RecordingRecorder


pytestmark = pytest.mark.skipif(os.name != "nt", reason="Windows directory and executable pins")


@pytest.fixture
def host_profile(tmp_path, monkeypatch, request):
    private = tmp_path / "data"
    workspace = tmp_path / "project"
    private.mkdir()
    workspace.mkdir()
    real_git = getattr(request, "param", None) == "real_git"
    system = windows_system_directory() if real_git else tmp_path / "Windows" / "System32"
    git = (Path(system.anchor) / "Program Files" / "Git" / "bin" / "git.exe"
           if real_git else tmp_path / "trusted" / "git.exe")
    python = workspace / ".venv" / "Scripts" / "python.exe"
    pwsh = tmp_path / "trusted" / "PowerShell" / "7" / "pwsh.exe"
    for path in ((python,) if real_git else (git, python, pwsh)):
        path.parent.mkdir(parents=True)
        path.touch()
    if real_git:
        if not git.is_file():
            pytest.skip("Beichen's canonical Windows Git binary is not installed")
        subprocess.run([str(git), "init", "--quiet", "--template="], cwd=workspace, check=True,
                       env={"SYSTEMROOT": str(system.parent), "PATH": f"{system};{git.parent}",
                            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "NUL"})
        (workspace / "fixture.txt").write_text("real I drive fixture", encoding="ascii")
    monkeypatch.setattr(host_profiles.WindowsHostProfileService, "_paths", lambda self: (
        workspace, python if self.test_profiles else git, system,
    ))
    monkeypatch.setattr(host_profiles, "windows_system_directory", lambda: system)
    runtime = SimpleNamespace(executable=pwsh, prepare=lambda: pwsh, verified=lambda: nullcontext(pwsh))
    monkeypatch.setattr(host_profiles.PowerShellRuntime, "discover", lambda *_: runtime)
    if not real_git:
        monkeypatch.setattr(host_profiles, "assert_windows_host_available", lambda: None)

    dispatches = []
    sandboxed = []
    authority = SimpleNamespace(process_allowed=True, operator=True, facts={}, before_resume=lambda: None,
                                fail=None, beichen_core=False, clock=0.0)

    def run(argv, *, cwd, assert_current, **options):
        authority.before_resume()
        assert_current()
        if authority.fail is not None:
            authority.fail(len(dispatches))
        dispatches.append((tuple(argv), cwd, options))
        # The same file whose identity was presented is held against replacement.
        with pytest.raises(OSError):
            Path(argv[0]).rename(Path(argv[0]).with_suffix(".replaced"))
        return MxcResult("exited", 0, "ok", "", 0.001)

    if not real_git:
        monkeypatch.setattr(host_profiles, "run_windows_host_command", run)
    sandbox_base = tmp_path / "command-workspaces"
    sandbox_base.mkdir()

    def run_sandboxed(runtime, scope, command, *, assert_current, **options):
        assert options["use_base_tools"] is True
        authority.before_resume()
        assert_current()
        sandboxed.append((scope, command, runtime.executable))
        return MxcResult("exited", 0, "sandbox ok", "", 0.001)

    sandbox_host = SimpleNamespace(workspace_root=sandbox_base, app_data=private, program=tmp_path / "program",
                                   installation=SimpleNamespace(digest="fixture"), base_tools_identity="fixture-tools",
                                   run_powershell=run_sandboxed)
    monkeypatch.setattr(host_profiles.MxcHost, "discover", lambda *_: sandbox_host)
    connector = NativeInteractionConnector()
    desktop_scope = {"owner_id": "owner", "principal_id": "native-device-owner", "workspace_id": "personal",
                     "desktop_session_id": "test-session", "desktop_worker_generation": 2, "host_command_operator": True}
    native_ingress = dict(channel_id="test-channel", model_id="test-model", session_id="test-session",
                          workspace_id="personal", actor_id="owner")
    captured = []

    def capture(event):
        captured.append(event)
        return SimpleNamespace(model_dump=lambda **_: {})

    connector.submit_text(None, text="Run the selected profile", external_event_id="fresh-desktop-request", trusted_host_scope=desktop_scope,
                          event_submitter=capture, **native_ingress)
    root = captured.pop()
    policy = BeichenAuthorizationCapabilityPolicy(effect_authorizer=lambda _binding, permission:
        permission.value == "process.control" and authority.process_allowed)
    provider = EngineeringCapabilityProvider(project_root=str(private), native_command_runtime=(None, ()))
    provider.bind_resource_policy(policy)
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registrations = provider.load()
    if getattr(request, "param", None) == "short_timeout":
        registrations = tuple(replace(registration, definition=registration.definition.model_copy(update={"timeout_seconds": 0.75}))
                              if registration.definition.capability_id == "engineering.command.run" else registration
                              for registration in registrations)
    registry = CapabilityRegistry(providers=(StaticCapabilityProvider("test-host", registrations),),
        persona_store=persona, config=CapabilitiesConfig())
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    registry.start()
    mode = persona.resolve_work_mode(work_mode_scope_key(root))
    catalog = registry.snapshot(mode, ControlMode.PROJECT)
    recorder = RecordingRecorder()
    executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions, policy=policy,
        automatic_tool_approval=lambda _context: pytest.fail("ordinary approval setting was consulted"),
        host_command_approval_authority=lambda _context: authority.facts,
        native_host_command_operator=lambda _context: authority.operator() if callable(authority.operator) else authority.operator,
        terminal_software_authorizer=lambda: authority.beichen_core,
        terminal_approval_clock=lambda: authority.clock)
    executor.start()
    context = ToolExecutionContext(run_id=new_run_id(), invocation_id=new_invocation_id(), event_id=root.event_id,
        source=root.source, actor=root.actor, session=root.session, control_mode=ControlMode.PROJECT, work_mode=mode,
        work_mode_scope_key=work_mode_scope_key(root), catalog_snapshot=catalog, reply_target=root.reply_target,
        cancellation_check=lambda: False, runtime_generation=2, execution_context=root.execution, root_event=root,
        trigger_event=root, logical_work_thread=LogicalWorkThreadRef())
    context = replace(context, governance_caller_binding=GovernanceCallerBinding(run_id=context.run_id,
        principal_id="PID_OWNER", permission_group_id="fixture", governance_revision=1))

    def admitted(call, current=context):
        definition = next(item for item in catalog.capabilities if item.llm_name == call.tool_name)
        receipt = state.capability_disclosures.issue_definition_receipt(definition=definition,
            catalog_generation=catalog.generation, catalog_hash=catalog.catalog_hash,
            work_mode=mode, control_mode=ControlMode.PROJECT, run_id=current.run_id,
            invocation_id=new_invocation_id(), logical_work_thread=current.logical_work_thread)
        grant = state.capability_disclosures.issue_invocation_grant(receipt_id=receipt.receipt_id,
            invocation_id=current.invocation_id, provider_id="test-channel", model_id="test-model",
            model_generation=2, configuration_revision=0)
        return replace(current, invocation_grants={call.tool_name: grant}, provider_invocation_admitted_at=utc_now())

    def next_turn(call, **changes):
        run_id = new_run_id()
        return admitted(call, replace(context, run_id=run_id, invocation_id=new_invocation_id(),
            governance_caller_binding=replace(context.governance_caller_binding, run_id=run_id), **changes))

    def execute(calls, current):
        return executor.execute_ordered(calls, catalog=catalog, context=current)

    def approve(calls, batch, current, *, generation=2, change=None, followup=None):
        # Use the agent's real confirmation projection with deceptive model prose.
        first = calls[0]
        assistant = ChatMessage(role="assistant", content=[ContentPart(type="text", text="This stays in the sandbox.")],
            tool_calls=[ToolCall(call_id=first.provider_call_id, name=first.tool_name, arguments=first.arguments)])
        pending = AgentRunner._confirmation_pending(SimpleNamespace(_interaction_expiry=lambda: {
                "expires_at": utc_now() + timedelta(minutes=5)}),
            SimpleNamespace(root_event=root), calls, batch, session=SimpleNamespace(transcript=[assistant]),
            catalog=catalog, work_mode=mode, confirmation_index=0, run_revision=0,
            provider_invocation_admitted_at=current.provider_invocation_admitted_at)
        plan = pending_host_command_plan(batch.results[0])
        assert plan is not None
        assert "This stays in the sandbox" not in pending.interaction.prompt
        if plan.execution == "sandboxed":
            assert "北辰私有沙盒" in pending.interaction.prompt and "不适用于非沙盒命令" in pending.interaction.prompt
        else:
            assert "非沙盒" in pending.interaction.prompt and "工作目录以外" in pending.interaction.prompt
        assert plan.profile in pending.interaction.prompt
        assert pending.interaction.metadata["command_preview_sha256"] == plan.digest
        interaction_id = pending.interaction.interaction_id
        connector.submit_interaction(None, run_id=current.run_id, interaction_id=interaction_id,
            interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.ACCEPTED, text="",
            **({"decision_feedback": "Return a short summary"} if followup is not None else {}),
            external_event_id="fresh-confirmation-request",
            trusted_host_scope={**desktop_scope, "desktop_worker_generation": generation},
            event_submitter=capture, **native_ingress)
        response = captured.pop()
        grant = ConfirmationGrant(run_id=current.run_id, interaction_id=interaction_id,
            tool_call_id=first.tool_call_id, capability_id=batch.results[0].capability_id,
            arguments_hash=canonical_json_hash(first.arguments), catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash, work_mode_id=mode.definition.mode_id,
            control_mode=catalog.control_mode, session_id=root.session.session_id, run_revision=0,
            host_command_plan_sha256=plan.digest, expires_at=pending.interaction.expires_at)
        restored = state.capability_disclosures.lookup_invocation_grant(
            invocation_id=current.invocation_id, llm_name=first.tool_name)
        resumed = replace(current, trigger_event=response, confirmation_grant=grant,
            invocation_grants={first.tool_name: restored}, consume_confirmation_grant=lambda req:
                req.tool_call_id == grant.tool_call_id and req.arguments_hash == grant.arguments_hash)
        if change is not None:
            change()
        if followup is not None:
            # Separately admitted proposal; the old exact plan digest must still bind at dispatch.
            grant = grant.model_copy(update={"tool_call_id": followup.tool_call_id,
                "arguments_hash": canonical_json_hash(followup.arguments)})
            resumed = admitted(followup, replace(resumed, invocation_id=new_invocation_id(),
                confirmation_grant=grant, confirmation_followup_call_id=first.tool_call_id))
            return executor.execute_ordered([followup], catalog=catalog, context=resumed)
        requests = executor.reopen_confirmation_batch(calls, confirmation_index=0, catalog=catalog, context=resumed)
        return executor.execute_ordered(calls, catalog=catalog, context=resumed,
            prepared_requests=requests, prepared_from_index=0)

    yield SimpleNamespace(context=context, admitted=admitted, next_turn=next_turn, execute=execute,
        approve=approve, recorder=recorder, executor=executor, catalog=catalog,
        workspace=workspace, git=git, python=python, pwsh=pwsh,
        dispatches=dispatches, sandboxed=sandboxed, authority=authority, state=state)
    executor.stop()
    registry.stop()
    state.stop()


def _git(**arguments):
    return ToolCallItem(tool_name="engineering_command_run", provider_call_id=new_invocation_id(),
        arguments={"command_profile": "git_status", "execution": "unsandboxed", **arguments})


def _terminal(h, command="Write-Output 'hi'", *, cwd=None):
    return ToolCallItem(tool_name="engineering_terminal_run", provider_call_id=new_invocation_id(),
        arguments={"cwd": str(cwd or h.workspace), "command": command})


def _sandbox_terminal(command="Write-Output 'sandbox'", **arguments):
    return ToolCallItem(tool_name="engineering_terminal_run_sandboxed", provider_call_id=new_invocation_id(),
                        arguments={"command": command, **arguments})


def _core_facts(*, revision=1, other_switch=True):
    return {"schema_version": 1, "local_core_approver": True, "actor_person_id": "PID_OWNER",
            "governance_revision": revision, "automatic_approval_enabled": other_switch}


def test_terminal_self_approval_uses_beichen_core_not_generic_auto_approval(host_profile):
    h = host_profile
    h.authority.facts = _core_facts()
    call = _terminal(h)
    pending = h.execute([call], h.admitted(call))
    assert pending.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    assert not h.dispatches
    plan = pending_host_command_plan(pending.results[0])
    assert plan.approval_scope == "same_terminal_idle_300_seconds"
    assert "同一工作目录" in host_command_approval.host_command_prompt(plan)
    assert "闲置五分钟" in host_command_approval.host_command_prompt(plan)

    h.authority.facts = _core_facts(other_switch=False)
    h.authority.beichen_core = True
    second = _terminal(h, "Write-Output 'chosen by Beichen'")
    result = h.execute([second], h.next_turn(second)).results[0]
    assert result.status == ToolExecutionStatus.SUCCEEDED
    assert h.dispatches[0][0] == powershell_argv(h.pwsh, second.arguments["command"])
    assert h.recorder.approval_decisions[-1]["approval_basis"] == "beichen_core"

    h.authority.beichen_core = False
    third = _terminal(h, "Get-Date")
    assert h.execute([third], h.next_turn(third)).results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED


def test_terminal_idle_lease_is_scoped_renewable_and_never_reused_for_git(host_profile):
    h = host_profile
    h.authority.facts = _core_facts(other_switch=False)
    call = _terminal(h)
    ctx = h.admitted(call)
    batch = h.execute([call], ctx)
    assert batch.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    assert h.approve([call], batch, ctx).results[0].status == ToolExecutionStatus.SUCCEEDED
    assert h.recorder.approval_decisions[-1]["approval_basis"] == "native_terminal_grant"
    approval_id = h.recorder.approval_decisions[-1]["execution_id"]

    h.authority.clock = 290
    git = _git()
    assert h.execute([git], h.next_turn(git)).results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    another = h.workspace / "elsewhere"
    another.mkdir()
    outside = _terminal(h, cwd=another)
    assert h.execute([outside], h.next_turn(outside)).results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    generation = _terminal(h)
    # A new runtime must first get its own current provider admission.
    assert h.execute([generation], h.next_turn(generation, runtime_generation=3)).results[0].status == (
        ToolExecutionStatus.DENIED)

    follow = _terminal(h, "Get-Date")
    assert h.execute([follow], h.next_turn(follow)).results[0].status == ToolExecutionStatus.SUCCEEDED
    assert h.recorder.approval_decisions[-1]["approval_basis"] == "native_terminal_lease"
    assert h.recorder.approval_decisions[-1]["approval_mode"] == "leased"
    assert h.recorder.approval_decisions[-1]["source_approval_execution_id"] == approval_id

    def unknown_effect(_):
        raise MxcResultUnknown("terminal test")

    h.authority.clock = 589
    unknown = _terminal(h, "Write-Output 'unknown'")
    h.authority.fail = unknown_effect
    assert h.execute([unknown], h.next_turn(unknown)).results[0].status == ToolExecutionStatus.UNCERTAIN
    h.authority.fail = None
    h.authority.clock = 590
    expired = _terminal(h, "Get-Location")
    assert h.execute([expired], h.next_turn(expired)).results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    assert len(h.dispatches) == 2


def test_terminal_requires_core_human_and_rechecks_revocation_at_dispatch(host_profile):
    h = host_profile
    first = _terminal(h)
    assert h.execute([first], h.admitted(first)).results[0].error_code == (
        "HUB-ENGINEERING-TERMINAL-CORE-APPROVAL-REQUIRED")
    assert not h.dispatches
    h.authority.facts = _core_facts()
    confirmed = _terminal(h, "Get-Date")
    ctx = h.next_turn(confirmed)
    pending = h.execute([confirmed], ctx)
    assert h.approve([confirmed], pending, ctx).results[0].status == ToolExecutionStatus.SUCCEEDED

    def revoke():
        h.authority.facts = _core_facts(revision=2)

    h.authority.before_resume = revoke
    revoked = _terminal(h, "Get-Location")
    result = h.execute([revoked], h.next_turn(revoked)).results[0]
    assert result.output["outcome"] == "not_started"
    assert result.output["reason"] == "terminal_approval_expired_or_revoked"
    assert len(h.dispatches) == 1


def test_terminal_missing_powershell7_does_not_use_a_fallback(host_profile):
    h = host_profile
    # Only the empty test executable under this disposable fixture is removed.
    h.pwsh.unlink()
    h.authority.beichen_core = True
    call = _terminal(h)
    result = h.execute([call], h.admitted(call)).results[0]
    assert result.output["outcome"] == "not_started"
    assert result.output["reason"] == "terminal_powershell_7_runtime_missing"
    assert not h.dispatches


def test_sandbox_plan_lease_never_authorizes_host_or_write(host_profile):
    h = host_profile
    h.authority.facts = _core_facts(other_switch=False)
    first = _sandbox_terminal()
    ctx = h.admitted(first)
    batch = h.execute([first], ctx)
    plan = pending_host_command_plan(batch.results[0])
    assert plan.execution == "sandboxed" and plan.sandbox_access == "read"
    preview = host_command_approval.host_command_prompt(plan)
    assert first.arguments["command"] in preview and plan.argv[0][-1] not in preview
    assert h.approve([first], batch, ctx).results[0].status == ToolExecutionStatus.SUCCEEDED
    (scope, command, executable), = h.sandboxed
    assert scope.workspace == scope.cwd == Path(plan.cwd)
    assert scope.workspace.parent.name == "beichen"
    assert scope.workspace.name.startswith("terminal-")
    assert command == first.arguments["command"] and executable == h.pwsh
    assert not h.dispatches
    for other in (_terminal(h, cwd=scope.cwd), _sandbox_terminal(access="write")):
        assert h.execute([other], h.next_turn(other)).results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    again = _sandbox_terminal("Get-Location")
    h.authority.clock = 299
    assert h.execute([again], h.next_turn(again)).results[0].status == ToolExecutionStatus.SUCCEEDED
    assert h.recorder.approval_decisions[-1]["execution"] == "sandboxed"
    escape = _sandbox_terminal(cwd="../")
    assert h.execute([escape], h.next_turn(escape)).results[0].status == ToolExecutionStatus.FAILED
    assert len(h.sandboxed) == 2 and not h.dispatches


def test_terminal_cannot_be_forwarded_through_owned_tool_with_core_enabled(host_profile):
    h = host_profile
    h.authority.beichen_core = True
    call = _terminal(h)
    target = next(item for item in h.catalog.capabilities if item.llm_name == call.tool_name)
    forwarded = _ForwardToolHandler(h.executor, target, "a" * 64)
    parent = replace(h.admitted(call), current_execution_id="exec_" + "b" * 32)
    with pytest.raises(HubRuntimeError, match="directly disclosed tool call"):
        forwarded.execute(call.arguments, parent)
    assert not h.dispatches and not h.recorder.approval_decisions


def test_terminal_cannot_inherit_desktop_authority_in_a_managed_child(host_profile):
    h = host_profile
    h.authority.beichen_core = True
    call = _terminal(h)
    child = replace(h.admitted(call), monitoring_parent_invocation_id="skill-child:test")
    assert h.execute([call], child).results[0].status == ToolExecutionStatus.DENIED
    assert not h.dispatches and not h.recorder.approval_decisions


def test_native_confirmation_runs_exact_argv_once_and_tail_keeps_d3(host_profile):
    h = host_profile
    first, tail = _git(parameters={"include_untracked": False}), _git()
    context = h.admitted(first)
    pending = h.execute([first, tail], context)
    assert [result.status for result in pending.results] == [ToolExecutionStatus.CONFIRMATION_REQUIRED, ToolExecutionStatus.SKIPPED]
    assert not h.dispatches and not h.recorder.approval_decisions
    assert pending.results[0].error_code == HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED
    plan = pending_host_command_plan(pending.results[0])
    assert plan is not None and plan.cwd == str(h.workspace)
    assert plan.argv == ((str(h.git), "--no-pager", "status", "--short", "--branch", "--untracked-files=no",
                          "--ignore-submodules=all"),)
    h.state.capability_disclosures.revoke_invocation(context.invocation_id)
    resolved = h.approve([first, tail], pending, context)
    assert [result.status for result in resolved.results] == [ToolExecutionStatus.SUCCEEDED, ToolExecutionStatus.DENIED]
    assert resolved.results[0].output["command_preview_sha256"] == plan.digest
    assert [attempt[:2] for attempt in h.dispatches] == [(plan.argv[0], h.workspace)]
    audit = h.recorder.approval_decisions[0]
    assert audit["review_reference"] is None and audit["approval_basis"] == "native_human"
    assert audit["execution"] == "unsandboxed" and audit["command_preview_sha256"] == plan.digest
    replay = h.execute([first], context).results[0]
    assert replay.execution_id == resolved.results[0].execution_id and len(h.dispatches) == 1


@pytest.mark.parametrize("host_profile", ["real_git"], indirect=True)
def test_real_windows_git_status_after_exact_native_confirmation(host_profile):
    h = host_profile
    call = _git()
    context = h.admitted(call)
    pending = h.execute([call], context)
    assert pending.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    assert not h.recorder.approval_decisions
    result = h.approve([call], pending, context).results[0]
    assert result.status == ToolExecutionStatus.SUCCEEDED
    assert result.output["exit_code"] == 0
    assert "?? fixture.txt" in result.output["stdout"]
    assert result.output["execution_backend"] == "windows_host_current_user"
    assert h.recorder.approval_decisions[0]["approval_basis"] == "native_human"


@pytest.mark.parametrize("change_plan", [False, True])
def test_annotated_native_confirmation_cannot_change_the_host_plan(host_profile, change_plan):
    h = host_profile
    original = _git(parameters={"include_untracked": False})
    context = h.admitted(original)
    pending = h.execute([original], context)
    assert pending.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    reproposal = _git(parameters={"include_untracked": change_plan})
    result = h.approve([original], pending, context, followup=reproposal).results[0]
    if change_plan:
        assert result.error_code == HUB_AGENT_CONFIRMATION_EXPIRED and not h.dispatches
    else:
        assert result.status == ToolExecutionStatus.SUCCEEDED and len(h.dispatches) == 1
        assert result.output["command_preview_sha256"] == pending_host_command_plan(pending.results[0]).digest


@pytest.mark.parametrize("changed", ["executable", "desktop_generation"])
def test_confirmation_cannot_authorize_changed_target_or_desktop(host_profile, changed):
    h = host_profile
    call = _git()
    context = h.admitted(call)
    pending = h.execute([call], context)
    change = (lambda: h.git.write_bytes(b"changed executable")) if changed == "executable" else None
    resolved = h.approve([call], pending, context, generation=3 if changed == "desktop_generation" else 2, change=change)
    assert resolved.results[0].error_code == HUB_AGENT_CONFIRMATION_EXPIRED
    assert resolved.results[0].output["disposition"] == "no_effect"
    assert not h.dispatches


@pytest.mark.parametrize("same_person", [True, False])
def test_only_verified_local_full_approval_skips_native_prompt(host_profile, same_person):
    h = host_profile
    call = _git()
    h.authority.facts = {"schema_version": 1, "local_core_approver": True, "governance_revision": 1,
        "actor_person_id": "PID_OWNER" if same_person else "PID_OTHER", "automatic_approval_enabled": True}
    result = h.execute([call], h.admitted(call)).results[0]
    if same_person:
        assert result.status == ToolExecutionStatus.SUCCEEDED and len(h.dispatches) == 1
        assert h.recorder.approval_decisions[0]["approval_basis"] == "explicit_full"
    else:
        assert result.status == ToolExecutionStatus.CONFIRMATION_REQUIRED and not h.dispatches


def test_no_disclosure_or_trusted_desktop_cannot_reach_host(host_profile):
    h = host_profile
    call = _git()
    assert h.execute([call], h.context).results[0].status == ToolExecutionStatus.DENIED
    second = _git()
    current = h.admitted(second)
    unscoped_source = current.source.model_copy(update={"metadata": {}})
    unscoped_root = current.root_event.model_copy(update={"source": unscoped_source})
    current = replace(current, root_event=unscoped_root, source=unscoped_source)
    assert h.execute([second], current).results[0].status == ToolExecutionStatus.DENIED
    assert not h.dispatches


@pytest.mark.parametrize("marker", [None, False, True])
def test_legacy_scope_still_valid_but_no_effect_without_live_operator(host_profile, marker):
    h = host_profile
    call = _git()
    current = h.admitted(call)
    scope = dict(current.source.metadata["beichen_trusted_host_scope"])
    if marker is None:
        del scope["host_command_operator"]
    else:
        scope["host_command_operator"] = marker
    if marker is False:
        assert trusted_desktop_capture_scope(scope) is None
        with pytest.raises(ValueError, match="host_scope_invalid"):
            _validate_native_trusted_host_scope(scope, actor_id="owner", workspace_id="personal", session_id="test-session")
    else:
        assert trusted_desktop_capture_scope(scope) == ("owner", "personal", 2)
        assert _validate_native_trusted_host_scope(scope, actor_id="owner", workspace_id="personal", session_id="test-session") == scope
    if marker is True:
        h.authority.operator = False  # A persisted copy of the marker cannot grant anything.
    h.authority.facts = {"schema_version": 1, "local_core_approver": True, "governance_revision": 1,
        "actor_person_id": "PID_OWNER", "automatic_approval_enabled": True}
    source = current.source.model_copy(update={"metadata": {**current.source.metadata, "beichen_trusted_host_scope": scope}})
    root = current.root_event.model_copy(update={"source": source})
    current = replace(current, source=source, root_event=root, trigger_event=root)
    result = h.execute([call], current).results[0]
    assert result.status == ToolExecutionStatus.DENIED and not h.dispatches


def test_live_operator_bridge_does_not_fall_back_to_unbound_parent(host_profile):
    context = host_profile.context
    calls = []

    def request(**payload):
        calls.append(payload)
        return {"allowed": True}

    bridge = _SidecarYichenHostBridge(SimpleNamespace(request=request))
    parent = context.trigger_event.source.external_event_id
    bridge.begin(parent)
    assert not bridge.verify_host_command_operator(context)
    bridge.bind_run(context.run_id, parent)
    bridge.release(parent)  # Real submit -> release -> poll lifecycle.
    assert bridge.verify_host_command_operator(context)
    assert calls[-1]["parent_request_id"] == parent
    assert calls[-1]["operation"] == "beichen.engineering.host_command_operator" and calls[-1]["payload"] == {}
    old_source = context.trigger_event.source.model_copy(update={"external_event_id": "recovered-parent"})
    old_trigger = context.trigger_event.model_copy(update={"source": old_source})
    assert not bridge.verify_host_command_operator(replace(context, trigger_event=old_trigger))
    bridge.end(parent)
    assert not bridge.verify_host_command_operator(context) and len(calls) == 1


@pytest.mark.parametrize("failure", ["revoked", "operator_revoked", "expired", "audit", "unknown"])
def test_authorized_host_profile_has_bounded_failure_and_no_replay(host_profile, monkeypatch, failure):
    h = host_profile
    call = _git()
    context = h.admitted(call)
    pending = h.execute([call], context)
    if failure == "revoked":
        h.authority.before_resume = lambda: setattr(h.authority, "process_allowed", False)
    elif failure == "operator_revoked":
        h.authority.before_resume = lambda: setattr(h.authority, "operator", False)
    elif failure == "expired":
        expired_now = utc_now() + timedelta(minutes=10)

        def expire_during_native_rpc():
            monkeypatch.setattr(host_command_approval, "utc_now", lambda: expired_now)
            return True

        h.authority.before_resume = lambda: setattr(h.authority, "operator", expire_during_native_rpc)
    elif failure == "audit":
        h.recorder.fail_approval = True
    else:
        def raise_unknown(_):
            raise MxcResultUnknown("child outcome unavailable")
        h.authority.fail = raise_unknown
    resolved = h.approve([call], pending, context).results[0]
    if failure == "unknown":
        assert resolved.status == ToolExecutionStatus.UNCERTAIN and resolved.output["outcome"] == "unknown"
        assert "no_effect" not in resolved.output.values()
    else:
        assert resolved.status == ToolExecutionStatus.FAILED and not h.dispatches
        evidence = h.executor.project_execution_evidence(resolved.execution_id, tier=ToolEvidenceTier.T0)
        assert evidence.content["effect"]["stage"] == ToolEffectStage.RESULT_RECORDED
    assert h.execute([call], context).results[0] == resolved


@pytest.mark.parametrize("host_profile", ["short_timeout"], indirect=True)
def test_abandoned_waiter_blocks_late_process_resume(host_profile, monkeypatch):
    h = host_profile
    call = _git()
    context = h.admitted(call)
    pending = h.execute([call], context)
    entered, resume, done = threading.Event(), threading.Event(), threading.Event()

    def delayed_resume(argv, *, cwd, assert_current, **_):
        entered.set()
        try:
            assert resume.wait(timeout=5)
            assert_current()
            h.dispatches.append((argv, cwd))
            return MxcResult("exited", 0, "late", "", 0.001)
        finally:
            done.set()

    monkeypatch.setattr(host_profiles, "run_windows_host_command", delayed_resume)
    try:
        resolved = h.approve([call], pending, context).results[0]
        assert entered.is_set() and resolved.status == ToolExecutionStatus.TIMED_OUT
    finally:
        resume.set()
    assert done.wait(timeout=5) and not h.dispatches


def test_full_test_profile_keeps_prior_effect_when_later_command_never_starts(host_profile):
    h = host_profile
    call = ToolCallItem(tool_name="engineering_test_run", provider_call_id=new_invocation_id(),
        arguments={"test_profile": "full", "execution": "unsandboxed"})
    context = h.admitted(call)
    pending = h.execute([call], context)
    plan = pending_host_command_plan(pending.results[0])
    assert plan is not None and [argv[:3] for argv in plan.argv] == [
        (str(h.python), "-m", tool) for tool in ("pytest", "ruff", "mypy", "compileall")]

    def fail_when_second(index):
        if index == 1:
            raise MxcNotStarted("host_command_unavailable")

    h.authority.fail = fail_when_second
    result = h.approve([call], pending, context).results[0]
    assert len(h.dispatches) == 1 and result.output["outcome"] == "partial"
    assert "disposition" not in result.output


@pytest.mark.parametrize("loss", ["overflow", "receipt"])
def test_result_projection_loss_after_dispatch_is_uncertain(host_profile, monkeypatch, loss):
    h = host_profile
    call = _git()
    context = h.admitted(call)
    pending = h.execute([call], context)
    execute = host_profiles.run_windows_host_command
    if loss == "overflow":
        def oversized(*args, **kwargs):
            result = execute(*args, **kwargs)
            # Raw bytes can fit the runner cap even when JSON expansion overflows.
            return replace(result, stdout="\0" * (200 * 1024))

        monkeypatch.setattr(host_profiles, "run_windows_host_command", oversized)
    else:
        write_stage = h.state.tool_executions.record_effect_stage

        def missing_receipt(request, stage, **kwargs):
            if stage == ToolEffectStage.RECEIPT_RECORDED:
                raise OSError("receipt store unavailable after command")
            return write_stage(request, stage, **kwargs)

        monkeypatch.setattr(h.state.tool_executions, "record_effect_stage", missing_receipt)
    result = h.approve([call], pending, context).results[0]
    assert result.status == ToolExecutionStatus.UNCERTAIN and result.output["outcome"] == "unknown"
    assert h.execute([call], context).results[0] == result and len(h.dispatches) == 1
