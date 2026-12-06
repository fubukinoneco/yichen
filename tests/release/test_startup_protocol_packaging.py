"""Versioned release-entry contract, without compiling or sealing a candidate."""
import json
from pathlib import Path
import shutil
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]


def powershell(script):
    pwsh = shutil.which("pwsh")
    if not pwsh:
        pytest.skip("PowerShell is required")
    return subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
                          capture_output=True, text=True, timeout=30)


def test_seal_uses_explicit_protocol_and_restores_environment_on_failure():
    source = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    begin = source.index("    $previousStartupProtocol =")
    post_seal = source.index("        if ($bundleCommandSandbox)", begin)
    restore = source.index("    } finally {", post_seal)
    end = source.index('\n}\n\nWrite-Output "Windows test candidate', begin)
    block = source[begin:post_seal] + source[restore:end]
    script = """
$ErrorActionPreference = 'Stop'
$PackageProfile = 'test'
$candidateRoot = 'fixture-only'
foreach ($version in @('1', '2')) {
    foreach ($fail in @($false, $true)) {
        $env:YICHEN_RELEASE_STARTUP_PROTOCOL = 'previous'
        $DependencyCatalogSchemaVersion = $version
        $script:observed = $null
        $maintenanceExecutable = {
            param($operation, $root)
            if ($operation -cne 'seal' -or $root -cne 'fixture-only') { throw 'wrong command' }
            $script:observed = $env:YICHEN_RELEASE_STARTUP_PROTOCOL
            $global:LASTEXITCODE = [int]$fail
        }
        $failed = $false
        try {
""" + block + """
        } catch { $failed = $true }
        if ($script:observed -cne $version -or $failed -ne $fail -or $env:YICHEN_RELEASE_STARTUP_PROTOCOL -cne 'previous') {
            throw 'protocol or environment contract failed'
        }
    }
}
"""
    result = powershell(script)
    assert result.returncode == 0, result.stdout + result.stderr


@pytest.mark.parametrize("protocol,legacy,missing,empty,valid", [
    (2, False, None, None, True), (1, False, None, None, False),
    (2, False, "update.bat", None, False), (2, True, None, None, True),
    (2, True, "check-deps.bat", None, False), (2, True, None, "update-deps.bat", False),
])
def test_v2_verifier_requires_protocol_and_sealed_entrypoints(protocol, legacy, missing, empty, valid):
    source = (ROOT / "tools/release/verify-windows-test-candidate.ps1").read_text(encoding="utf-8")
    begin = source.index("    if ($manifest.activation.startup_protocol -ne 2)")
    end = source.index("    $sovitsAssetManifest =", begin)
    names = ("maintenance.ps1", "update.bat") + (("check-deps.bat", "update-deps.bat") if legacy else ())
    manifest = {"activation": {"startup_protocol": protocol}, "program_files": [
        {"path": name, "size_bytes": 0 if name == empty else 1}
        for name in names if name != missing
    ]}
    script = "$ErrorActionPreference = 'Stop'\ntry {\n$manifest = @'\n" + json.dumps(manifest) + "\n'@ | ConvertFrom-Json\n" + source[begin:end] + "\n} catch { exit 2 }"
    result = powershell(script)
    assert result.returncode == (0 if valid else 2), result.stdout + result.stderr


def test_upgrade_probe_preserves_source_protocol_without_ambient_override(monkeypatch, tmp_path):
    import importlib.util
    monkeypatch.syspath_prepend(str(ROOT / "tools/release"))
    spec = importlib.util.spec_from_file_location("probe_protocol", ROOT / "tools/release/prepare_internal_upgrade_probe.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    monkeypatch.setenv("YICHEN_RELEASE_STARTUP_PROTOCOL", "unexpected-ambient")
    monkeypatch.setattr(module, "owned", lambda path, category: path)
    for protocol in (1, 2):
        baseline = tmp_path / f"base{protocol}"
        target = tmp_path / f"target{protocol}"
        evidence = tmp_path / f"evidence{protocol}"
        baseline.mkdir()
        original = {"package_profile": "internal", "release_channel": "internal", "release_role": "baseline",
                    "build_id": "a" * 64, "version": "0.1.1", "program_files": [],
                    "activation": {"validated_from_build_ids": [], "startup_protocol": protocol}}
        (baseline / "yichen-release-manifest.json").write_text(json.dumps(original), encoding="utf-8")
        monkeypatch.setattr(module, "run_step", lambda *args: shutil.copytree(baseline, target))
        observed = []

        def seal(command, **kwargs):
            assert command[1:] == ["seal", str(target)]
            observed.append(kwargs["env"]["YICHEN_RELEASE_STARTUP_PROTOCOL"])
            data = json.loads((target / "yichen-release-manifest.json").read_text(encoding="utf-8"))
            data["build_id"] = "b" * 64
            data["activation"]["validated_from_build_ids"] = ["a" * 64]
            (target / "yichen-release-manifest.json").write_text(json.dumps(data), encoding="utf-8")

        monkeypatch.setattr(module.subprocess, "run", seal)
        module.execute(baseline, target, evidence)
        assert observed == [str(protocol)]
        assert json.loads((baseline / "yichen-release-manifest.json").read_text(encoding="utf-8")) == original
