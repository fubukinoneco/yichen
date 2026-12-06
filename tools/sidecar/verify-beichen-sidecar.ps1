#requires -Version 7.0

$ErrorActionPreference = "Stop"

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$bundle = Join-Path $root "build\runtime\beichen-sidecar"
$executable = Join-Path $bundle "beichen-sidecar.exe"
$resourceRoot = Join-Path $bundle "_internal"
$manifestPath = Join-Path $root "build\runtime\beichen-sidecar-manifest.json"
$dataRoot = Join-Path $root "var\test\beichen-sidecar-health"
$trustedScriptRoot = Join-Path $resourceRoot "core\beichen_hub\sequence_protocol"
$trustedScriptManifestPath = Join-Path $trustedScriptRoot "bundled_script_manifest.json"

foreach ($required in @($executable, $resourceRoot, $manifestPath)) {
    if (-not (Test-Path -LiteralPath $required)) {
        throw "Missing Beichen sidecar build output: $required"
    }
}
$bundleFiles = @(Get-ChildItem -LiteralPath $bundle -File -Recurse)
if ($bundleFiles | Where-Object { $_.Name -like "python*.exe" }) {
    throw "The sidecar bundle must not expose a standalone Python executable."
}
if ($bundleFiles | Where-Object { $_.Extension -eq ".pyc" }) {
    throw "The sidecar bundle must not contain loose Python bytecode."
}
if (Test-Path -LiteralPath (Join-Path $resourceRoot "core\yichen_llm_workbench")) {
    throw "The Beichen sidecar bundle must not contain the YiChen LLM workbench."
}

& pwsh -NoProfile -ExecutionPolicy Bypass -File `
    (Join-Path $root "tools\sidecar\verify-beichen-sidecar-manifest.ps1") `
    -Bundle $bundle `
    -ManifestPath $manifestPath
if ($LASTEXITCODE -ne 0) {
    throw "Beichen sidecar manifest verification failed."
}

if (-not (Test-Path -LiteralPath $trustedScriptManifestPath -PathType Leaf)) {
    throw "Missing bundled trusted-script manifest: $trustedScriptManifestPath"
}
$trustedScriptRoot = (Resolve-Path -LiteralPath $trustedScriptRoot).Path
$trustedScriptPrefix = $trustedScriptRoot.TrimEnd(
    [IO.Path]::DirectorySeparatorChar,
    [IO.Path]::AltDirectorySeparatorChar
) + [IO.Path]::DirectorySeparatorChar
$trustedScriptManifest = Get-Content -LiteralPath $trustedScriptManifestPath -Raw |
    ConvertFrom-Json -Depth 100
$expectedScripts = @{}
foreach ($handler in @($trustedScriptManifest.handlers)) {
    $sourcePath = [string]$handler.source_path
    $sourceHash = ([string]$handler.source_sha256).ToLowerInvariant()
    $sourceParts = @($sourcePath -split "/")
    if (
        [string]::IsNullOrWhiteSpace($sourcePath) -or
        $sourcePath.Contains("\") -or
        $sourcePath.StartsWith("/") -or
        $sourceParts -contains "" -or
        $sourceParts -contains "." -or
        $sourceParts -contains ".." -or
        [IO.Path]::GetExtension($sourcePath) -ne ".py" -or
        $sourceHash -notmatch "^[0-9a-f]{64}$"
    ) {
        throw "Invalid bundled trusted-script declaration: $sourcePath"
    }
    $candidate = [IO.Path]::GetFullPath(
        (Join-Path $trustedScriptRoot ($sourcePath.Replace("/", [IO.Path]::DirectorySeparatorChar)))
    )
    if (-not $candidate.StartsWith($trustedScriptPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Bundled trusted-script path escapes its package root: $sourcePath"
    }
    if ($expectedScripts.ContainsKey($candidate) -and $expectedScripts[$candidate] -ne $sourceHash) {
        throw "Bundled trusted-script declarations disagree on content: $sourcePath"
    }
    $expectedScripts[$candidate] = $sourceHash
}
if ($expectedScripts.Count -eq 0) {
    throw "The bundled trusted-script manifest contains no handlers."
}

$pythonSources = @($bundleFiles | Where-Object { $_.Extension -eq ".py" })
foreach ($pythonSource in $pythonSources) {
    if (-not $expectedScripts.ContainsKey($pythonSource.FullName)) {
        throw "Unexpected Python source in sidecar bundle: $($pythonSource.FullName)"
    }
}
foreach ($expectedScript in $expectedScripts.GetEnumerator()) {
    if (-not (Test-Path -LiteralPath $expectedScript.Key -PathType Leaf)) {
        throw "Missing bundled trusted script: $($expectedScript.Key)"
    }
    $actualHash = (Get-FileHash -LiteralPath $expectedScript.Key -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectedScript.Value) {
        throw "Bundled trusted-script content does not match its declaration: $($expectedScript.Key)"
    }
}

New-Item -ItemType Directory -Force -Path $dataRoot | Out-Null
$savedPath = $env:PATH
try {
    $env:PATH = ""
    $output = & $executable `
        --health-check `
        --data-root $dataRoot `
        --resource-root $resourceRoot
    if ($LASTEXITCODE -ne 0) {
        throw "Packaged Beichen sidecar health check failed."
    }
}
finally {
    $env:PATH = $savedPath
}
$health = $output | ConvertFrom-Json
if (
    $health.protocol -ne "beichen-sidecar-bootstrap.v1" -or
    $health.status -ne "ready" -or
    $health.version -ne (Get-Content -LiteralPath (Join-Path $root 'package.json') -Raw | ConvertFrom-Json).version
) {
    throw "Packaged Beichen sidecar returned an invalid health result."
}
if (Get-ChildItem -LiteralPath $dataRoot -Filter ".write-probe-*" -Force) {
    throw "Packaged Beichen sidecar left a write probe behind."
}

$managedSource = @"
import os
import sys
def run(arguments):
    return {"value": arguments["value"] + 1, "frozen": bool(getattr(sys, "frozen", False)), "secret_present": "YICHEN_SIDECAR_SESSION_TOKEN" in os.environ}
"@
$sourceBytes = [Text.Encoding]::UTF8.GetBytes($managedSource)
$sourceHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($sourceBytes)).ToLowerInvariant()
$sourceMembersJson = ConvertTo-Json -InputObject @([ordered]@{ path = "materials/entry.py"; sha256 = $sourceHash }) -Depth 20 -Compress
$sourceTreeHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($sourceMembersJson))).ToLowerInvariant()
$workerRequest = [ordered]@{
    protocol = "beichen.managed-script.v2"
    runtime_profile = "python_run_json_v1"
    ref_id = "release_verification"
    version = "1"
    sources = @(@{ path = "materials/entry.py"; source = $managedSource; sha256 = $sourceHash })
    material_path = "materials/entry.py"
    entrypoint = "run"
    definition_hash = $sourceHash
    source_tree_sha256 = $sourceTreeHash
    arguments = @{ value = 41 }
    imports = @("os", "sys")
} | ConvertTo-Json -Depth 20 -Compress
$workerStart = [Diagnostics.ProcessStartInfo]::new()
$workerStart.FileName = $executable
$workerStart.ArgumentList.Add("--managed-script-worker")
$workerStart.UseShellExecute = $false
$workerStart.CreateNoWindow = $true
$workerStart.RedirectStandardInput = $true
$workerStart.RedirectStandardOutput = $true
$workerStart.RedirectStandardError = $true
$workerStart.StandardInputEncoding = [Text.UTF8Encoding]::new($false)
$workerStart.WorkingDirectory = $dataRoot
$workerStart.Environment.Clear()
$workerStart.Environment["PATH"] = ""
$workerStart.Environment["SYSTEMROOT"] = [Environment]::GetEnvironmentVariable("SYSTEMROOT")
$workerStart.Environment["TEMP"] = $dataRoot
$workerStart.Environment["TMP"] = $dataRoot
$worker = [Diagnostics.Process]::new()
$worker.StartInfo = $workerStart
try {
    if (-not $worker.Start()) {
        throw "The fixed packaged SCRIPT utility could not start."
    }
    $workerOutput = $worker.StandardOutput.ReadToEndAsync()
    $workerError = $worker.StandardError.ReadToEndAsync()
    $worker.StandardInput.Write($workerRequest)
    $worker.StandardInput.Close()
    if (-not $worker.WaitForExit(15000)) {
        $worker.Kill($true)
        throw "The fixed packaged SCRIPT utility exceeded its verification deadline."
    }
    $managedResult = $workerOutput.GetAwaiter().GetResult() | ConvertFrom-Json -Depth 100
    if ($worker.ExitCode -ne 0 -or $managedResult.protocol -ne "beichen.managed-script.v2" -or
        $managedResult.status -ne "completed" -or $managedResult.output.value -ne 42 -or
        $managedResult.output.frozen -ne $true -or $managedResult.output.secret_present -ne $false) {
        throw "The packaged SCRIPT utility did not return its actual frozen-process result."
    }
    if ($workerError.GetAwaiter().GetResult().Trim().Length -ne 0) {
        throw "The packaged SCRIPT utility wrote unexpected verification stderr."
    }
} finally {
    $worker.Dispose()
}

Write-Output "Packaged Beichen sidecar starts without system Python and passes health and managed SCRIPT checks."
