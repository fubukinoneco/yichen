[CmdletBinding()]
param(
    [string]$CandidateRoot = "dist\.release-staging\yichen-v0.1.0-windows-x64",
    [string]$ArchivePath = "dist\yichen-v0.1.0-windows-x64.zip",
    [ValidateSet("test", "official")]
    [string]$PackageProfile = "official",
    [string]$ModelAssetRoot = "build\model-assets",
    [string]$NodeHome = "var\build-tools\node-v24.22.1-win-x64",
    [switch]$TemporaryAuthBypassCapable,
    [switch]$SkipFrontendBuild,
    [switch]$SkipDesktopBuild,
    [switch]$SkipSidecarBuild
)

if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "PowerShell 7 or newer is required. Re-run this release entry with pwsh."
}

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
if ($PackageProfile -ne "official") {
    throw "Portable release packaging accepts only the official profile; use build-windows-test-candidate.ps1 for test candidates."
}
if ($TemporaryAuthBypassCapable) {
    throw "Official Windows release packaging forbids temporary authentication capability."
}
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$distRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot "dist"))

function Resolve-DistChild {
    param([Parameter(Mandatory)][string]$Path)

    $resolved = if ([System.IO.Path]::IsPathRooted($Path)) {
        [System.IO.Path]::GetFullPath($Path)
    } else {
        [System.IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
    }
    $prefix = $distRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    if (-not $resolved.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Release output must remain inside dist/"
    }
    return $resolved
}

$candidateRoot = Resolve-DistChild -Path $CandidateRoot
$archivePath = Resolve-DistChild -Path $ArchivePath
New-Item -ItemType Directory -Path $distRoot -Force | Out-Null

$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot "build-windows-test-candidate.ps1") `
    -OutputRoot $candidateRoot `
    -PackageProfile $PackageProfile `
    -ModelAssetRoot $ModelAssetRoot `
    -NodeHome $NodeHome `
    -SkipFrontendBuild:$SkipFrontendBuild `
    -SkipDesktopBuild:$SkipDesktopBuild `
    -SkipSidecarBuild:$SkipSidecarBuild
$buildExitCode = $global:LASTEXITCODE
if ($buildExitCode -ne 0) {
    throw "Windows release candidate build failed with exit code $buildExitCode"
}

$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot "verify-windows-test-candidate.ps1") `
    -CandidateRoot $candidateRoot `
    -PackageProfile $PackageProfile
$verificationExitCode = $global:LASTEXITCODE
if ($verificationExitCode -ne 0) {
    throw "Windows release candidate verification failed with exit code $verificationExitCode"
}

$sealedManifest = Get-Content -LiteralPath (Join-Path $candidateRoot "yichen-release-manifest.json") -Raw | ConvertFrom-Json
$hashLines = @($sealedManifest.program_files | ForEach-Object { "$($_.sha256)  $($_.path)" })
$manifestHash = Get-Sha256Hex -LiteralPath (Join-Path $candidateRoot "yichen-release-manifest.json")
$hashLines += "$manifestHash  yichen-release-manifest.json"
[System.IO.File]::WriteAllLines(
    (Join-Path $candidateRoot "SHA256SUMS.txt"),
    $hashLines,
    [System.Text.UTF8Encoding]::new($false)
)

$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot "check-release-purity.ps1") `
    -CandidateRoot $candidateRoot `
    -VerifiedOcrRuntime
$purityExitCode = $global:LASTEXITCODE
if ($purityExitCode -ne 0) {
    throw "Windows release candidate purity validation failed with exit code $purityExitCode"
}

$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot "publish-release-archive.ps1") `
    -CandidateRoot $candidateRoot `
    -ArchivePath $archivePath
$archiveExitCode = $global:LASTEXITCODE
if ($archiveExitCode -ne 0) {
    throw "Windows release archive publication failed with exit code $archiveExitCode"
}
