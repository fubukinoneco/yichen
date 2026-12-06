#requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Bundle,
    [Parameter(Mandatory)][string]$ManifestPath,
    [string]$FixedChartVendorLock
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

$bundlePath = [System.IO.Path]::GetFullPath($Bundle)
$resolvedManifestPath = [System.IO.Path]::GetFullPath($ManifestPath)
if (-not (Test-Path -LiteralPath $bundlePath -PathType Container)) {
    throw "Beichen sidecar bundle is unavailable: $bundlePath"
}
if (-not (Test-Path -LiteralPath $resolvedManifestPath -PathType Leaf)) {
    throw "Beichen sidecar manifest is unavailable: $resolvedManifestPath"
}

$manifest = Get-Content -LiteralPath $resolvedManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$entries = @($manifest.files)
if ($manifest.schema_version -ne 1 -or $entries.Count -lt 1) {
    throw "Beichen sidecar manifest metadata is invalid"
}

if ($FixedChartVendorLock) {
    $chartPrefix = '_internal/core/beichen_hub/data_chart_toolkit/assets/vendor/'
    $lock = Get-Content -LiteralPath $FixedChartVendorLock -Raw -Encoding UTF8 | ConvertFrom-Json -AsHashtable
    if ($lock.schema_version -ne 1 -or $lock.files -isnot [System.Collections.IDictionary] -or $lock.files.Count -lt 1) {
        throw 'Fixed chart vendor lock metadata is invalid'
    }
    $chartRows = [System.Collections.Generic.Dictionary[string,string]]::new([System.StringComparer]::Ordinal)
    foreach ($entry in $entries) {
        $relative = [string]$entry.path
        if ($relative.StartsWith($chartPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            if (-not $relative.StartsWith($chartPrefix, [System.StringComparison]::Ordinal) -or
                -not $chartRows.TryAdd($relative.Substring($chartPrefix.Length), [string]$entry.sha256)) {
                throw "Invalid duplicate or case-variant chart vendor member: $relative"
            }
        }
    }
    if ($chartRows.Count -ne $lock.files.Count) { throw 'Fixed chart vendor members do not match the lock' }
    foreach ($entry in $lock.files.GetEnumerator()) {
        if (-not $chartRows.ContainsKey($entry.Key) -or $chartRows[$entry.Key] -cne $entry.Value) {
            throw "Fixed chart vendor member or digest does not match the lock: $($entry.Key)"
        }
    }
}

$bundlePrefix = $bundlePath.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
$manifestPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
foreach ($entry in $entries) {
    $relative = [string]$entry.path
    $segments = @($relative.Split([char]'/'))
    if (
        [string]::IsNullOrWhiteSpace($relative) -or
        [System.IO.Path]::IsPathRooted($relative) -or
        $relative.Contains('\') -or
        $relative.Contains(':') -or
        $segments.Count -lt 1 -or
        @($segments | Where-Object { $_ -in @("", ".", "..") }).Count -gt 0
    ) {
        throw "Beichen sidecar manifest path is invalid: $relative"
    }
    if (-not $manifestPaths.Add($relative)) {
        throw "Beichen sidecar manifest contains a duplicate path: $relative"
    }

    try {
        $expectedLength = [System.Convert]::ToInt64($entry.length)
    } catch {
        throw "Beichen sidecar manifest length is invalid: $relative"
    }
    $expectedHash = [string]$entry.sha256
    if ($expectedLength -lt 0 -or $expectedHash -notmatch '^[0-9a-fA-F]{64}$') {
        throw "Beichen sidecar manifest file metadata is invalid: $relative"
    }

    $target = [System.IO.Path]::GetFullPath((Join-Path $bundlePath ($relative.Replace('/', '\'))))
    if (-not $target.StartsWith($bundlePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Beichen sidecar manifest path escaped the bundle: $relative"
    }
    if (-not (Test-Path -LiteralPath $target -PathType Leaf)) {
        throw "Beichen sidecar manifest file is missing: $relative"
    }
    $file = Get-Item -LiteralPath $target
    if ($file.Length -ne $expectedLength) {
        throw "Beichen sidecar manifest length mismatch: $relative"
    }
    $actualHash = Get-Sha256Hex -LiteralPath $target
    if ($actualHash -ne $expectedHash.ToLowerInvariant()) {
        throw "Beichen sidecar manifest hash mismatch: $relative"
    }
}

$bundleFiles = @(Get-ChildItem -LiteralPath $bundlePath -File -Recurse)
if ($bundleFiles.Count -ne $entries.Count) {
    throw "Beichen sidecar manifest does not describe the complete bundle"
}
foreach ($file in $bundleFiles) {
    $relative = $file.FullName.Substring($bundlePath.Length).TrimStart([char]'\').Replace('\', '/')
    if (-not $manifestPaths.Contains($relative)) {
        throw "Beichen sidecar bundle contains an unlisted file: $relative"
    }
}

Write-Output "Beichen sidecar manifest verification passed: $bundlePath"
