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

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "../..")).ProviderPath
$pathComparison = if ($IsWindows) {
    [System.StringComparison]::OrdinalIgnoreCase
} else {
    [System.StringComparison]::Ordinal
}

function Get-PlainAbsolutePath {
    param([string]$Path)

    $absolute = [System.IO.Path]::TrimEndingDirectorySeparator(
        [System.IO.Path]::GetFullPath($Path, $projectRoot)
    )
    $chain = [System.Collections.Generic.List[string]]::new()
    $cursor = $absolute
    while (-not [string]::IsNullOrEmpty($cursor)) {
        $chain.Add($cursor)
        $parent = [System.IO.Directory]::GetParent($cursor)
        $cursor = if ($null -eq $parent) { $null } else { $parent.FullName }
    }
    $chain.Reverse()
    # Inspect ancestors first, without traversing an unchecked linked ancestor.
    foreach ($part in $chain) {
        try {
            $item = Get-Item -LiteralPath $part -Force -ErrorAction Stop
        } catch [System.Management.Automation.ItemNotFoundException] {
            continue
        }
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Staging paths must not contain symlinks or reparse points: $part"
        }
        if (-not $part.Equals($absolute, $pathComparison) -and -not $item.PSIsContainer) {
            throw "Staging path ancestor must be a directory: $part"
        }
        $resolved = [System.IO.Path]::TrimEndingDirectorySeparator(
            [System.IO.Path]::GetFullPath((Resolve-Path -LiteralPath $part).ProviderPath)
        )
        if (-not $resolved.Equals($part, $pathComparison)) {
            throw "Staging paths must resolve without aliases: $part"
        }
    }
    return $absolute
}

function Test-PathWithin {
    param([string]$Path, [string]$Root)

    $prefix = $Root.TrimEnd([char[]]@(
        [System.IO.Path]::DirectorySeparatorChar,
        [System.IO.Path]::AltDirectorySeparatorChar
    )) + [System.IO.Path]::DirectorySeparatorChar
    return ($Path.Equals($Root, $pathComparison) -or $Path.StartsWith($prefix, $pathComparison))
}

function Get-ExactDirectory {
    param([string]$Parent, [string]$Name, [switch]$AllowMissing)

    $plainParent = Get-PlainAbsolutePath $Parent
    if (-not (Test-Path -LiteralPath $plainParent -PathType Container)) {
        if ($AllowMissing -and -not (Test-Path -LiteralPath $plainParent)) {
            return (Join-Path $plainParent $Name)
        }
        throw "Staging directory parent is unavailable: $plainParent"
    }
    $matches = @(Get-ChildItem -LiteralPath $plainParent -Force | Where-Object {
        $_.Name.TrimEnd([char[]]'. ') -ieq $Name
    })
    if ($matches.Count -eq 0 -and $AllowMissing) {
        return (Join-Path $plainParent $Name)
    }
    if ($matches.Count -ne 1 -or $matches[0].Name -cne $Name) {
        throw "Staging requires an exact-case directory: $(Join-Path $plainParent $Name)"
    }
    $plain = Get-PlainAbsolutePath $matches[0].FullName
    if (-not $matches[0].PSIsContainer) {
        throw "Staging path must be a real directory: $plain"
    }
    return $plain
}

function Get-PlainTreeEntries {
    param([string]$Root)

    $plainRoot = Get-PlainAbsolutePath $Root
    if (-not (Get-Item -LiteralPath $plainRoot -Force).PSIsContainer) {
        throw "Staging tree root must be a directory: $plainRoot"
    }
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($plainRoot)
    while ($pending.Count -gt 0) {
        $directory = Get-PlainAbsolutePath ($pending.Pop())
        foreach ($item in Get-ChildItem -LiteralPath $directory -Force) {
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Staging trees must not contain symlinks or reparse points: $($item.FullName)"
            }
            Write-Output $item
            if ($item.PSIsContainer) { $pending.Push($item.FullName) }
        }
    }
}

function Assert-SourceBundledModelPath {
    param([string]$RelativePath, [bool]$IsDirectory)

    $approvedDirectory = "qwen3.5-0.8b-q8_0"
    $approvedFile = "$approvedDirectory/Qwen3.5-0.8B-Q8_0.gguf"
    $hasApprovedName = $false
    foreach ($segment in $RelativePath -split '/') {
        $normalized = $segment.TrimEnd([char[]]'. ').ToLowerInvariant()
        if ($normalized -in @("qwen3.5-2b-q8_0", "qwen3.5-2b-q8_0.gguf")) {
            throw "Windows model asset source contains a retired bundled model: $RelativePath"
        }
        if ($normalized -in @("qwen3.5-0.8b-q8_0", "qwen3.5-0.8b-q8_0.gguf")) {
            $hasApprovedName = $true
        }
    }
    if ($hasApprovedName -and -not (
        ($RelativePath -ceq $approvedDirectory -and $IsDirectory) -or
        ($RelativePath -ceq $approvedFile -and -not $IsDirectory)
    )) {
        throw "Windows model asset source contains an unapproved bundled model path: $RelativePath"
    }
}

function Get-ModelSourceFiles {
    param([string]$Root, [string[]]$SelectedRoots)

    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($Root)
    while ($pending.Count -gt 0) {
        $directory = Get-PlainAbsolutePath ($pending.Pop())
        foreach ($item in Get-ChildItem -LiteralPath $directory -Force) {
            $relative = [System.IO.Path]::GetRelativePath($Root, $item.FullName).Replace("\", "/")
            Assert-SourceBundledModelPath -RelativePath $relative -IsDirectory ([bool]$item.PSIsContainer)
            $selected = $false
            foreach ($selectedRoot in $SelectedRoots) {
                if (Test-PathWithin $item.FullName $selectedRoot) {
                    $selected = $true
                    break
                }
            }
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                if ($selected) {
                    throw "Selected model assets must not contain symlinks or reparse points: $($item.FullName)"
                }
                # Unselected links are never followed or copied.
                continue
            }
            if ($item.PSIsContainer) {
                $pending.Push($item.FullName)
            } elseif ($selected) {
                Write-Output $item
            }
        }
    }
}

function Assert-CandidateDestination {
    foreach ($root in $allowedCandidateRoots) {
        [void](Get-PlainAbsolutePath $root)
    }
    foreach ($path in @($candidate, $candidateRuntime, $candidateModels, $manifestPath)) {
        $absolute = Get-PlainAbsolutePath $path
        $allowed = $false
        foreach ($root in $allowedCandidateRoots) {
            if (-not $absolute.Equals($root, $pathComparison) -and (Test-PathWithin $absolute $root)) {
                $allowed = $true
                break
            }
        }
        if (-not $allowed) {
            throw "Windows model assets may only be staged inside build/ or dist/"
        }
    }
    # Existing case aliases must not put the GGUF at a noncanonical release path.
    [void](Get-ExactDirectory $candidate "runtime" -AllowMissing)
    [void](Get-ExactDirectory $candidateRuntime "model-assets" -AllowMissing)
    [void](Get-ExactDirectory $candidateModels "models" -AllowMissing)
    $plainSource = Get-PlainAbsolutePath $source
    if ((Test-PathWithin $candidate $plainSource) -or (Test-PathWithin $plainSource $candidate)) {
        throw "Windows model asset source and candidate must not overlap"
    }
}

$candidate = Get-PlainAbsolutePath $CandidateRoot
$source = Get-PlainAbsolutePath $(if ([string]::IsNullOrWhiteSpace($ReuseRoot)) {
    Join-Path $projectRoot "build/model-assets"
} else {
    $ReuseRoot
})
$allowedCandidateRoots = @(
    (Get-PlainAbsolutePath (Join-Path $projectRoot "build"))
    (Get-PlainAbsolutePath (Join-Path $projectRoot "dist"))
)
$candidateRuntime = Join-Path $candidate "runtime"
$candidateModels = Join-Path $candidateRuntime "model-assets"
$manifestPath = Join-Path $candidate "yichen-model-assets-manifest.json"
Assert-CandidateDestination
if (Test-Path -LiteralPath $candidateModels) {
    Get-PlainTreeEntries $candidateModels | Out-Null
}

# Prefer the neutral manifest. The supplied legacy location is a migration
# fallback only; an existing but invalid shared manifest must fail closed.
$modelManifestPath = $null
foreach ($relativePath in @(
    "core/shared/local_llm/local_llm_assets.json",
    "core/yichen_llm_workbench/local_deploy/local_llm_assets.json"
)) {
    $path = Get-PlainAbsolutePath (Join-Path $projectRoot $relativePath)
    try {
        $catalogItem = Get-Item -LiteralPath $path -Force -ErrorAction Stop
    } catch [System.Management.Automation.ItemNotFoundException] {
        continue
    }
    if ($catalogItem.PSIsContainer) { throw "Local LLM asset manifest must be a file: $path" }
    $modelManifestPath = $path
    break
}
if ($null -eq $modelManifestPath) {
    throw "Canonical local LLM asset manifest is unavailable"
}
$catalog = Get-Content -LiteralPath $modelManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
if ($null -eq $catalog.PSObject.Properties["models"]) {
    throw "Local LLM asset manifest has no model inventory: $modelManifestPath"
}
foreach ($model in @($catalog.models)) {
    if (([string]$model.model_id).Trim() -ieq "qwen3_5_2b_q8_0") {
        throw "Local LLM asset manifest contains a retired bundled model"
    }
}
$qwenMatches = @($catalog.models | Where-Object { [string]$_.model_id -ieq "qwen3_5_0_8b_q8_0" })
if ($qwenMatches.Count -ne 1) {
    throw "Local LLM asset manifest must contain exactly one approved bundled Qwen model"
}
$qwen = $qwenMatches[0]
$qwenDirectory = "qwen3.5-0.8b-q8_0"
if (
    $qwen.model_id -cne "qwen3_5_0_8b_q8_0" -or
    $qwen.directory -cne "models/$qwenDirectory" -or
    $qwen.file.path -cne "Qwen3.5-0.8B-Q8_0.gguf" -or
    -not ($qwen.file.size -is [int] -or $qwen.file.size -is [long]) -or
    [long]$qwen.file.size -le 0 -or
    $qwen.file.sha256 -isnot [string] -or
    $qwen.file.sha256 -cnotmatch '^[0-9a-f]{64}$'
) {
    throw "Local LLM asset manifest has noncanonical bundled Qwen metadata"
}
$qwenRelative = "$qwenDirectory/$($qwen.file.path)"

$sourceModelsRoot = Get-ExactDirectory $source "models"
$sourceOcrRoot = Get-ExactDirectory $sourceModelsRoot "ocr"
$selectedSourceRoots = @(
    (Get-ExactDirectory $sourceOcrRoot "pp-ocrv5")
    (Get-ExactDirectory $sourceModelsRoot $qwenDirectory)
)
$assets = [ordered]@{
    pp_ocr_detector_params = "ocr/pp-ocrv5/det/inference.pdiparams"
    pp_ocr_detector_graph = "ocr/pp-ocrv5/det/inference.json"
    pp_ocr_recognizer_params = "ocr/pp-ocrv5/rec/inference.pdiparams"
    pp_ocr_recognizer_graph = "ocr/pp-ocrv5/rec/inference.json"
}
if ($Profile -ne "internal") {
    $selectedSourceRoots += Get-ExactDirectory $sourceOcrRoot "deepseek-ocr"
    $assets["deepseek_ocr_index"] = "ocr/deepseek-ocr/model.safetensors.index.json"
    $assets["deepseek_ocr_weights"] = "ocr/deepseek-ocr/model-00001-of-000001.safetensors"
    $assets["deepseek_ocr_config"] = "ocr/deepseek-ocr/config.json"
}
$assets[[string]$qwen.model_id] = $qwenRelative
$sourceFiles = @(Get-ModelSourceFiles -Root $sourceModelsRoot -SelectedRoots $selectedSourceRoots)
$sourceFilesByRelative = [System.Collections.Generic.Dictionary[string, System.IO.FileInfo]]::new(
    [System.StringComparer]::Ordinal
)
$windowsSourcePaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
$sourceRelativePaths = [System.Collections.Generic.List[string]]::new()
foreach ($file in $sourceFiles) {
    $relative = [System.IO.Path]::GetRelativePath($sourceModelsRoot, $file.FullName).Replace("\", "/")
    if (-not $windowsSourcePaths.Add($relative)) {
        throw "Windows model asset source contains case-colliding files: $relative"
    }
    $sourceFilesByRelative.Add($relative, $file)
    $sourceRelativePaths.Add($relative)
}
$present = @()
$missing = @()
foreach ($entry in $assets.GetEnumerator()) {
    if ($sourceFilesByRelative.ContainsKey([string]$entry.Value)) {
        $present += [string]$entry.Key
    } else {
        $missing += [string]$entry.Key
    }
}
if ($missing.Count -gt 0) {
    throw "Windows model asset source is incomplete: $($missing -join ', ')"
}

$sourceRelativePaths.Sort([System.StringComparer]::Ordinal)
$totalBytes = [long]0
$sourceTreeHash = [System.Security.Cryptography.SHA256]::Create()
try {
    foreach ($relative in $sourceRelativePaths) {
        $file = $sourceFilesByRelative[$relative]
        [void](Get-PlainAbsolutePath $file.FullName)
        $file.Refresh()
        if ($relative -ceq $qwenRelative -and $file.Length -ne [long]$qwen.file.size) {
            throw "Bundled Qwen content integrity does not match its asset manifest"
        }
        $fileHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($relative -ceq $qwenRelative -and $fileHash -cne $qwen.file.sha256) {
            throw "Bundled Qwen content integrity does not match its asset manifest"
        }
        $totalBytes += $file.Length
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
    source_kind = "embedded"
    present = $present
    missing = $missing
    file_count = $sourceFilesByRelative.Count
    total_bytes = [long]$totalBytes
    tree_sha256 = $sourceTreeDigest
}
if ($DryRun) {
    $manifest | ConvertTo-Json -Depth 4
    return
}

# Recheck containment and all existing descendants immediately before deletion.
# A linked destination is rejected, never unlinked as a special case.
Assert-CandidateDestination
if (Test-Path -LiteralPath $candidateModels) {
    Get-PlainTreeEntries $candidateModels | Out-Null
    Remove-Item -LiteralPath $candidateModels -Recurse -Force
}
New-Item -ItemType Directory -Path $candidateModels -Force | Out-Null
Assert-CandidateDestination
$destinationModelsRoot = Get-PlainAbsolutePath (Join-Path $candidateModels "models")
New-Item -ItemType Directory -Path $destinationModelsRoot -Force | Out-Null
foreach ($relative in $sourceRelativePaths) {
    Assert-CandidateDestination
    $file = $sourceFilesByRelative[$relative]
    [void](Get-PlainAbsolutePath $file.FullName)
    $destination = Get-PlainAbsolutePath (Join-Path $destinationModelsRoot $relative)
    if (
        $destination.Equals($destinationModelsRoot, $pathComparison) -or
        -not (Test-PathWithin $destination $destinationModelsRoot)
    ) {
        throw "Windows model asset destination escapes its model root: $destination"
    }
    New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
    [void](Get-PlainAbsolutePath $destination)
    Copy-Item -LiteralPath $file.FullName -Destination $destination -Force
}
Assert-CandidateDestination
Get-PlainTreeEntries $candidateModels | Out-Null
$json = ($manifest | ConvertTo-Json -Depth 4) + [Environment]::NewLine
[System.IO.File]::WriteAllText($manifestPath, $json, [System.Text.UTF8Encoding]::new($false))
Write-Output "Windows $Profile model assets: embedded; present=$($present.Count); missing=$($missing.Count)"
