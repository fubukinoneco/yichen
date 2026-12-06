#requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CandidateRoot,
    [string]$SourceRoot = "build\ocr-runtime-source"
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$candidate = [System.IO.Path]::GetFullPath($CandidateRoot)
$allowedCandidateRoots = @(
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "build")),
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "dist"))
)
if (-not ($allowedCandidateRoots | Where-Object {
    $candidate.StartsWith($_.TrimEnd("\") + "\", [System.StringComparison]::OrdinalIgnoreCase)
})) {
    throw "Windows OCR runtime may only be staged inside build/ or dist/"
}

$source = if ([System.IO.Path]::IsPathRooted($SourceRoot)) {
    [System.IO.Path]::GetFullPath($SourceRoot)
} else {
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot $SourceRoot))
}
$sourceItem = Get-Item -LiteralPath $source -Force
if (
    -not $sourceItem.PSIsContainer -or
    ($sourceItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
) {
    throw "OCR runtime source must be a real directory"
}
$sourceTopLevel = @(Get-ChildItem -LiteralPath $source -Force | Select-Object -ExpandProperty Name)
if (
    @($sourceTopLevel).Count -ne 2 -or
    $sourceTopLevel -notcontains "python-runtime" -or
    $sourceTopLevel -notcontains "assets"
) {
    throw "OCR runtime source may contain only python-runtime and assets"
}
$pythonRuntime = Join-Path $source "python-runtime"
$fontRoot = Join-Path $source "assets\fonts"
$fontManifestPath = Join-Path $fontRoot "font-manifest.json"
foreach ($required in @($pythonRuntime, $fontRoot, $fontManifestPath)) {
    if (-not (Test-Path -LiteralPath $required)) {
        throw "OCR runtime source is incomplete: $required"
    }
}
$fontManifest = Get-Content -LiteralPath $fontManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
if (
    $fontManifest.font_file -ne "NotoSansSC-VF.ttf" -or
    $fontManifest.license_spdx -ne "OFL-1.1" -or
    $fontManifest.license_file -ne "LICENSE-NOTO-CJK-OFL-1.1.txt"
) {
    throw "OCR runtime font manifest is invalid"
}
foreach ($asset in @(
    [pscustomobject]@{ Path = (Join-Path $fontRoot $fontManifest.font_file); Size = [long]$fontManifest.size_bytes; Hash = [string]$fontManifest.sha256 },
    [pscustomobject]@{ Path = (Join-Path $fontRoot $fontManifest.license_file); Size = [long]$fontManifest.license_size_bytes; Hash = [string]$fontManifest.license_sha256 }
)) {
    $item = Get-Item -LiteralPath $asset.Path -Force
    if (
        -not $item.PSIsContainer -and
        $item.Length -eq $asset.Size -and
        (Get-Sha256Hex -LiteralPath $asset.Path) -eq $asset.Hash.ToLowerInvariant()
    ) {
        continue
    }
    throw "OCR runtime font asset does not match its pinned manifest: $($asset.Path)"
}
$payloads = Get-ChildItem -LiteralPath $source -Recurse -File | Where-Object {
    $_.Extension -in @(".gguf", ".safetensors", ".pdiparams")
}
if ($payloads) {
    throw "OCR runtime source must not contain model payloads"
}
$pythonSourcePaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
Get-ChildItem -LiteralPath $source -Recurse -Force | ForEach-Object {
    if (($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "OCR runtime source must not contain directory links"
    }
    if ($_ -is [System.IO.FileInfo] -and $_.Extension -ceq ".py") {
        [void]$pythonSourcePaths.Add($_.FullName)
    }
}

$target = Join-Path $candidate "runtime\ocr-runtime"
if (Test-Path -LiteralPath $target) {
    Remove-Item -LiteralPath $target -Recurse -Force
}
New-Item -ItemType Directory -Path $target -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $source "assets") -Destination $target -Recurse -Force
$targetPythonRuntime = Join-Path $target "python-runtime"
New-Item -ItemType Directory -Path $targetPythonRuntime -Force | Out-Null
$deferredDeepSeekTopLevelEntries = @(
    "accelerate",
    "functorch",
    "psutil",
    "torch",
    "torchgen",
    "torchvision"
)
function Test-DeferredDeepSeekRuntimeEntry([string]$Name) {
    if ($Name -in $deferredDeepSeekTopLevelEntries) {
        return $true
    }
    return $Name -match '(?i)^(accelerate|psutil|torch|torchvision)-.+\.dist-info$'
}
function Copy-OcrPythonRuntimeEntry([System.IO.FileSystemInfo]$Entry, [string]$Destination) {
    $path = [System.IO.Path]::Combine($Destination, $Entry.Name)
    if ($Entry -is [System.IO.DirectoryInfo]) {
        [void][System.IO.Directory]::CreateDirectory($path)
        foreach ($child in (Get-ChildItem -LiteralPath $Entry.FullName -Force)) {
            Copy-OcrPythonRuntimeEntry -Entry $child -Destination $path
        }
        return
    }
    # The frozen worker disables bytecode writes; omit only recognized caches backed by source.
    if (
        $Entry.Directory.Name -ceq "__pycache__" -and
        $Entry.Name -cmatch '\A(?<module>[^.]+)\.cpython-313(?:\.opt-[12])?\.pyc\z' -and
        $pythonSourcePaths.Contains([System.IO.Path]::Combine($Entry.Directory.Parent.FullName, "$($Matches.module).py"))
    ) {
        return
    }
    [System.IO.File]::Copy($Entry.FullName, $path, $false)
}
Get-ChildItem -LiteralPath $pythonRuntime -Force | Where-Object {
    -not (Test-DeferredDeepSeekRuntimeEntry -Name $_.Name)
} | ForEach-Object {
    if ($_.Name -eq "bin") {
        $targetBin = Join-Path $targetPythonRuntime "bin"
        New-Item -ItemType Directory -Path $targetBin -Force | Out-Null
        Get-ChildItem -LiteralPath $_.FullName -Force | ForEach-Object {
            if (
                $_.Name -notin @("torchfrtrace.exe", "torchrun.exe") -and
                $_.Name -notmatch '(?i)^accelerate(?:-.+)?\.exe$'
            ) {
                Copy-OcrPythonRuntimeEntry -Entry $_ -Destination $targetBin
            }
        }
    } else {
        Copy-OcrPythonRuntimeEntry -Entry $_ -Destination $targetPythonRuntime
    }
}
$stagedDeepSeekDistributions = Get-ChildItem -LiteralPath $targetPythonRuntime -Directory -Recurse -Force | Where-Object {
    $_.Name -match '(?i)^(accelerate|psutil|torch|torchvision)-.+\.dist-info$'
}
if ($stagedDeepSeekDistributions) {
    throw "Staged OCR runtime contains deferred DeepSeek distribution metadata"
}
foreach ($entry in $deferredDeepSeekTopLevelEntries) {
    if (Test-Path -LiteralPath (Join-Path $targetPythonRuntime $entry)) {
        throw "Staged OCR runtime contains deferred DeepSeek runtime entry: $entry"
    }
}
$stagedDeepSeekLaunchers = Get-ChildItem -LiteralPath (Join-Path $targetPythonRuntime "bin") -File -ErrorAction SilentlyContinue | Where-Object {
    $_.Name -in @("torchfrtrace.exe", "torchrun.exe") -or
    $_.Name -match '(?i)^accelerate(?:-.+)?\.exe$'
}
if ($stagedDeepSeekLaunchers) {
    throw "Staged OCR runtime contains deferred DeepSeek command launchers"
}

$files = Get-ChildItem -LiteralPath $target -Recurse -File
$treeHash = [System.Security.Cryptography.SHA256]::Create()
try {
    foreach ($file in ($files | Sort-Object FullName)) {
        $relative = $file.FullName.Substring($target.Length + 1).Replace("\", "/")
        $fileHash = Get-Sha256Hex -LiteralPath $file.FullName
        $line = "$relative`0$($file.Length)`0$fileHash`n"
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($line)
        [void]$treeHash.TransformBlock($bytes, 0, $bytes.Length, $null, 0)
    }
    [void]$treeHash.TransformFinalBlock([byte[]]::new(0), 0, 0)
    $treeDigest = ([System.BitConverter]::ToString($treeHash.Hash)).Replace("-", "").ToLowerInvariant()
} finally {
    $treeHash.Dispose()
}
$manifest = [ordered]@{
    schema_version = 1
    runtime_id = "yichen-ocr-runtime"
    source = "build/ocr-runtime-source"
    pp_ocr_runtime = "required"
    deepseek_ocr_runtime = "deferred_not_packaged"
    deepseek_ocr_excluded_entries = @(
        "accelerate", "functorch", "psutil", "torch", "torchgen", "torchvision"
    )
    file_count = @($files).Count
    total_bytes = [long](($files | Measure-Object Length -Sum).Sum)
    tree_sha256 = $treeDigest
    font = [ordered]@{
        family = [string]$fontManifest.font_family
        version = [string]$fontManifest.version
        sha256 = [string]$fontManifest.sha256
        license_spdx = [string]$fontManifest.license_spdx
        license_sha256 = [string]$fontManifest.license_sha256
    }
}
$manifestPath = Join-Path $candidate "runtime\ocr-runtime-manifest.json"
[System.IO.File]::WriteAllText(
    $manifestPath,
    ($manifest | ConvertTo-Json -Depth 4) + [Environment]::NewLine,
    [System.Text.UTF8Encoding]::new($false)
)
Write-Output "Windows OCR runtime staged at $target"
