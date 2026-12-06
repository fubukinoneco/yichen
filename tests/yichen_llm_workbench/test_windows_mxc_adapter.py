from contextlib import contextmanager
import os
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.conversation_framework import engineering_mxc
from core.conversation_framework.engineering_tools import EngineeringUnavailable
from core.shared.windows_mxc import MxcNotStarted, MxcResult, MxcScope, WindowsMxc
from core.shared.windows_powershell import powershell_argv


pytestmark = pytest.mark.skipif(os.name != "nt", reason="Windows native path spellings")


def extended(path):
    return Path("\\\\?\\" + str(path))


@pytest.fixture
def paths(tmp_path):
    names = ("system", "runtime", "workspaces", "project", "other", "data")
    dirs = SimpleNamespace(**{name: tmp_path / name for name in names})
    for name in names:
        getattr(dirs, name).mkdir()
    dirs.cwd = dirs.project / "subdir"
    dirs.cwd.mkdir()
    dirs.exe = dirs.runtime / "app-server.exe"
    dirs.exe.touch()
    return dirs


def test_extended_startup_protection_reaches_native_preflight(paths, monkeypatch):
    worker = WindowsMxc(paths.exe, system_directory=paths.system, state_parent=paths.runtime)

    def probe(protected):
        assert protected == (paths.data,)
        worker._check(MxcScope(paths.project, paths.cwd, "read", protected),
                      (str(paths.system / "cmd.exe"),), 1500, 256)

    host = SimpleNamespace(system=paths.system, probe=probe)
    monkeypatch.setattr(engineering_mxc.MxcHost, "discover", lambda *_: host)
    monkeypatch.setattr(engineering_mxc.PowerShellRuntime, "discover",
                        lambda *_: SimpleNamespace(executable=paths.system / "pwsh.exe"))
    commands = engineering_mxc.MxcCommands.discover(
        resource_root=None, data_root=extended(paths.data),
        protected_roots=(extended(paths.data), paths.data / "config"),
    )
    assert commands is not None

    with pytest.raises(EngineeringUnavailable, match="engineering_protected_path"):
        root = SimpleNamespace(path=extended(paths.data))
        commands.plan(None, root, paths.data, (), {"command": "echo NO"})
    with pytest.raises(EngineeringUnavailable, match="engineering_path_outside_grant"):
        root = SimpleNamespace(path=extended(paths.project))
        commands.plan(None, root, paths.cwd, (extended(paths.project.parent),), {"command": "echo NO"})
    with pytest.raises(MxcNotStarted, match="conflicts_with_protected_path"):
        worker._check(MxcScope(paths.data, paths.data, "read", commands.protected),
                      (str(paths.system / "cmd.exe"),), 1500, 256)


def test_extended_command_scope_keeps_concrete_paths_and_denials(paths, monkeypatch):
    checks = []

    @contextmanager
    def pin(path, identity):
        assert str(path).startswith("\\\\?\\") and path.is_dir()
        yield SimpleNamespace(verify_live_epoch_hold=lambda: checks.append(identity)), None

    runtime = SimpleNamespace(executable=paths.system / "pwsh.exe")

    def run(runtime_record, scope, command, **options):
        assert runtime_record is runtime
        argv = powershell_argv(runtime_record.executable, command)
        assert scope.workspace.is_dir() and scope.cwd.is_dir()
        assert scope.workspace == paths.project and scope.cwd == paths.cwd
        assert paths.other in scope.denied_paths
        assert paths.project / ".env" in scope.denied_paths
        assert all(path.parent.is_dir() for path in scope.protected_roots + scope.denied_paths)
        assert scope.protected_roots == (paths.data, paths.workspaces / "beichen")
        WindowsMxc(paths.exe, system_directory=paths.system, state_parent=paths.runtime)._check(
            scope, argv, options["timeout_ms"], options["output_limit"],
        )
        options["assert_current"]()
        return MxcResult("exited", 0, "test response", "", 0.0)

    monkeypatch.setattr(engineering_mxc, "pinned_root", pin)
    host = SimpleNamespace(system=paths.system, workspace_root=paths.workspaces, run_powershell=run)
    commands = engineering_mxc.MxcCommands(host, (extended(paths.data),), runtime)
    plan = SimpleNamespace(root=SimpleNamespace(path=extended(paths.project), identity="root"),
                           path=extended(paths.cwd), parent_identity="cwd", other_projects=(extended(paths.other),))
    result = commands.run(None, plan, {"command": "echo TEST"}, effect_id="test",
                          assert_current=lambda: checks.append("grant"), is_cancelled=lambda: False)
    assert result.payload["exit_code"] == 0
    assert checks == ["grant", "root", "cwd"]
