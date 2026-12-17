from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]


def test_desktop_launch_smoke_uses_an_isolated_background_process() -> None:
    source = (ROOT / "tools/verify/smoke-desktop-launch.ps1").read_text(encoding="utf-8")

    assert 'Join-Path $projectRoot "target\\debug\\yichen-desktop.exe"' in source
    assert "[string]$ExecutablePath" in source
    assert "[switch]$ValidateFrontend" in source
    assert "Desktop executable is unavailable: $executable" in source
    assert "$executableRoot = Split-Path -Parent $executable" in source
    assert source.count("-WorkingDirectory $executableRoot") == 2
    assert '"--background"' in source
    assert "-WindowStyle Hidden" in source
    assert "$env:YICHEN_DATA_ROOT = $smokeRoot" in source
    assert '"sidecars\\beichen"' in source
    assert "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS" in source
    assert "UIAutomationClient" in source
    assert "AutomationElement]::NameProperty" in source
    assert "mounted frontend accessibility title not ready" in source
    assert '"system\\frontend-smoke-challenge"' in source
    assert '"system\\frontend-smoke-ready"' in source
    assert '"frontend-smoke-native-setup"' in source
    assert '"frontend-smoke-native-window-shown"' in source
    assert '"frontend-smoke-page-loaded"' in source
    assert "frontend bootstrap IPC marker" in source
    assert source.index("Test-Path -LiteralPath $frontendSmokeMarker") < source.index(
        "AutomationElement]::RootElement.FindAll"
    )
    assert "$StartupTimeoutSeconds - 5" in source
    assert "[char]0x6613" in source and "[char]0x8fb0" in source
    assert "$expectedFrontendContentTitle" in source
    assert "Stop-Process -Id $process.Id -Force" in source
    assert "Remove-Item -LiteralPath $resolvedSmokeRoot -Recurse -Force" in source


@pytest.mark.parametrize(("layout", "state"), [
    ("legacy", "matching"),
    ("legacy", "manifest_mismatch"),
    ("legacy", "already_exists"),
    ("archive", "matching"),
    ("archive", "foreign_descriptor"),
    ("archive", "native_refused"),
    ("archive", "manifest_mismatch"),
    ("missing_archive", "missing_archive"),
])
def test_sealed_smoke_selects_only_a_matching_native_projection(tmp_path, layout, state) -> None:
    pwsh = shutil.which("pwsh")
    if pwsh is None:
        pytest.skip("PowerShell 7 is required for the isolated smoke fixture")
    candidate = tmp_path / "candidate"
    candidate.mkdir()
    (candidate / "yichen.exe").write_bytes(b"inert fixture, never started")
    manifest = {
        "schema_version": 2, "temporary_auth_bypass_capable": False,
        "executable": "yichen.exe", "build_id": "a" * 64, "version": "0.1.2",
    }
    if layout != "legacy":
        manifest["activation"] = {"startup_protocol": 2}
        manifest["program_files"] = [{"path": "runtime/maintenance/builtin-model-assets.json"}]
    manifest_bytes = json.dumps(manifest).encode("ascii")
    (candidate / "yichen-release-manifest.json").write_bytes(manifest_bytes)
    if layout == "archive":
        archive = tmp_path / "prepared volumes"
        archive.mkdir()
        (archive / "installer-program.json").write_text(json.dumps({
            "schema_version": 1, "kind": "installer_whole_program_archive", "build_id": "a" * 64,
            "version": "0.1.2", "manifest_sha256": ("c" * 64 if state == "foreign_descriptor"
                else hashlib.sha256(manifest_bytes).hexdigest()),
        }), encoding="ascii")
    script = r"""
$ErrorActionPreference = 'Stop'
$projectRoot = $env:YICHEN_SMOKE_PROJECT
$executableRoot = $env:YICHEN_SMOKE_CANDIDATE
$executable = Microsoft.PowerShell.Management\Join-Path $executableRoot 'yichen.exe'
$original = $executable
$IsolateSealedProgram = $true
$ProgramArchiveRoot = if ($env:YICHEN_SMOKE_LAYOUT -eq 'archive') { 'prepared volumes' } else { '' }
$expectedAssetRoot = Join-Path $projectRoot 'prepared volumes'
$state = $env:YICHEN_SMOKE_STATE
$smokeRoot = Join-Path $projectRoot 'runtime_state\fixture-smoke'
[void][IO.Directory]::CreateDirectory($smokeRoot)
$expectedReceiptPath = Join-Path $smokeRoot 'sealed-program-install.json'
if ($state -eq 'already_exists') { [IO.File]::WriteAllText($expectedReceiptPath, 'existing evidence') }
$script:projectionCalls = 0
function Join-Path($Path, $ChildPath) {
    if ($ChildPath -eq 'runtime\maintenance\yichen-updater.exe') { return 'Invoke-NativeInstallFixture' }
    Microsoft.PowerShell.Management\Join-Path $Path $ChildPath
}
function Invoke-NativeInstallFixture {
    $expectedParent = Microsoft.PowerShell.Management\Join-Path $projectRoot '.validation'
    if ($ProgramArchiveRoot) {
        if ($args.Count -ne 9 -or $args[0] -cne 'install-fresh' -or $args[1] -cne '--staging-root' -or
            $args[3] -cne '--asset-root' -or $args[4] -cne $expectedAssetRoot -or
            $args[5] -cne '--descriptor-sha256' -or $args[7] -cne '--target-root') {
            throw 'Wrong native archive install-fresh invocation'
        }
        $stage = $args[2]
        $target = $args[8]
        $originalDescriptor = Join-Path $expectedAssetRoot 'installer-program.json'
        $snapshot = Join-Path $stage 'installer-program.json'
        $script:descriptorSha = (Get-FileHash -LiteralPath $originalDescriptor).Hash.ToLowerInvariant()
        if ($stage -ceq $target -or (Split-Path -Parent $stage) -cne $expectedParent -or
            $args[6] -cne $script:descriptorSha -or
            (Get-FileHash -LiteralPath $snapshot).Hash.ToLowerInvariant() -cne $script:descriptorSha) {
            throw 'Projection did not stage the exact archive descriptor separately'
        }
        $script:archiveStage = $stage
    } else {
        if ($args.Count -ne 5 -or $args[0] -cne 'install-fresh' -or $args[1] -cne '--source-root' -or
            $args[2] -cne $env:YICHEN_SMOKE_CANDIDATE -or $args[3] -cne '--target-root') {
            throw 'Wrong native legacy install-fresh invocation'
        }
        $target = $args[4]
    }
    if ((Split-Path -Parent $target) -cne $expectedParent -or (Test-Path -LiteralPath $target)) {
        throw 'Projection did not request a new, separate project target'
    }
    $script:projectionCalls++
    if ($state -eq 'native_refused') {
        $global:LASTEXITCODE = 2
        return
    }
    [void][IO.Directory]::CreateDirectory($target)
    [IO.File]::Copy($original, (Join-Path $target 'yichen.exe'), $false)
    $manifestPath = Join-Path $env:YICHEN_SMOKE_CANDIDATE 'yichen-release-manifest.json'
    $sha = if ($state -eq 'manifest_mismatch') { 'b' * 64 } else { (Get-FileHash -LiteralPath $manifestPath).Hash.ToLowerInvariant() }
    $global:LASTEXITCODE = 0
    $script:nativeStdout = (@{schema_version=1; status='installed'; version='0.1.2'; build_id=('a' * 64); manifest_sha256=$sha;
        target_root=('\\?\' + $target); data_created=$false; application_started=$false; overwrote_existing=$false} |
        ConvertTo-Json).Replace("`r`n", "`n")
    $script:nativeStdout -split "`n"
}
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_SMOKE_SCRIPT, [ref]$null, [ref]$null)
$projection = $ast.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and
    $node.Name -eq 'New-SealedDesktopSmokeProgram'}, $true)
$launchSelection = $ast.Find({param($node) $node -is [Management.Automation.Language.IfStatementAst] -and
    $node.Clauses[0].Item1.Extent.Text -ceq '$IsolateSealedProgram' -and
    $node.Extent.Text.Contains('$executableRoot = New-SealedDesktopSmokeProgram')}, $true)
. ([scriptblock]::Create($projection.Extent.Text))
$rejected = $false
try { . ([scriptblock]::Create($launchSelection.Extent.Text)) } catch {
    $expectedError = @{
        manifest_mismatch = 'Desktop smoke sealed projection receipt does not bind the requested program.'
        foreign_descriptor = 'Desktop smoke installer archive descriptor does not bind the sealed candidate.'
        missing_archive = 'Desktop smoke with detached built-in models requires ProgramArchiveRoot from prepare-signed-update.py.'
        native_refused = 'Desktop smoke sealed projection failed with exit code 2'
    }
    if (-not (($expectedError.ContainsKey($state) -and $_.Exception.Message -ceq $expectedError[$state]) -or
        ($state -eq 'already_exists' -and $_.Exception.InnerException -is [IO.IOException]))) { throw }
    $rejected = $true
}
$expectedCalls = if ($state -in @('foreign_descriptor', 'missing_archive')) { 0 } else { 1 }
if ($rejected -ne ($state -ne 'matching') -or $script:projectionCalls -ne $expectedCalls) { throw 'Wrong projection acceptance' }
if ($rejected -and $state -ne 'already_exists' -and (Test-Path -LiteralPath $expectedReceiptPath)) { throw 'Unbound receipt was accepted as evidence' }
if ($state -eq 'already_exists' -and [IO.File]::ReadAllText($expectedReceiptPath) -cne 'existing evidence') { throw 'Evidence was overwritten' }
if (-not $rejected) {
    if ($executable -eq $original -or $executable -cne (Join-Path $executableRoot 'yichen.exe')) {
        throw 'Smoke selected the original sealed executable instead of the verified copy'
    }
    $evidence = [IO.File]::ReadAllText($expectedReceiptPath) | ConvertFrom-Json
    if ($evidence.schema_version -ne 1 -or $evidence.source_root -cne $env:YICHEN_SMOKE_CANDIDATE -or
        $evidence.target_root -cne $executableRoot -or $evidence.install_fresh_stdout -cne $script:nativeStdout -or
        @(Get-ChildItem -LiteralPath $executableRoot -Force).Count -ne 1) {
        throw 'Native stdout and both roots must be preserved outside the program trees'
    }
    if ($ProgramArchiveRoot -and ($evidence.archive_root -cne $expectedAssetRoot -or
        $evidence.archive_descriptor_sha256 -cne $script:descriptorSha -or
        $evidence.archive_staging_root -cne $script:archiveStage)) {
        throw 'Native archive evidence did not identify the actual verified input'
    }
}
if (@(Get-ChildItem -LiteralPath $env:YICHEN_SMOKE_CANDIDATE -Force).Count -ne 2) { throw 'Sealed source changed' }
"""
    result = subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
        env={**os.environ, "YICHEN_SMOKE_PROJECT": str(tmp_path), "YICHEN_SMOKE_CANDIDATE": str(candidate),
             "YICHEN_SMOKE_LAYOUT": layout, "YICHEN_SMOKE_STATE": state,
             "YICHEN_SMOKE_SCRIPT": str(ROOT / "tools/verify/smoke-desktop-launch.ps1")},
        capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)
    assert result.returncode == 0, result.stdout + result.stderr


def test_candidate_verification_requires_isolated_launch_and_finishes_with_state_refusal() -> None:
    verifier = (ROOT / "tools/release/verify-windows-test-candidate.ps1").read_text(encoding="utf-8")
    smoke = verifier.index('"tools\\verify\\smoke-desktop-launch.ps1"')
    exit_check = verifier.index("$desktopSmokeExitCode", smoke)
    assert "-IsolateSealedProgram:($manifest.schema_version -eq 2)" in verifier[smoke:exit_check]
    assert "-ProgramArchiveRoot $ProgramArchiveRoot" in verifier[smoke:exit_check]
    server = verifier.index("& cargo test `", exit_check)
    server_exit = verifier.index("if ($LASTEXITCODE -ne 0) {", server)
    server_cleanup = verifier.index("} finally {", server_exit)
    selector = "desktop_server_listener_completes_registration_auth_role_filter_and_live_catalog_refresh"
    assert [part for part in verifier[server:server_exit].split() if part != "`"] == [
        "&", "cargo", "test", "-p", "yichen-desktop", "--bin", "yichen-desktop", "--locked", "--offline",
        f"interconnect_runtime::tests::{selector}", "--", "--ignored", "--exact", "--nocapture",
    ]
    server_source = (ROOT / "apps/yichen-desktop/src-tauri/src/interconnect_runtime.rs").read_text(encoding="utf-8")
    assert f"fn {selector}()" in server_source
    assert 'throw "Windows test candidate server TLS, registration, role, and forum integration test failed"' in verifier[server_exit:server_cleanup]
    final = verifier.index('Write-Output "Windows test candidate verification passed."', server_cleanup)
    assert 'Get-ChildItem -LiteralPath $candidateRoot -Force' in verifier[server_cleanup:final]
    assert "@('data', 'resource-data', 'runtime_state')" in verifier[server_cleanup:final]
    assert "Candidate verification left forbidden state" in verifier[server_cleanup:final]


def test_desktop_frontend_smoke_stages_track_the_main_finished_page() -> None:
    main_source = (
        ROOT / "apps/yichen-desktop/src-tauri/src/main.rs"
    ).read_text(encoding="utf-8")

    assert 'use tauri::webview::PageLoadEvent;' in main_source
    assert '.on_page_load(|webview, payload|' in main_source
    assert 'webview.label() == "main"' in main_source
    assert 'payload.event() == PageLoadEvent::Finished' in main_source
    for stage in ("NativeSetup", "NativeWindowShown", "PageLoaded"):
        assert f"FrontendSmokeStage::{stage}" in main_source


def test_release_executable_check_rejects_console_subsystem() -> None:
    source = (
        ROOT / "tools/verify/check-windows-executable.ps1"
    ).read_text(encoding="utf-8")

    assert "$subsystem = [BitConverter]::ToUInt16" in source
    assert "$subsystem -ne 2" in source
    assert "must use the GUI subsystem" in source
