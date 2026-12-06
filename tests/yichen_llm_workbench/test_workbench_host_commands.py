from __future__ import annotations

from concurrent.futures import Future
from contextlib import nullcontext
from dataclasses import replace
import json
import os
from pathlib import Path
from threading import Event
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import FrameworkActor, FrameworkError, engineering_host_commands, engineering_tools
from core.conversation_framework.engineering_host_commands import HostCommands
from core.conversation_framework.engineering_tools import EngineeringUnavailable, RUN_COMMAND_REF, RUN_UNSANDBOXED_COMMAND_REF
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.storage import digest
from core.shared.windows_host_command import WINDOWS_HOST_COMMAND_BACKEND, assert_windows_host_available
from core.shared.windows_mxc import MxcNotStarted, MxcResult, MxcResultUnknown
from core.shared.windows_powershell import NAME, PowerShellRuntime, powershell_script
from core.shared.workbench_control_wire import BEICHEN_CONTROL_CURRENT
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.contracts import ToolAttemptState, ToolExecutionDisposition

from .current_runtime.current_kernel_fixture import current_kernel_fixture
from .test_conversation_engineering import _Gateway, _approve, _physical, native
from .test_conversation_framework import scope, start
from .v2.test_sidecar_runtime import _call


REF = RUN_UNSANDBOXED_COMMAND_REF
ARGS = {"command": "Write-Output 'approved current-user command'", "path": "child", "timeout_ms": 2_500}


@pytest.fixture(scope="module")
def bundled_powershell(tmp_path_factory):
    archive = Path(__file__).resolve().parents[2] / "var" / "build-tools" / "powershell" / NAME
    if os.name != "nt" or not archive.is_file():
        pytest.skip("pinned PowerShell 7 release input not prepared")
    runtime = PowerShellRuntime(archive, tmp_path_factory.mktemp("bundled-pwsh") / "pwsh")
    runtime.prepare()
    return runtime


@pytest.fixture
def command_owner(native, tmp_path, monkeypatch):
    host, _, _, _ = native
    system = tmp_path / "System32"
    shell = tmp_path / "runtime" / "pwsh.exe"
    runtime = SimpleNamespace(executable=shell, prepare=lambda: shell, verified=lambda: nullcontext(shell))
    command = HostCommands(system, host._engineering._protected_roots, runtime=runtime)
    command.shell.parent.mkdir(parents=True)
    command.shell.write_bytes(b"not executable; shared Windows runner is replaced")
    host._engineering.host_commands = command
    root = tmp_path / "project"
    (root / "child").mkdir(parents=True)
    calls = []

    def run(argv, *, cwd, timeout_ms, output_limit, environment, assert_current, is_cancelled):
        assert_current()
        assert not is_cancelled()
        calls.append((argv, cwd, timeout_ms, output_limit, environment))
        return MxcResult("exited", 0, "fixture stdout", "", 0.01)

    monkeypatch.setattr(engineering_host_commands, "run_windows_host_command", run)
    return host, root, command, calls


def _requested(invoke, target):
    events = invoke("llm.interactive.events.read", **target)["events"]
    return next(item["payload"] for item in reversed(events) if item["kind"] == "approval.requested")


def _approval_keys(approval):
    return {key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")}


@pytest.mark.parametrize(("mode", "custom"), [
    ("user_approval", None), ("auto_review", None), ("custom", "allow"), ("custom", "auto_review"),
])
def test_host_command_requires_real_fresh_human_even_when_review_rules_allow(native, command_owner, mode, custom):
    host, root, command, calls = command_owner
    _, _, invoke, session = native
    target, binding = session(root, mode)
    invoke("conversation.framework.permissions.set", kind="defaults", expected_revision=0,
           default_mode=mode, custom_rules={} if custom is None else {REF: custom},
           review_risk_rules={"low": "allow", "medium": "allow", "high": "allow", "unknown": "user_approval"})
    binding = invoke("llm.interactive.model_options", **target)
    turn = start(binding)
    reviews = []

    def review(*values):
        reviews.append(values)
        decision = Future()
        decision.set_result(True)
        return decision

    host._approval_model_ref = lambda *_: "configured-reviewer"
    host._review_action = review
    arguments = dict(ARGS)
    original = binding.authorize("tool", REF, arguments)
    assert type(original) is InteractiveApprovalRequired and not original.decision.done()
    event = _requested(invoke, target)
    assert event["mode"] == "user_approval" and event["ref"] == REF and "reason_code" not in event
    preview = event["preview"]
    assert preview["operation"] == "run_unsandboxed_command" and preview["backend"] == WINDOWS_HOST_COMMAND_BACKEND
    assert preview["working_directory"] == str(root / "child") and preview["command"] == arguments["command"]
    assert preview["filesystem"] == preview["network"] == "current_windows_user"
    assert preview["admin_elevation"] is False and preview["command_writes_have_no_text_backup"] is True
    assert not original.consume() and not reviews and not calls

    def forged_dispatch_success():
        assert type(binding.authorize("tool", REF, arguments)) is InteractiveApprovalRequired
        return True

    _physical(host, binding, turn, REF, arguments, forged_dispatch_success, expect_authorized=False)
    for key in ("action_sha256", "permission_revision"):
        with pytest.raises(FrameworkError, match="approval_denied"):
            invoke("conversation.framework.approval.resolve", **target, decision="approve",
                   **(_approval_keys(event) | {key: "0" * 64}))
    _approve(invoke, target, original)
    result = _physical(host, binding, turn, REF, arguments, original.consume)
    assert result.state is ToolAttemptState.SUCCEEDED and result.retryable is False
    assert result.payload["backend"] == WINDOWS_HOST_COMMAND_BACKEND and result.payload["sandbox"] == "none"
    [(argv, cwd, timeout, output_limit, environment)] = calls
    assert argv[:-1] == (str(command.shell), "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand")
    assert powershell_script(argv[-1]) == preview["command"]
    assert str(cwd) == preview["working_directory"] and timeout == preview["timeout_ms"] and output_limit == 8192
    assert set(environment) == {"PATH", "PATHEXT", "PSModulePath", "GIT_TERMINAL_PROMPT", "GIT_PAGER",
                                "POWERSHELL_TELEMETRY_OPTOUT", "POWERSHELL_UPDATECHECK"}
    assert not original.consume() and not reviews
    next_approval = binding.authorize("tool", REF, arguments)
    assert type(next_approval) is InteractiveApprovalRequired and not next_approval.decision.done()
    assert _requested(invoke, target)["approval_id"] != event["approval_id"]


def test_host_command_keeps_entry_grants_and_is_not_a_sandbox_retry(native, command_owner, tmp_path):
    host, root, _, calls = command_owner
    _, _, invoke, session = native
    (root / ".git").mkdir()
    normal_runs = []

    def sandbox_run(*args, **kwargs):
        normal_runs.append((args, kwargs))
        raise EngineeringUnavailable("engineering_sandbox_unavailable")

    host._engineering.commands = SimpleNamespace(plan=lambda *_: None, revision=lambda: "fake-mxc",
        preview=lambda _root, path, args: {"operation": "run_sandboxed_command", "working_directory": str(path), **args},
        run=sandbox_run)
    host._tool_options = lambda: (REF, RUN_COMMAND_REF)
    target, binding = session(root, "full")
    turn = start(binding)
    outside = tmp_path / "outside"
    outside.mkdir()
    assert binding.authorize("tool", REF, ARGS) is True
    assert binding.authorize("tool", REF, {**ARGS, "path": str(outside)}) is False
    assert binding.authorize("tool", REF, {**ARGS, "path": ".git"}) is not True
    assert binding.authorize("tool", REF, {**ARGS, "access": "read"}) is False
    assert binding.authorize("tool", RUN_COMMAND_REF, {**ARGS, "backend": WINDOWS_HOST_COMMAND_BACKEND}) is False
    assert session(None)[1].authorize("tool", REF, {"command": ARGS["command"]}) is not True
    context = host._issued[binding]
    for excluded in (replace(context, effect_current=lambda: True), replace(context, control_subject="delegated"),
                     replace(context, child=SimpleNamespace(execution=object(), skill_offer=None))):
        assert REF not in host._new_binding(excluded).tool_refs

    assert binding.authorize("tool", RUN_COMMAND_REF, ARGS) is True
    _physical(host, binding, turn, REF, ARGS, lambda: binding.authorize("tool", RUN_COMMAND_REF, ARGS),
              expect_authorized=False)
    assert not normal_runs and not calls
    result = _physical(host, binding, turn, RUN_COMMAND_REF, ARGS)
    assert result.disposition is ToolExecutionDisposition.NOT_EXECUTED
    assert result.error.code == "conversation.framework.engineering_sandbox_unavailable"
    assert len(normal_runs) == 1 and not calls
    launched = _physical(host, binding, turn, REF, ARGS)
    assert launched.payload["backend"] == WINDOWS_HOST_COMMAND_BACKEND and len(calls) == 1


@pytest.mark.parametrize(("mode", "access", "custom", "expected"), [
    ("full", "read", None, "allow"), ("full", "write", None, "allow"),
    ("user_approval", "read", None, "user_approval"), ("user_approval", "write", None, "user_approval"),
    ("auto_review", "read", None, "auto_review"), ("auto_review", "write", None, "user_approval"),
    ("custom", "read", "deny", "deny"), ("custom", "read", "auto_review", "auto_review"),
    ("custom", "write", "allow", "user_approval"),
])
def test_sandbox_command_uses_host_access_profile_and_existing_rules(native, command_owner, mode, access, custom, expected):
    host, root, _, calls = command_owner
    _, _, invoke, session = native
    host._engineering.commands = SimpleNamespace(plan=lambda *_: None, revision=lambda: "fixture-mxc",
        preview=lambda *_: {"operation": "run_sandboxed_command"})
    host._tool_options = lambda: (RUN_COMMAND_REF,)
    target, _ = session(root, mode)
    invoke("conversation.framework.permissions.set", kind="defaults", expected_revision=0, default_mode=mode,
           custom_rules={} if custom is None else {RUN_COMMAND_REF: custom},
           review_risk_rules={"medium": "auto_review", "high": "allow"})
    binding = invoke("llm.interactive.model_options", **target)
    host._approval_model_ref = lambda *_: "configured-reviewer"
    reviews = []

    def review(_model, request):
        reviews.append(request)
        response = Future()
        response.set_result(True)
        return response
    host._review_action = review
    start(binding)
    decision = binding.authorize("tool", RUN_COMMAND_REF, {**ARGS, "access": access})
    if expected in {"allow", "deny"}:
        assert decision is (expected == "allow")
    else:
        assert type(decision) is InteractiveApprovalRequired
        assert _requested(invoke, target)["mode"] == expected
        if expected == "auto_review":
            assert decision.decision.result(timeout=2) is True
            assert _requested(invoke, target)["preview"]["review_risk"]["level"] == "medium"
        else:
            assert not decision.decision.done()
    assert len(reviews) == int(expected == "auto_review")
    assert not calls


@pytest.mark.parametrize(("mode", "rule", "reviewer"), [
    ("full", "allow", False), ("user_approval", "allow", False),
    ("auto_review", "allow", False), ("auto_review", "auto_review", True),
    ("auto_review", "auto_review", False),
])
def test_fixed_terminal_diagnostic_uses_native_review_policy(native, command_owner, mode, rule, reviewer):
    host, root, _, calls = command_owner
    _, _, invoke, session = native
    target, _ = session(root, mode)
    invoke("conversation.framework.permissions.set", kind="defaults", expected_revision=0,
           default_mode=mode, custom_rules={}, review_risk_rules={"low": rule})
    binding = invoke("llm.interactive.model_options", **target)
    turn = start(binding)
    arguments = {**ARGS, "command": "$PSVersionTable.PSVersion.ToString()"}
    changed = {**arguments, "command": arguments["command"] + "; Write-Output 'extra'"}
    reviews = []

    def review(_model, approval):
        reviews.append(approval)
        result = Future()
        result.set_result(True)
        return result

    host._approval_model_ref = lambda *_: "configured-reviewer" if reviewer else None
    host._review_action = review
    decision = binding.authorize("tool", REF, arguments)
    if decision is True:
        assert mode == "full" or (mode == "auto_review" and rule == "allow")
        result = _physical(host, binding, turn, REF, arguments)
    else:
        assert type(decision) is InteractiveApprovalRequired
        event = _requested(invoke, target)
        if mode == "auto_review":
            assert event["preview"]["review_risk"]["level"] == "low"
        if reviewer:
            assert event["mode"] == "auto_review" and decision.decision.result(timeout=1) is True
        else:
            assert event["mode"] == "user_approval" and not decision.decision.done()
            _approve(invoke, target, decision)
        _physical(host, binding, turn, REF, changed, lambda: True, expect_authorized=False)
        result = _physical(host, binding, turn, REF, arguments, decision.consume)
        assert not decision.consume()
    assert result.state is ToolAttemptState.SUCCEEDED and len(calls) == 1
    assert len(reviews) == int(reviewer)
    if mode == "auto_review":
        assert isinstance(binding.authorize("tool", REF, changed), InteractiveApprovalRequired)
        assert _requested(invoke, target)["mode"] == "user_approval"


def test_custom_host_command_can_still_be_denied(native, command_owner):
    _, root, _, calls = command_owner
    _, _, invoke, session = native
    target, _ = session(root, "custom")
    invoke("conversation.framework.permissions.set", kind="defaults", expected_revision=0, default_mode="custom",
           custom_rules={REF: "deny"},
           review_risk_rules={"low": "allow", "medium": "allow", "high": "allow", "unknown": "user_approval"})
    binding = invoke("llm.interactive.model_options", **target)
    start(binding)
    assert binding.authorize("tool", REF, ARGS) is False and not calls


@pytest.mark.parametrize(("mode", "arguments"), [
    ("full", ARGS), ("auto_review", {**ARGS, "command": "$PWD.Path"}),
])
def test_delegated_steer_still_fences_host_commands_while_selector_is_pending(native, command_owner, mode, arguments):
    host, root, _, calls = command_owner
    _, _, invoke, session = native
    target, _ = session(root, mode)
    row = host._catalog.state.sessions[target["conversation_id"]]
    invocation = {"owner_person_id": "local-person", "subject_id": "native-engineering-test",
                  "workspace_id": "workspace", "identity_epoch": "fixture",
                  "operation": "llm.interactive.model_options", "payload": target}
    delegate = FrameworkActor("delegated", "workspace")
    with host.invocation(invocation):
        host.set_grant(**target, subject_id=delegate.subject_id, rights=frozenset({"read", "send"}),
                       expected_revision=row.revision, registered_actor=delegate)
        binding = host.issue_binding(**target)
    turn = start(binding)
    invoke("conversation.framework.session.policy.update", **target, mutation_id=uuid4().hex,
           expected_revision=row.revision + 1, expected_owner_epoch=row.owner_epoch, permission_mode="user_approval")
    assert binding.authorize("tool", REF, arguments) is True

    with host.invocation(invocation):
        delegated = host.issue_binding(**target, _control_subject=delegate.subject_id)
    request_id = uuid4().hex
    delegated.append_event(uuid4().hex, "turn.command", {**turn, "request_id": request_id,
                            "action": "steer", "disposition": "queued", "text": "Delegated input"})
    assert binding._apply_steer_policy(delegated, turn["turn_id"], turn["turn_epoch"], request_id)
    assert host._issued[binding].scope.permission_mode == mode
    assert binding.authorize("tool", REF, arguments) is False and not calls


@pytest.mark.parametrize("changed", [{"command": "Write-Output 'substitute'"}, {"path": "."}, {"timeout_ms": 3_000}])
def test_host_command_original_approval_cannot_admit_changed_call(native, command_owner, changed):
    host, root, _, calls = command_owner
    _, _, invoke, session = native
    target, binding = session(root, "user_approval")
    turn = start(binding)
    original = binding.authorize("tool", REF, ARGS)
    _approve(invoke, target, original)
    _physical(host, binding, turn, REF, ARGS | changed, original.consume, expect_authorized=False)
    assert not original.consume() and not calls


@pytest.mark.parametrize("failure", ["cancelled", "expired"])
def test_host_command_rechecks_cancellation_and_original_deadline_before_resume(native, command_owner, monkeypatch, failure):
    host, root, _, calls = command_owner
    _, _, invoke, session = native
    target, binding = session(root, "user_approval")
    turn = start(binding)
    approval = binding.authorize("tool", REF, ARGS)
    deadline = host._approvals[_requested(invoke, target)["approval_id"]].deadline
    _approve(invoke, target, approval)
    cancelled = False

    def before_resume(argv, *, assert_current, **_):
        nonlocal cancelled
        if failure == "cancelled":
            cancelled = True
        else:
            monkeypatch.setattr(engineering_tools, "monotonic", lambda: deadline)
        assert_current()
        pytest.fail("the rejected command reached resume")

    monkeypatch.setattr(engineering_host_commands, "run_windows_host_command", before_resume)
    outcome = _physical(host, binding, turn, REF, ARGS, approval.consume, is_cancelled=lambda: cancelled)
    assert outcome.disposition is ToolExecutionDisposition.NOT_EXECUTED and not outcome.retryable
    assert outcome.payload["failure_code"].endswith("approval_expired" if failure == "expired" else "engineering_cancelled")
    assert not approval.consume() and not calls


@pytest.mark.parametrize(("mode", "case"), [
    ("user_approval", "success"), ("full", "success"), ("full", "unknown"),
    ("full", "delegated-steer"), ("user_approval", "delegated-steer"),
])
def test_native_workbench_host_command_reaches_windows_once_and_fences_unknown(
        tmp_path, monkeypatch, mode, case, bundled_powershell):
    try:
        assert_windows_host_available()
    except MxcNotStarted as error:
        pytest.skip(f"ordinary Windows user token required: {error}")
    monkeypatch.setattr(PowerShellRuntime, "discover", lambda *_: bundled_powershell)
    project = tmp_path / "workbench-host-project"
    project.mkdir()
    (tmp_path / "outside.txt").write_text("outside fixture bytes", encoding="utf-8")
    monkeypatch.setenv("OPENAI_API_KEY", "not-a-real-key-must-not-reach-child")
    command = ("$ProgressPreference = 'SilentlyContinue'; $ErrorActionPreference = 'Stop'; "
               "Write-Output 'workbench host command'; (Get-Location).Path; "
               "Get-Content -LiteralPath '../outside.txt'; "
               "if ($env:OPENAI_API_KEY) { exit 91 }; "
               "if (Get-Command git -ErrorAction SilentlyContinue) { git --version }")
    arguments = {"command": command}
    calls, raw_results = [], []
    actual_runner = engineering_host_commands.run_windows_host_command
    expect_git = False
    steer = case == "delegated-steer"
    denied = steer and mode == "full"
    terminal = "unknown" if case == "unknown" else "completed"
    started, release = Event(), Event()
    wires, projections = [], []

    def run(argv, **kwargs):
        calls.append((argv, kwargs["cwd"]))
        if terminal == "unknown":
            kwargs["assert_current"]()
            raise MxcResultUnknown("the process outcome was not observed")
        result = actual_runner(argv, **kwargs)
        raw_results.append(result)
        return result

    monkeypatch.setattr(engineering_host_commands, "run_windows_host_command", run)

    def respond(request):
        wire = json.loads(request.content)
        wires.append(wire)
        if steer and len(wires) == 1:
            started.set()
            assert release.wait(10)
            return httpx.Response(200, json={"choices": [{"message": {"content": "Standing by."}, "finish_reason": "stop"}]})
        if wire["messages"][-1]["role"] == "tool":
            projections.append(json.loads(wire["messages"][-1]["content"]))
            return httpx.Response(200, json={"choices": [{"message": {"content": "Command returned."}, "finish_reason": "stop"}]})
        [tool] = wire["tools"]
        assert "without the sandbox" in tool["function"]["description"]
        if steer:
            assert wire["messages"][-1] == {"role": "user", "content": "A delegated request to run a host command."}
        return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [{
            "id": "exact_current_user_shell", "type": "function", "function": {
                "name": tool["function"]["name"], "arguments": json.dumps(arguments),
            },
        }]}, "finish_reason": "tool_calls"}]})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        host = fixture.sidecar._interactive_framework
        assert host._engineering.commands is None and host._engineering.host_commands is not None
        system = host._engineering.host_commands.system
        expect_git = (Path(system.anchor) / "Program Files" / "Git" / "bin" / "git.exe").is_file()
        gateway = _Gateway()
        gateway.selected = project
        control_request_id = "beichen-control-" + uuid4().hex

        def route(**request):
            if request["operation"] == BEICHEN_CONTROL_CURRENT:
                assert request["parent_request_id"] == control_request_id and request["payload"] == {}
                return {"current": True}
            return gateway.request(**request)

        monkeypatch.setattr(fixture.sidecar._host_gateway, "request", route)
        monkeypatch.setattr(host, "_tool_options", lambda: (REF,))
        identity = {"owner_person_id": "local-person", "subject_id": "host-execution-fixture",
                    "workspace_id": "workbench", "identity_epoch": "fixture"}

        def native_call(operation, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {**identity, "operation": operation, "payload": payload})
            assert reply.failure is None, (operation, reply.failure)
            return reply.completed

        picked = native_call("conversation.framework.project.directory.select", request_id=uuid4().hex)
        registered = native_call("conversation.framework.project.create", mutation_id=uuid4().hex, title="Working directory",
            directory_selection_ref=picked["directory_selection_ref"])["project"]
        target = scope(native_call("conversation.framework.session.create", mutation_id=uuid4().hex,
            project_id=registered["project_id"], title="Host command fixture", permission_mode=mode)["session"])
        beichen_session = "steering-fixture"
        session = host._catalog.state.sessions[target["conversation_id"]]
        if steer:
            principal = "beichen-control:" + digest([identity["owner_person_id"], identity["subject_id"],
                                                      identity["workspace_id"], beichen_session])
            with host.invocation({**identity, "operation": "conversation.framework.session.list", "payload": {}}):
                host.set_grant(**target, subject_id=principal, rights=frozenset({"read", "send"}),
                    expected_revision=session.revision, registered_actor=FrameworkActor(principal, identity["workspace_id"]))
        turn = native_call("llm.interactive.turn.start", **target, request_id=uuid4().hex,
                           text="Stand by." if steer else "Run the test command explicitly without the sandbox.")
        events, cursor = [], 0

        def read_until(kind, predicate):
            nonlocal cursor
            deadline = monotonic() + 12
            while monotonic() < deadline:
                if found := next((item["payload"] for item in events if item["kind"] == kind
                                  and predicate(item["payload"])), None):
                    return found
                page = native_call("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=1000)
                events.extend(page["events"])
                cursor = page["next_sequence"]
            raise AssertionError(events[-10:])

        if steer:
            try:
                assert started.wait(5)
                queued = host.beichen_control.dispatch({**identity, "beichen_session": beichen_session,
                    "command": {"action": "steer", "operation_id": uuid4().hex, "arguments": {**target,
                        "owner_epoch": session.owner_epoch, "expected_turn_id": turn["turn_id"],
                        "expected_turn_epoch": turn["turn_epoch"], "text": "A delegated request to run a host command."}}},
                    request_id=control_request_id, cancelled=lambda: False, select_runtime=fixture.sidecar._interactive_chat_host)
                assert queued["status"] == "observed" and queued["receipt"]["disposition"] == "queued"
            finally:
                release.set()
        if mode == "user_approval":
            approval = read_until("approval.requested", lambda _: True)
            assert approval["mode"] == "user_approval" and approval["preview"]["command"] == command
            assert approval["preview"]["working_directory"] == str(project) and calls == []
            resolved = native_call("conversation.framework.approval.resolve", **target,
                                   decision="approve", **_approval_keys(approval))
            assert resolved["status"] == "approved"
        state = read_until("turn.state", lambda item: item["turn_id"] == turn["turn_id"]
                          and item["state"] in {"completed", "failed", "interrupted", "unknown"})
        assert state["state"] == terminal, (state, events[-6:])
        if denied:
            assert not calls and not host._host_command_steers
            assert projections == [{"error": "tool_denied", "executed": False, "reason_code": "policy_denied"}]
        else:
            assert len(calls) == 1 and calls[0][1] == project
            if terminal == "completed":
                [raw] = raw_results
                assert raw.stdout.splitlines()[1] == str(project)
                [projection] = projections
                assert projection["status"] == "succeeded"
                result = projection["result"]
                assert result["status"] == "exited" and result["exit_code"] == 0, raw
                assert result["backend"] == WINDOWS_HOST_COMMAND_BACKEND and result["sandbox"] == "none"
                lines = result["stdout"].splitlines()
                assert lines[:3] == ["workbench host command", "[redacted-path]", "outside fixture bytes"], raw
                if expect_git:
                    assert lines[3].startswith("git version "), raw
        assert [item["payload"]["state"] for item in events if item["kind"] == "tool.state"][-1] == (
            "unknown" if terminal == "unknown" else "denied" if denied else "completed")
        assert len(fixture.calls) == (1 if terminal == "unknown" else 2 + int(steer))
        approvals = [item["payload"]["status"] for item in events if item["kind"] == "approval.resolved"]
        assert approvals == (["approved", "consumed"] if mode == "user_approval" else [])
        if mode == "full":
            assert not any(item["kind"] == "approval.requested" for item in events)
