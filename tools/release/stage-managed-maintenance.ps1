[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$CandidateRoot,
    [string]$SoVitsPublisherWheelhouse
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$projectRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$source = Join-Path $projectRoot 'assets/maintenance'
$candidate = (Resolve-Path -LiteralPath $CandidateRoot).Path
if (Test-Path -LiteralPath (Join-Path $candidate 'yichen-release-manifest.json')) {
    $manifest = Get-Content -LiteralPath (Join-Path $candidate 'yichen-release-manifest.json') -Raw | ConvertFrom-Json
    if ($manifest.schema_version -ne 1) { throw 'Managed entrypoints may only be staged before sealing a new candidate.' }
}
foreach ($item in @((Get-Item -LiteralPath $candidate), (Get-Item -LiteralPath $source))) {
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'Managed staging forbids links.' }
}
$maintenance = Join-Path $candidate 'runtime/maintenance'
if (-not (Test-Path -LiteralPath $maintenance -PathType Container)) { throw 'Stage the native maintenance helper first.' }
$entrypoints = @('update.bat','repair.bat','maintenance.ps1')
$legacyDependencyEntrypoints = @('check-deps.bat','update-deps.bat')
$controls = @('dependencies.json','update.json','LICENSE-minisign-verify.txt')
foreach ($name in @($entrypoints + $legacyDependencyEntrypoints)) {
    $target = Join-Path $candidate $name
    if (Test-Path -LiteralPath $target) { throw "Refusing an existing managed entrypoint: $name" }
}
foreach ($name in $controls) {
    $target = Join-Path $maintenance $name
    if (Test-Path -LiteralPath $target) { throw "Refusing an existing managed control file: $name" }
}
$wheelhouseArgs = @()
if ($SoVitsPublisherWheelhouse) { $wheelhouseArgs = @('--wheelhouse', $SoVitsPublisherWheelhouse) }
& python -B (Join-Path $PSScriptRoot 'stage_sovits_bundled_wheels.py') `
    --lock (Join-Path $source 'dependencies.json') --maintenance-root $maintenance @wheelhouseArgs
if ($LASTEXITCODE -ne 0) { throw 'Managed SoVITS compatibility wheel staging failed.' }
foreach ($name in $entrypoints) { [IO.File]::Copy((Join-Path $source $name), (Join-Path $candidate $name), $false) }
foreach ($name in $controls) { [IO.File]::Copy((Join-Path $source $name), (Join-Path $maintenance $name), $false) }
