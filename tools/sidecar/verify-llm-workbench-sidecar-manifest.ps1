#requires -Version 7.0

param(
    [Parameter(Mandatory)][string]$Bundle,
    [Parameter(Mandatory)][string]$ManifestPath,
    [string]$ExpectedVersion = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

if (-not $ExpectedVersion) {
    $root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
    $ExpectedVersion = (Get-Content -LiteralPath (Join-Path $root 'package.json') -Raw | ConvertFrom-Json).version
}
$bundleRoot = (Resolve-Path -LiteralPath $Bundle).Path
$manifest = Get-Content -LiteralPath $ManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
if (
    $manifest.schema_version -ne 1 -or
    $manifest.runtime_id -ne "llm-workbench-sidecar" -or
    $manifest.runtime_version -cne $ExpectedVersion
) {
    throw "LLM Workbench sidecar manifest identity is invalid"
}
$entries = @($manifest.files)
$paths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
foreach ($entry in $entries) {
    $relative = [string]$entry.path
    $segments = @($relative.Split([char]'/'))
    if (
        [string]::IsNullOrWhiteSpace($relative) -or
        [System.IO.Path]::IsPathRooted($relative) -or
        $relative.Contains('\') -or
        $relative.Contains(':') -or
        @($segments | Where-Object { $_ -in @("", ".", "..") }).Count -gt 0 -or
        -not $paths.Add($relative)
    ) {
        throw "LLM Workbench sidecar manifest path is invalid"
    }
    $file = Join-Path $bundleRoot ($relative.Replace('/', '\'))
    if (
        -not (Test-Path -LiteralPath $file -PathType Leaf) -or
        (Get-Item -LiteralPath $file).Length -ne [long]$entry.length -or
        (Get-Sha256Hex -LiteralPath $file) -ne ([string]$entry.sha256).ToLowerInvariant()
    ) {
        throw "LLM Workbench sidecar manifest content mismatch: $relative"
    }
}
$actual = @(Get-ChildItem -LiteralPath $bundleRoot -Recurse -File)
if ($actual.Count -ne $entries.Count) {
    throw "LLM Workbench sidecar manifest does not cover the complete bundle"
}
foreach ($file in $actual) {
    $relative = $file.FullName.Substring($bundleRoot.Length).TrimStart('\').Replace('\', '/')
    if (-not $paths.Contains($relative)) {
        throw "LLM Workbench sidecar contains an unlisted file: $relative"
    }
}
Write-Output "LLM Workbench sidecar manifest verified at $bundleRoot"
