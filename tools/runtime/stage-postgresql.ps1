#requires -Version 7.0

param(
    [string]$ReleaseRoot,
    [switch]$AllowEmbeddedDependencyData
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$manifestPath = Join-Path $repoRoot 'third_party\postgresql\windows-x86_64.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$sourcePath = [System.IO.Path]::GetFullPath((Join-Path $repoRoot $manifest.generated_directory))
if ([string]::IsNullOrWhiteSpace($ReleaseRoot)) {
    $ReleaseRoot = Join-Path $repoRoot 'build\yichen-runtime-stage'
}
elseif (-not [System.IO.Path]::IsPathRooted($ReleaseRoot)) {
    $ReleaseRoot = Join-Path $repoRoot $ReleaseRoot
}
$ReleaseRoot = [System.IO.Path]::GetFullPath($ReleaseRoot)

$allowedRoots = @(
    [System.IO.Path]::GetFullPath((Join-Path $repoRoot 'build')),
    [System.IO.Path]::GetFullPath((Join-Path $repoRoot 'dist'))
)
$releaseAllowed = $false
foreach ($allowedRoot in $allowedRoots) {
    $prefix = $allowedRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    if ($ReleaseRoot.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        $releaseAllowed = $true
        break
    }
}
if (-not $releaseAllowed) {
    throw 'PostgreSQL release staging root must be inside build/ or dist/'
}

& (Join-Path $repoRoot 'tools\release\release-target-safety.ps1') `
    -TargetRoot $ReleaseRoot `
    -AllowEmbeddedDependencyData:$AllowEmbeddedDependencyData

& (Join-Path $PSScriptRoot 'prepare-postgresql.ps1') -VerifyOnly
if ($LASTEXITCODE -ne 0) {
    throw 'Prepared PostgreSQL runtime verification failed'
}

$targetPath = Join-Path $ReleaseRoot $manifest.release_directory
if (Test-Path -LiteralPath $targetPath) {
    Remove-Item -LiteralPath $targetPath -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $targetPath | Out-Null
Copy-Item -Path (Join-Path $sourcePath '*') -Destination $targetPath -Recurse -Force

foreach ($relativePath in $manifest.required_files) {
    if (-not (Test-Path -LiteralPath (Join-Path $targetPath $relativePath) -PathType Leaf)) {
        throw "Staged PostgreSQL runtime is missing required file: $relativePath"
    }
}
$probePath = Join-Path $targetPath $manifest.version_probe.executable
$probeOutput = (& $probePath @($manifest.version_probe.arguments) 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $probeOutput -ne $manifest.version_probe.expected_output) {
    throw 'Staged PostgreSQL runtime version probe failed'
}

Write-Host "Staged PostgreSQL runtime: $probeOutput"
Write-Host "Release runtime path: $targetPath"
