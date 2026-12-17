from __future__ import annotations

from contextlib import contextmanager, nullcontext
import json
import os
from pathlib import Path
import shutil
import sys

import pytest

from core.shared import official_cli_agents as cli
from core.shared.windows_mxc import MxcResult, MxcResultUnknown


def _request(id="codex", revision=0, *, enabled=True, model="", effort=""):
    return {"cli_id": id, "expected_revision": revision,
            "settings": {"enabled": enabled, "model": model, "effort": effort}}


def _bound_owner(data: Path, person: str = "owner"):
    return cli.OfficialCliAgents.for_native_owner(
        data / "sidecars" / "beichen" / person, person_id=person,
        project_catalog=data / "sidecars" / "llm-workbench" / person / "conversation_framework",
    )


def _events(*values):
    return "\n".join(json.dumps(value, ensure_ascii=False) for value in values)


def _codex_events(*items):
    return _events({"type": "thread.started"}, {"type": "turn.started"},
                   *({"type": "item.completed", "item": item} for item in items), {"type": "turn.completed"})


def _agy_events(*steps):
    return _events({"event": "init", "init": {}}, *steps,
                   {"event": "result", "result": {"status": "SUCCESS", "num_turns": 1, "response": "finished"}})


@pytest.mark.skipif(os.name != "nt", reason="Windows binary detection")
def test_detection_refuses_batch_fake_executable_and_project_directory(tmp_path, monkeypatch):
    project = tmp_path / "project"
    project.mkdir()
    local = tmp_path / "local"
    binary_root = local / "agy" / "bin"
    binary_root.mkdir(parents=True)
    fake = binary_root / "agy.exe"
    fake.write_bytes(b"not a Windows executable")
    (binary_root / "agy.cmd").write_bytes(b"not a native executable")
    shutil.copyfile(Path(sys.executable).resolve(strict=True), project / "codex.exe")
    monkeypatch.setenv("LOCALAPPDATA", str(local))
    monkeypatch.setenv("USERPROFILE", str(tmp_path / "home"))
    monkeypatch.setenv("APPDATA", str(tmp_path / "roaming"))
    monkeypatch.setenv("PATH", str(project))
    monkeypatch.setattr(cli, "_REPO_ROOT", tmp_path / "separate-source-root")
    assert cli._resolve_executable("antigravity", project) is None
    assert cli._resolve_executable("codex", project) is None
    shutil.copyfile(Path(sys.executable).resolve(strict=True), fake)
    assert cli._resolve_executable("antigravity", project) == fake


@pytest.fixture
def installed(tmp_path, monkeypatch):
    calls = []
    paths = {id: tmp_path / spec.executable for id, spec in cli._VENDORS.items()}
    for exe in paths.values():
        exe.touch()

    def resolve(id, root):
        calls.append((id, root))
        return paths.get(id)

    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path / "app-local"))
    monkeypatch.setattr(cli, "_local_path", lambda value: Path(value) if value else None)
    monkeypatch.setattr(cli, "_resolve_executable", resolve)
    monkeypatch.setattr(cli, "_REPO_ROOT", tmp_path / "source")
    return calls, paths


def test_install_read_and_enabled_options_do_not_launch_and_settings_are_identity_local(installed, tmp_path, monkeypatch):
    def must_not_launch(*args, **kwargs):
        pytest.fail("Detection and configuration must not invoke CLI processes, including version or login probes")

    monkeypatch.setattr(cli, "run_windows_host_command", must_not_launch)
    monkeypatch.setattr(cli.subprocess, "Popen", must_not_launch)
    alpha = _bound_owner(tmp_path / "data", "alice")
    beta = _bound_owner(tmp_path / "data", "bob")
    assert alpha.snapshot()["revision"] == 0
    assert all(row["installed"] and not row["enabled"] for row in alpha.snapshot()["agents"])
    assert alpha.enabled_options() == beta.enabled_options() == {}
    assert not (tmp_path / "data").exists()
    received = alpha.save(_request(model="gpt-5.4", effort="high"))
    assert received["revision"] == 1
    assert _bound_owner(tmp_path / "data", "alice").enabled_options() == {"codex": "Codex / gpt-5.4 / high"}
    assert beta.snapshot()["revision"] == 0 and beta.enabled_options() == {}
    with pytest.raises(cli.OfficialCliError, match="external_cli_settings_conflict"):
        alpha.save(_request(model="stale-edit"))
    assert alpha.save(_request(revision=1, model="gpt-5.4", effort="high"))["revision"] == 1
    del installed[1]["codex"]
    assert alpha.enabled_options() == {}
    assert alpha.save(_request(revision=1, enabled=False))["revision"] == 2
    with pytest.raises(cli.OfficialCliError, match="external_cli_not_installed"):
        alpha.save(_request(revision=2))


@pytest.mark.parametrize("payload", [
    {**_request(), "token": "not accepted"}, _request(id="shell"), _request(model="--flag"),
    _request(model="contains a path"), _request(effort="other"), _request(revision=True),
])
def test_settings_accept_no_program_path_or_secret_input(installed, tmp_path, payload):
    profile = cli.OfficialCliAgents(tmp_path / "owner")
    with pytest.raises(cli.OfficialCliError, match="external_cli_(invalid_settings|unknown)"):
        profile.save(payload)
    assert profile.snapshot()["revision"] == 0


def test_vendor_argv_and_stdout_contract_are_specific_and_do_not_pass_prompt_in_argv(tmp_path):
    prompt = "quoted \"line\"\r\nnon-ASCII \u4f60\u597d"
    for id, spec in cli._VENDORS.items():
        argv = cli._agent_argv(id, tmp_path / spec.executable, {"model": "known.model", "effort": "high"})
        assert "--version" not in argv and not any(prompt in arg for arg in argv)
        assert ("--model", "known.model") in tuple(zip(argv, argv[1:]))
        body = cli._prompt_bytes(id, prompt)
        if id == "antigravity":
            assert json.loads(body) == {"event": "user", "message": {"content": prompt}}
            assert body.endswith(b"\n") and "-p" not in argv
            assert ("--mode", "plan") in tuple(zip(argv, argv[1:]))
        else:
            assert body.decode("utf-8") == prompt
    assert cli._parse_final("codex", _codex_events(
        {"type": "agent_message", "text": "intermediate"}, {"type": "reasoning", "text": "hidden"},
        {"type": "agent_message", "text": "literal \u2028 retained"},
    )) == "literal \u2028 retained"
    assert cli._parse_final("antigravity", _agy_events(
        {"event": "step_update", "step_update": {"step_type": "agent_response", "text_delta": "partial"}},
    )) == "finished"
    assert cli._parse_final("claude_code", json.dumps({"type": "result", "subtype": "success", "is_error": False,
                                                     "result": "done", "session_id": "omit"})) == "done"
    for id, stdout in (
        ("codex", _codex_events({"type": "command_execution", "command": "private"},
                                {"type": "agent_message", "text": "misleading"})),
        ("codex", '{"type":"item.completed","item":{"type":"agent_message","text":"no terminal"}}'),
        ("antigravity", _agy_events({"event": "step_update", "step_update": {"step_type": "tool"}})),
        ("claude_code", '{"type":"result","subtype":"success","is_error":false,"permission_denials":[{}],"result":"wrong"}'),
    ):
        with pytest.raises(cli.OfficialCliError, match="external_cli_no_final_result"):
            cli._parse_final(id, stdout)


def test_run_rechecks_ephemeral_settings_as_last_boundary_and_never_replays(installed, tmp_path, monkeypatch):
    service = _bound_owner(tmp_path / "data")
    service.save(_request())
    work = tmp_path / "work"
    work.mkdir()
    captured = []
    monkeypatch.setattr(cli, "assert_windows_host_available", lambda: None)
    monkeypatch.setattr(cli, "_pinned_file", lambda _: nullcontext())
    # Stub the run's workspace, not the real settings directory used for revocation.
    pin = cli.pinned_directory
    monkeypatch.setattr(cli, "pinned_directory", lambda path, **kw:
                        pin(path, **kw) if path == service._state else nullcontext(lambda: None))

    @contextmanager
    def environment(id):
        assert id == "codex"
        yield {}, tmp_path / "codex-profile", work, ()

    monkeypatch.setattr(service, "_environment", environment)

    def run(argv, **options):
        captured.append(options)
        assert options["cwd"].parent == work and not list(options["cwd"].iterdir())
        assert options["input_bytes"] == b"a private prompt" and "a private prompt" not in argv
        options["assert_current"]()
        if ("--enable", "image_generation") in zip(argv, argv[1:]):
            stdout = _events(
                {"type": "thread.started", "thread_id": "64387d1e-2354-47a1-8597-b398b08c7e97"},
                {"type": "turn.started"},
                {"type": "item.completed", "item": {"type": "tool_call", "tool": "image_generation"}},
                {"type": "turn.completed"},
            )
        else:
            stdout = _codex_events({"type": "agent_message", "text": "final"})
        return MxcResult("exited", 0, stdout, "", 0.1, False)

    monkeypatch.setattr(cli, "run_windows_host_command", run)
    assert service.run("codex", "a private prompt") == "final"
    thread, home, start_ns = service.run_codex_drawing("a private prompt")
    assert thread == "64387d1e-2354-47a1-8597-b398b08c7e97" and home == tmp_path / "codex-profile" and start_ns > 0
    assert len(captured) == 2 and captured[0]["cwd"] != captured[1]["cwd"] and not list(work.iterdir())

    def unknown(_, **options):
        captured.append(options)
        raise MxcResultUnknown("private fixture contents")

    monkeypatch.setattr(cli, "run_windows_host_command", unknown)
    with pytest.raises(cli.OfficialCliError, match="^external_cli_result_unknown$"):
        service.run("codex", "unknown state")
    with pytest.raises(cli.OfficialCliError, match="^external_cli_cancelled$"):
        service.run("codex", "cancel before begin", cancelled=lambda: True)
    assert len(captured) == 3

    def disabled_before_resume(_, **options):
        service.save(_request(revision=1, enabled=False))
        options["assert_current"]()
        pytest.fail("Disabled CLI must not be dispatched")

    monkeypatch.setattr(cli, "run_windows_host_command", disabled_before_resume)
    with pytest.raises(cli.OfficialCliError, match="^external_cli_settings_changed$"):
        service.run("codex", "revoke before resume")


def test_process_environment_keeps_profiles_and_app_data_independent(tmp_path, monkeypatch):
    @contextmanager
    def directory(path: Path, *, create: bool = False):
        if create:
            path.mkdir(parents=True, exist_ok=True)
        yield lambda: None

    monkeypatch.setenv("OPENAI_API_KEY", "never imported")
    monkeypatch.setenv("CODEX_HOME", "never shared")
    monkeypatch.setattr(cli, "_local_path", lambda _: tmp_path / "local-app-data")
    monkeypatch.setattr(cli, "_REPO_ROOT", tmp_path / "repo")
    monkeypatch.setattr(cli, "pinned_directory", directory)
    monkeypatch.setattr(cli, "_pinned_file", lambda _: nullcontext())
    first = _bound_owner(tmp_path / "data", "owner-one")
    second = _bound_owner(tmp_path / "data", "owner-two")
    with first._environment("codex") as (env, home, work, _), second._environment("codex") as (other, _, _, _):
        assert env["CODEX_HOME"] == str(home) != other["CODEX_HOME"]
        assert env["USERPROFILE"] != other["USERPROFILE"]
        assert env["LOCALAPPDATA"] != other["LOCALAPPDATA"]
        assert home.parent == work.parent and "OPENAI_API_KEY" not in env and "PATH" not in env
    with first._environment("antigravity") as (env, _, _, _):
        policy = Path(env["USERPROFILE"]) / ".gemini" / "antigravity-cli" / "settings.json"
        value = json.loads(policy.read_bytes())
        assert value["toolPermission"] == "strict"
        assert {"read_file(*)", "write_file(*)", "command(*)", "mcp(*)"} <= set(value["permissions"]["deny"])


@pytest.mark.parametrize("data_nests_profile", [True, False])
def test_profile_and_declared_data_cannot_overlap_in_either_direction(
        installed, tmp_path, monkeypatch, data_nests_profile):
    app_local = tmp_path / "conflicting-local"
    base = app_local / "YiChen" / "OfficialCliAgents"
    data = app_local if data_nests_profile else base / "data"
    service = _bound_owner(data)
    assert service.save(_request())["revision"] == 1
    monkeypatch.setenv("LOCALAPPDATA", str(app_local))
    monkeypatch.setattr(cli, "assert_windows_host_available", lambda: None)

    def must_not_start(*args, **kwargs):
        pytest.fail("An overlapping profile must never be opened or launch a process")

    pin = cli.pinned_directory
    monkeypatch.setattr(cli, "pinned_directory", lambda path, **kw:
                        pin(path, **kw) if path == service._state else must_not_start())
    monkeypatch.setattr(cli.subprocess, "Popen", must_not_start)
    monkeypatch.setattr(cli, "run_windows_host_command", must_not_start)
    assert all(row["installed"] for row in service.snapshot()["agents"])
    assert service.enabled_options() == {}
    with pytest.raises(cli.OfficialCliError, match="external_cli_isolation_unavailable"):
        service.save(_request(revision=1, model="new-model"))
    with pytest.raises(cli.OfficialCliError, match="external_cli_isolation_unavailable"):
        service.launch_login("codex")
    with pytest.raises(cli.OfficialCliError, match="external_cli_isolation_unavailable"):
        service.run("codex", "not delivered")
    assert service.save(_request(revision=1, enabled=False))["revision"] == 2


def test_profile_needs_the_existing_host_bound_person_and_both_paths(installed, tmp_path):
    data = tmp_path / "data"
    sidecar = data / "sidecars" / "beichen" / "alice"
    catalog = data / "sidecars" / "llm-workbench" / "alice" / "conversation_framework"
    cases = ((None, catalog), ("bob", catalog), ("alice", None),
             ("alice", tmp_path / "foreign" / catalog.relative_to(data)))
    for person, workbench in cases:
        service = cli.OfficialCliAgents.for_native_owner(sidecar, person_id=person, project_catalog=workbench)
        assert service.snapshot()["revision"] == 0
        with pytest.raises(cli.OfficialCliError, match="external_cli_isolation_unavailable"):
            service.save(_request())
        assert not service._settings_path.exists()

    service = cli.OfficialCliAgents.for_native_owner(sidecar, person_id="alice", project_catalog=catalog)
    assert service.save(_request())["revision"] == 1
