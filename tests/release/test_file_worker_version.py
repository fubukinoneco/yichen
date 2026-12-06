"""Exercise the real PowerShell build admission predicate without a worker channel."""
import json
import os
from pathlib import Path
import shutil
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]
PWSH = shutil.which("pwsh")


@pytest.mark.skipif(not PWSH, reason="PowerShell 7 is required")
@pytest.mark.parametrize("mutation", [None, "package", "protocol", "architecture", "profile", "proof", "diagnostics", "untyped_proof"])
def test_actual_file_worker_admission_keeps_all_contracts_while_following_product_version(mutation):
    package_version = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))["version"]
    build = {"protocol_version": 14, "package_version": package_version, "operating_system": "windows",
             "architecture": "x86_64", "pointer_width": 64, "profile": "release", "worker_proof": False, "read_diagnostics": False}
    if mutation == "package": build["package_version"] = "0.0.0-stale-worker"
    elif mutation == "protocol": build["protocol_version"] -= 1
    elif mutation == "architecture": build["architecture"] = "aarch64"
    elif mutation == "profile": build["profile"] = "debug"
    elif mutation == "proof": build["worker_proof"] = True
    elif mutation == "diagnostics": build["read_diagnostics"] = True
    elif mutation == "untyped_proof": build["worker_proof"] = "false"
    command = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$OutputEncoding = [Console]::OutputEncoding
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_WORKER_VERIFIER_SOURCE, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw 'worker verifier AST invalid' }
$function = @($ast.FindAll({ param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Assert-FileWorkerBuildInfo'
}, $true))
if ($function.Count -ne 1) { throw 'worker admission function ambiguous' }
Invoke-Expression $function[0].Extent.Text
Assert-FileWorkerBuildInfo -Build ($env:YICHEN_WORKER_BUILD_FIXTURE | ConvertFrom-Json) -ProtocolVersion 14 `
    -PackageVersion $env:YICHEN_WORKER_EXPECTED_VERSION -Profile release -Architecture x86_64
"""
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        env={**os.environ, "YICHEN_WORKER_VERIFIER_SOURCE": str(ROOT / "tools/runtime/verify-file-worker.ps1"),
             "YICHEN_WORKER_BUILD_FIXTURE": json.dumps(build), "YICHEN_WORKER_EXPECTED_VERSION": package_version},
        capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)
    assert (result.returncode == 0) == (mutation is None), result.stderr


def test_file_worker_expected_version_is_explicit_in_both_release_paths_and_not_a_fixed_software_literal():
    verifier = (ROOT / "tools/runtime/verify-file-worker.ps1").read_text(encoding="utf-8")
    prepare = (ROOT / "tools/runtime/prepare-file-worker.ps1").read_text(encoding="utf-8")
    assert "[string]$PackageVersion" in verifier and "Join-Path $projectRoot 'package.json'" in verifier
    assert '$Build.package_version -cne $PackageVersion' in verifier
    assert 'package_version -ne "0.1.0"' not in verifier
    assert "-PackageVersion $PackageVersion" in prepare
    for name in ("build-windows-test-candidate.ps1", "verify-windows-test-candidate.ps1"):
        assert "-PackageVersion $ReleaseVersion" in (ROOT / "tools/release" / name).read_text(encoding="utf-8")
