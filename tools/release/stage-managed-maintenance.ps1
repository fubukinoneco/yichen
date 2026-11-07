[CmdletBinding()]
param([Parameter(Mandatory=$true)][string]$CandidateRoot)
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
foreach ($name in @('check-deps.bat','update-deps.bat','update.bat','maintenance.ps1')) {
    $target = Join-Path $candidate $name
    if (Test-Path -LiteralPath $target) { throw "Refusing an existing managed entrypoint: $name" }
    Copy-Item -LiteralPath (Join-Path $source $name) -Destination $target
}
foreach ($name in @('dependencies.json','update.json','LICENSE-minisign-verify.txt')) {
    $target = Join-Path $maintenance $name
    if (Test-Path -LiteralPath $target) { throw "Refusing an existing managed control file: $name" }
    Copy-Item -LiteralPath (Join-Path $source $name) -Destination $target
}
