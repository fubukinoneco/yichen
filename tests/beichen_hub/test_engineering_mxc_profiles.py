from __future__ import annotations

import ctypes
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import sys
from types import SimpleNamespace

import pytest

from core.beichen_hub import ControlMode, EngineeringConfig
from core.beichen_hub.capabilities.engineering.mxc_profiles import MxcProfileService
from core.beichen_hub.capabilities.engineering.process import ControlledProcessRunner
from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
from core.beichen_hub.errors import HUB_ENGINEERING_PROCESS_FAILED, HubRuntimeError
from core.shared.windows_mxc import MxcResult
from core.shared.windows_mxc_installation import MxcHost
from core.shared.windows_mxc_paths import _DirectoryHandles, _DirectoryInformation, pinned_directory


class _Context:
    control_mode = ControlMode.PROJECT

    def is_cancelled(self) -> bool:
        return False

    def begin_effect(self) -> None:
        return None


def test_native_engineering_provider_can_start_with_workbench_excluded(tmp_path):
    result = subprocess.run(
        [
            sys.executable, "-B", "-c",
            """
import sys

class ExcludeWorkbench:
    def find_spec(self, fullname, path=None, target=None):
        if fullname == "core.yichen_llm_workbench" or fullname.startswith("core.yichen_llm_workbench."):
            raise ModuleNotFoundError("excluded from Beichen sidecar", name=fullname)

sys.meta_path.insert(0, ExcludeWorkbench())
from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
from core.beichen_hub.capabilities.engineering.mxc_profiles import MxcProfileService

provider = EngineeringCapabilityProvider(project_root=sys.argv[1], native_command_runtime=(None, ()))
assert isinstance(provider.commands, MxcProfileService) and isinstance(provider.tests, MxcProfileService)
""",
            str(tmp_path),
        ],
        cwd=Path(__file__).resolve().parents[2],
        capture_output=True,
        timeout=20,
        text=True,
    )
    assert result.returncode == 0, result.stderr


@pytest.mark.skipif(os.name != "nt", reason="Windows no-delete-share contract")
def test_workspace_pin_retains_ancestors_and_releases_after_use(tmp_path):
    parent = tmp_path / "root"
    workspace = parent / "project"
    with pinned_directory(workspace, create=True) as verify:
        assert workspace.is_dir()
        for path in (parent, workspace):
            with pytest.raises(OSError):
                path.rename(path.with_name("replacement"))
        verify()
    assert parent.rename(tmp_path / "released").is_dir()


@pytest.mark.skipif(os.name != "nt", reason="Windows junction contract")
def test_workspace_pin_rejects_junction_before_creating_children(tmp_path):
    destination = tmp_path / "protected"
    parent = tmp_path / "root"
    destination.mkdir()
    parent.mkdir()
    junction = parent / "redirect"
    created = subprocess.run(
        ["cmd.exe", "/d", "/c", "mklink", "/J", str(junction), str(destination)],
        capture_output=True,
        timeout=5,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    if created.returncode != 0:
        pytest.skip("Windows junction creation is unavailable")
    try:
        with pytest.raises(OSError, match="reparse point"):
            with pinned_directory(junction / "new-workspace", create=True):
                pytest.fail("A junction must never be granted command authority")
        assert not list(destination.iterdir())
    finally:
        junction.rmdir()
    assert parent.rename(tmp_path / "released").is_dir()


def test_reparse_attributes_are_rejected_without_resolving_target(tmp_path):
    handles = _DirectoryHandles.__new__(_DirectoryHandles)

    def information(_handle, output):
        info = ctypes.cast(output, ctypes.POINTER(_DirectoryInformation)).contents
        info.attributes = stat.FILE_ATTRIBUTE_DIRECTORY | stat.FILE_ATTRIBUTE_REPARSE_POINT
        return 1

    handles._information = information
    handles._final_path = lambda *_: pytest.fail("unexpected resolution of a reparse point")
    with pytest.raises(OSError, match="reparse point"):
        handles.identity(tmp_path / "junction", 1)


@pytest.mark.skipif(os.name != "nt", reason="Windows workspace binding")
def test_native_test_profile_holds_workspace_and_keeps_protections(tmp_path, monkeypatch):
    data = tmp_path / "data"
    owner_app_data = tmp_path / "app-data"
    runtime = tmp_path / "runtime"
    workspaces = tmp_path / "workspaces"
    permits = tmp_path / "permits"
    data.mkdir()
    owner = hashlib.sha256(os.path.normcase(str(data.resolve(strict=True))).encode("utf-8")).hexdigest()[:32]
    workspace = workspaces / "beichen" / owner
    python = workspace / ".venv" / "Scripts" / "python.exe"
    python.parent.mkdir(parents=True)
    python.touch()
    (workspace / "tests").mkdir()
    (workspaces / "workbench").mkdir()

    calls = []

    def run(scope, argv, *, assert_current, **arguments):
        assert_current()
        assert scope.workspace == scope.cwd == workspace
        assert scope.access == "write"
        assert set(scope.protected_roots) == {owner_app_data, runtime, permits, workspaces / "workbench"}
        assert argv == (str(python), "-m", "pytest", "-W", "error", "tests")
        with pytest.raises(OSError):
            workspace.rename(workspace.with_name("replaced"))
        calls.append(scope)
        return MxcResult("exited", 0, "ok", "", 0.01)

    host = SimpleNamespace(
        app_data=owner_app_data, installation=SimpleNamespace(slot=runtime / "windows-command-sandbox"),
        system=tmp_path / "Windows" / "System32", workspace_root=workspaces, run=run,
    )
    monkeypatch.setattr(MxcHost, "discover", lambda *_: host)
    service = MxcProfileService(
        EngineeringConfig(), data_root=data, resource_root=None,
        protected_roots=(permits,), test_profiles=True,
    )
    assert service.run("pytest", {"targets": ["tests"]}, _Context())["passed"] is True
    assert len(calls) == 1

    blocked = MxcProfileService(
        EngineeringConfig(), data_root=data, resource_root=None,
        protected_roots=(workspaces / "beichen",), test_profiles=True,
    )
    with pytest.raises(HubRuntimeError) as failure:
        blocked.run("pytest", {}, _Context())
    assert failure.value.details["reason"] == "sandbox_workspace_conflicts_with_protected_path"
    assert failure.value.details["disposition"] == "no_effect"
    assert len(calls) == 1


def test_native_command_unavailable_does_not_use_source_runner(tmp_path, monkeypatch):
    monkeypatch.setattr(MxcHost, "discover", lambda *_: None)
    monkeypatch.setattr(ControlledProcessRunner, "run", lambda *_a, **_kw: pytest.fail("unexpected naked command"))
    provider = EngineeringCapabilityProvider(project_root=str(tmp_path), native_command_runtime=(None, ()))
    with pytest.raises(HubRuntimeError) as failure:
        provider.commands.run("git_status", {}, _Context())
    assert failure.value.code == HUB_ENGINEERING_PROCESS_FAILED
    assert failure.value.details == {
        "outcome": "not_started", "reason": "sandbox_runtime_unavailable", "disposition": "no_effect",
    }


def test_mxc_bundled_python_covers_compileall_without_replacing_project_packages(tmp_path, monkeypatch):
    data = tmp_path / "data"
    data.mkdir()
    python = tmp_path / "tool-cache" / "p" / "python.exe"
    calls = []

    def run(scope, argv, *, assert_current, use_base_tools, **_):
        assert use_base_tools
        assert_current()
        calls.append((scope.cwd, argv))
        return MxcResult("exited", 0, "ok", "", 0.01)

    from contextlib import contextmanager
    from core.beichen_hub.capabilities.engineering import mxc_profiles

    @contextmanager
    def hold_workspace(path, *, create):
        path.mkdir(parents=True, exist_ok=True)
        (path / "tests").mkdir(exist_ok=True)
        yield lambda: None

    host = SimpleNamespace(app_data=data, installation=SimpleNamespace(slot=tmp_path / "runtime" / "slot"),
                           system=tmp_path / "sys", workspace_root=tmp_path / "command-workspaces",
                           run=run, bundled_python=lambda: python)
    monkeypatch.setattr(mxc_profiles, "pinned_directory", hold_workspace)
    monkeypatch.setattr(MxcHost, "discover", lambda *_: host)
    service = MxcProfileService(EngineeringConfig(), data_root=data, resource_root=None,
                                protected_roots=(), test_profiles=True)
    assert service.run("compileall", {"targets": ["tests"]}, _Context())["passed"]
    assert calls[0][1] == (str(python), "-m", "compileall", "-q", "tests")
    with pytest.raises(HubRuntimeError) as missing:
        service.run("pytest", {}, _Context())
    assert missing.value.details["reason"] == "sandbox_project_python_unavailable"
    assert len(calls) == 1
