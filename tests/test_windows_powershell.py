from __future__ import annotations

from io import BytesIO
import os
from pathlib import Path
import tomllib
from zipfile import ZipFile

import pytest

from core.shared import windows_powershell as ps
from core.shared.windows_mxc import MxcNotStarted, MxcScope, _profile_config
from core.shared.windows_host_command import run_windows_host_command
from core.shared.windows_mxc_installation import windows_system_directory
from tools.release import windows_powershell_assets as release


def _archive(extra=()):
    result = BytesIO()
    with ZipFile(result, mode="w") as archive:
        for name in ("pwsh.exe", "pwsh.dll", "LICENSE.txt", "ThirdPartyNotices.txt", "Modules/one.psm1", *extra):
            archive.writestr(name, b"fixture")
    return result


def test_launch_uses_exact_payload_without_inheriting_ambient_shell(tmp_path, monkeypatch):
    shell = tmp_path / "powershell" / "pwsh.exe"
    script = "Write-Output 'a \"quoted\" value \u4e2d\u6587';\nGet-Date"
    argv = ps.powershell_argv(shell, script)
    assert argv[:-1] == (str(shell), "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand")
    assert ps.powershell_script(argv[-1]) == script
    with pytest.raises(ValueError, match="too_long"):
        ps.powershell_argv(shell, "\U0001f642" * 8000)
    shell.parent.mkdir()
    shell.touch()
    monkeypatch.setenv("PATH", str(shell.parent))
    assert ps.PowerShellRuntime.discover(None) is None
    system = tmp_path / "System32"
    assert ps.powershell_environment(shell, system)["PSModulePath"] == str(shell.parent / "Modules")


@pytest.mark.parametrize("extra", [("../outside",), ("Pwsh.EXE",), ("Modules/CON.txt",),
                                    ("modules/two.psm1",), ("Modules/one.psm1/file",)])
def test_rejects_ambiguous_or_escaping_windows_archive_paths(extra, tmp_path):
    with pytest.raises(ValueError):
        ps.archive_layout(_archive(extra), tmp_path)
    assert list(tmp_path.iterdir()) == []


def test_app_local_zip_and_catalog_are_exact_under_seal(tmp_path):
    archive = release.pin()["archive"]
    manifest = {"runtime_directories": [ps.SLOT], "program_files": [archive]}
    catalog = {"artifacts": [release._artifact(2)]}
    release.admit_sealed_catalog(manifest, catalog)
    release.admit_sealed_catalog({"runtime_directories": [], "program_files": []}, {"artifacts": []})
    with pytest.raises(ValueError, match="powershell_required"):
        release.admit_sealed_catalog({"runtime_directories": [], "program_files": []}, {"artifacts": []}, required=True)
    assert release.candidate_artifact(tmp_path, 2, {"version": "0.2.1"}, sealed=True) is None
    with pytest.raises(ValueError, match="powershell_required"):
        release.candidate_artifact(tmp_path, 2, {"version": "0.2.2"}, sealed=True)
    with pytest.raises(ValueError, match="inventory_mismatch"):
        release.admit_sealed_catalog(manifest, {"artifacts": []})
    with pytest.raises(ValueError, match="inventory_mismatch"):
        release.admit_sealed_catalog({**manifest, "program_files": [archive, {
            **archive, "path": "runtime/elsewhere/copy.zip",
        }]}, catalog)
    with pytest.raises(ValueError, match="catalog_invalid"):
        release.admit_sealed_catalog(manifest, {"artifacts": [{**release._artifact(2), "depends_on": ["windows-command-sandbox"]}]})
    assert "startup_required" not in release._artifact(1)


@pytest.mark.parametrize("access", ["read", "write"])
def test_private_shell_profile_is_exact_and_offline(tmp_path, access):
    workspace, cache, workbench, scratch = (tmp_path / item for item in ("north", "cache", "workbench", "scratch"))
    scope = MxcScope(workspace, workspace, access, (workbench,), powershell_tools=cache)
    profile = tomllib.loads(_profile_config(scope, scope.protected_roots, scratch))["permissions"]["yichen-command"]
    assert profile["network"] == {"enabled": False}
    assert profile["extends"] == ":read-only"
    assert profile["filesystem"] == {":root": "deny", ":minimal": "read", ":tmpdir": "deny",
        str(cache): "read", str(workbench): "deny", str(scratch): "write", str(workspace): access}


@pytest.mark.skipif(os.name != "nt", reason="official Windows x64 PowerShell runtime")
def test_official_staged_runtime_starts_via_current_user_and_rejects_cache_drift(tmp_path, monkeypatch):
    archive = Path(__file__).resolve().parents[1] / "var" / "build-tools" / "powershell" / ps.NAME
    if not archive.is_file():
        pytest.skip("pinned release input not prepared")
    (tmp_path / "runtime").mkdir()
    release.stage(tmp_path, archive)
    staged = tmp_path / ps.SLOT / ps.NAME
    runtime = ps.PowerShellRuntime(staged, tmp_path / "cache" / "tools")
    monkeypatch.setenv("PATH", str(tmp_path))
    system = windows_system_directory()
    marker = "YiChen \u6d4b\u8bd5"
    with runtime.verified() as executable:
        result = run_windows_host_command(ps.powershell_argv(executable,
            f"using namespace System\nparam()\nImport-Module Microsoft.PowerShell.Management; "
            f"$PSVersionTable.PSVersion.ToString(); Write-Output '{marker}'; (Get-Location).Path"),
            cwd=tmp_path, timeout_ms=10_000, output_limit=8_192,
            is_cancelled=lambda: False, assert_current=lambda: None,
            environment=ps.powershell_environment(executable, system))
    assert result.exit_code == 0, result
    assert result.stdout.splitlines() == [ps.VERSION, marker, str(tmp_path)]
    (runtime.cache / "extra.dll").touch()
    with pytest.raises(MxcNotStarted):
        with runtime.verified():
            pytest.fail("an unexpected cache entry was accepted")
