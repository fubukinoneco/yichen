#requires -Version 7.0

[CmdletBinding()]
param(
    [ValidateSet("test", "official", "internal")]
    [string]$Profile = "official",
    [Parameter(Mandatory)][string]$CandidateRoot,
    [string]$ReuseRoot = "",
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$candidate = [System.IO.Path]::GetFullPath($CandidateRoot)
$allowedCandidateRoots = @(
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "build")),
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "dist"))
)
$candidateAllowed = $false
foreach ($root in $allowedCandidateRoots) {
    $prefix = $root.TrimEnd("\") + "\"
    if ($candidate.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        $candidateAllowed = $true
        break
    }
}
if (-not $candidateAllowed) {
    throw "Windows model assets may only be staged inside build/ or dist/"
}

$candidateModels = Join-Path $candidate "runtime\model-assets"
$source = if ([string]::IsNullOrWhiteSpace($ReuseRoot)) {
    Join-Path $projectRoot "build\model-assets"
} elseif ([System.IO.Path]::IsPathRooted($ReuseRoot)) {
    [System.IO.Path]::GetFullPath($ReuseRoot)
} else {
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot $ReuseRoot))
}

$assets = [ordered]@{
    pp_ocr_detector_params = "models\ocr\pp-ocrv5\det\inference.pdiparams"
    pp_ocr_detector_graph = "models\ocr\pp-ocrv5\det\inference.json"
    pp_ocr_recognizer_params = "models\ocr\pp-ocrv5\rec\inference.pdiparams"
    pp_ocr_recognizer_graph = "models\ocr\pp-ocrv5\rec\inference.json"
}
if ($Profile -ne "internal") {
    $assets["deepseek_ocr_index"] = "models\ocr\deepseek-ocr\model.safetensors.index.json"
    $assets["deepseek_ocr_weights"] = "models\ocr\deepseek-ocr\model-00001-of-000001.safetensors"
    $assets["deepseek_ocr_config"] = "models\ocr\deepseek-ocr\config.json"
}
$present = @()
$missing = @()
foreach ($entry in $assets.GetEnumerator()) {
    if (Test-Path -LiteralPath (Join-Path $source $entry.Value) -PathType Leaf) {
        $present += [string]$entry.Key
    } else {
        $missing += [string]$entry.Key
    }
}
if ($missing.Count -gt 0) {
    throw "Windows model asset source is incomplete: $($missing -join ', ')"
}

$sourceKind = "embedded"
$sourceModelsRoot = Join-Path $source "models"
$selectedSourceRoot = $sourceModelsRoot
$sourceDirectoryPaths = @($sourceModelsRoot)
if ($Profile -eq "internal") {
    $sourceOcrRoot = Join-Path $sourceModelsRoot "ocr"
    $selectedSourceRoot = Join-Path $sourceOcrRoot "pp-ocrv5"
    $sourceDirectoryPaths += @($sourceOcrRoot, $selectedSourceRoot)
}
foreach ($retiredDirectory in @("qwen3.5-0.8b-q8_0", "qwen3.5-2b-q8_0")) {
    if (Test-Path -LiteralPath (Join-Path $sourceModelsRoot $retiredDirectory)) {
        throw "Windows model asset source contains a retired bundled model: $retiredDirectory"
    }
}
foreach ($directoryPath in $sourceDirectoryPaths) {
    $sourceDirectoryItem = Get-Item -LiteralPath $directoryPath -Force
    if (
        -not $sourceDirectoryItem.PSIsContainer -or
        ($sourceDirectoryItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
    ) {
        throw "Windows model asset source selected root and ancestors must be real directories: $directoryPath"
    }
}
$sourceLinks = Get-ChildItem -LiteralPath $selectedSourceRoot -Recurse -Force | Where-Object {
    ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
}
if ($sourceLinks) {
    throw "Windows model asset source must not contain directory links"
}
$sourceFiles = Get-ChildItem -LiteralPath $selectedSourceRoot -Recurse -File -Force
$sourceFilesByRelative = [System.Collections.Generic.Dictionary[string, System.IO.FileInfo]]::new(
    [System.StringComparer]::Ordinal
)
$sourceRelativePaths = [System.Collections.Generic.List[string]]::new()
foreach ($file in $sourceFiles) {
    $relative = $file.FullName.Substring($sourceModelsRoot.Length + 1).Replace("\", "/")
    $sourceFilesByRelative.Add($relative, $file)
    $sourceRelativePaths.Add($relative)
}
$sourceRelativePaths.Sort([System.StringComparer]::Ordinal)
$sourceTreeHash = [System.Security.Cryptography.SHA256]::Create()
try {
    foreach ($relative in $sourceRelativePaths) {
        $file = $sourceFilesByRelative[$relative]
        $fileHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $line = "$relative`0$($file.Length)`0$fileHash`n"
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($line)
        [void]$sourceTreeHash.TransformBlock($bytes, 0, $bytes.Length, $null, 0)
    }
    [void]$sourceTreeHash.TransformFinalBlock([byte[]]::new(0), 0, 0)
    $sourceTreeDigest = ([System.BitConverter]::ToString($sourceTreeHash.Hash)).Replace("-", "").ToLowerInvariant()
} finally {
    $sourceTreeHash.Dispose()
}
$manifest = [ordered]@{
    schema_version = 1
    profile = $Profile
    source_kind = $sourceKind
    present = $present
    missing = $missing
    file_count = @($sourceFiles).Count
    total_bytes = [long](($sourceFiles | Measure-Object Length -Sum).Sum)
    tree_sha256 = $sourceTreeDigest
}
if ($DryRun) {
    $manifest | ConvertTo-Json -Depth 4
    return
}

if (Test-Path -LiteralPath $candidateModels) {
    $existing = Get-Item -LiteralPath $candidateModels -Force
    if (($existing.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        $existing.Delete()
    } else {
        Remove-Item -LiteralPath $candidateModels -Recurse -Force
    }
}
New-Item -ItemType Directory -Path (Split-Path -Parent $candidateModels) -Force | Out-Null
New-Item -ItemType Directory -Path $candidateModels -Force | Out-Null
$destinationModelsRoot = Join-Path $candidateModels "models"
if ($Profile -eq "internal") {
    $destinationOcrRoot = Join-Path $destinationModelsRoot "ocr"
    New-Item -ItemType Directory -Path $destinationOcrRoot -Force | Out-Null
    Copy-Item -LiteralPath $selectedSourceRoot -Destination (Join-Path $destinationOcrRoot "pp-ocrv5") -Recurse -Force
} else {
    Copy-Item -LiteralPath $selectedSourceRoot -Destination $destinationModelsRoot -Recurse -Force
}

$manifestPath = Join-Path $candidate "yichen-model-assets-manifest.json"
$json = ($manifest | ConvertTo-Json -Depth 4) + [Environment]::NewLine
[System.IO.File]::WriteAllText($manifestPath, $json, [System.Text.UTF8Encoding]::new($false))
Write-Output "Windows $Profile model assets: $sourceKind; present=$($present.Count); missing=$($missing.Count)"
