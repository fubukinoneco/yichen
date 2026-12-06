#requires -Version 7.0

param(
    [switch]$VerifyOnly,
    [int]$RetryCount = 5,
    [string]$ModelScopeEndpoint = "https://www.modelscope.cn",
    [string]$GitHubMirrorPrefix = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$deployRoot = Join-Path $projectRoot "core\yichen_llm_workbench\local_deploy"
$manifestPath = Join-Path $deployRoot "local_llm_assets.json"
$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$modelScopeOrigin = $ModelScopeEndpoint.TrimEnd("/")
if ($modelScopeOrigin -notmatch '^https://[^/]+$') {
    throw "ModelScopeEndpoint must be an explicit HTTPS origin."
}
if ($GitHubMirrorPrefix -and $GitHubMirrorPrefix -notmatch '^https://.+/$') {
    throw "GitHubMirrorPrefix must be an explicit HTTPS prefix ending in a slash."
}

function Test-AssetFile {
    param([string]$Path, [long]$Size, [string]$Sha256)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    if ((Get-Item -LiteralPath $Path).Length -ne $Size) { return $false }
    $actual = Get-Sha256Hex -LiteralPath $Path
    return $actual -eq $Sha256.ToLowerInvariant()
}

function Receive-AssetFile {
    param([string]$Url, [string]$Target, [long]$Size, [string]$Sha256)
    $directory = Split-Path -Parent $Target
    New-Item -ItemType Directory -Force -Path $directory | Out-Null
    $partial = "$Target.partial"
    $systemCurl = Join-Path $env:SystemRoot "System32\curl.exe"
    $curlPath = if (Test-Path -LiteralPath $systemCurl -PathType Leaf) {
        $systemCurl
    } else {
        (Get-Command curl.exe -ErrorAction Stop).Source
    }
    & $curlPath -L --fail --retry $RetryCount --retry-all-errors `
        --connect-timeout 20 --speed-time 60 --speed-limit 4096 `
        --continue-at - --output $partial $Url
    if ($LASTEXITCODE -ne 0) {
        throw "local LLM asset download failed: $Url"
    }
    if (-not (Test-AssetFile -Path $partial -Size $Size -Sha256 $Sha256)) {
        throw "local LLM asset checksum failed: $partial"
    }
    Move-Item -LiteralPath $partial -Destination $Target -Force
}

function Resolve-DeployPath {
    param([string]$RelativePath)
    $path = [System.IO.Path]::GetFullPath((Join-Path $deployRoot $RelativePath))
    $prefix = [System.IO.Path]::GetFullPath($deployRoot).TrimEnd("\") + "\"
    if (-not $path.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "local LLM asset path escaped deployment root: $RelativePath"
    }
    return $path
}

$failures = [System.Collections.Generic.List[string]]::new()
foreach ($notice in $manifest.notices) {
    $target = Resolve-DeployPath ([string]$notice.path)
    if (-not (Test-AssetFile -Path $target -Size ([long]$notice.size) -Sha256 ([string]$notice.sha256))) {
        $failures.Add($target)
    }
}

$runtimeRoot = Resolve-DeployPath ([string]$manifest.runtime.directory)
$runtimeReady = $true
foreach ($file in $manifest.runtime.files) {
    $target = Join-Path $runtimeRoot ([string]$file.path)
    if (-not (Test-AssetFile -Path $target -Size ([long]$file.size) -Sha256 ([string]$file.sha256))) {
        $runtimeReady = $false
        if ($VerifyOnly) { $failures.Add($target) }
    }
}

if (-not $VerifyOnly -and -not $runtimeReady) {
    $workRoot = Join-Path $projectRoot ".tmp\local-llm-assets"
    $archive = Join-Path $workRoot ([string]$manifest.runtime.archive.name)
    $extractRoot = Join-Path $workRoot ("extract-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $workRoot | Out-Null
    $archiveUrl = [string]$manifest.runtime.archive.url
    if ($GitHubMirrorPrefix) {
        $archiveUrl = $GitHubMirrorPrefix + $archiveUrl
    }
    try {
        if (-not (Test-AssetFile -Path $archive -Size ([long]$manifest.runtime.archive.size) -Sha256 ([string]$manifest.runtime.archive.sha256))) {
            Receive-AssetFile -Url $archiveUrl -Target $archive `
                -Size ([long]$manifest.runtime.archive.size) `
                -Sha256 ([string]$manifest.runtime.archive.sha256)
        }
        Expand-Archive -LiteralPath $archive -DestinationPath $extractRoot -Force
        New-Item -ItemType Directory -Force -Path $runtimeRoot | Out-Null
        foreach ($file in $manifest.runtime.files) {
            $source = Join-Path $extractRoot ([string]$file.path)
            if (-not (Test-AssetFile -Path $source -Size ([long]$file.size) -Sha256 ([string]$file.sha256))) {
                throw "extracted llama.cpp file is missing or invalid: $($file.path)"
            }
            Copy-Item -LiteralPath $source -Destination (Join-Path $runtimeRoot ([string]$file.path)) -Force
        }
    } finally {
        if (Test-Path -LiteralPath $extractRoot) {
            $safeRoot = [System.IO.Path]::GetFullPath($workRoot).TrimEnd("\") + "\"
            $resolved = [System.IO.Path]::GetFullPath($extractRoot)
            if (-not $resolved.StartsWith($safeRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
                throw "refusing to remove extraction directory outside .tmp"
            }
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
}

foreach ($model in $manifest.models) {
    $directory = Resolve-DeployPath ([string]$model.directory)
    $target = Join-Path $directory ([string]$model.file.path)
    if (-not (Test-AssetFile -Path $target -Size ([long]$model.file.size) -Sha256 ([string]$model.file.sha256))) {
        if ($VerifyOnly) {
            $failures.Add($target)
            continue
        }
        $url = [string]$model.file.url
        if ($modelScopeOrigin -ne "https://www.modelscope.cn" -and $url.StartsWith("https://www.modelscope.cn/")) {
            $url = $modelScopeOrigin + $url.Substring("https://www.modelscope.cn".Length)
        }
        Receive-AssetFile -Url $url -Target $target `
            -Size ([long]$model.file.size) -Sha256 ([string]$model.file.sha256)
    }
    Write-Host "verified $($model.model_id)/$($model.file.path)"
}

if ($failures.Count -gt 0) {
    $joined = $failures -join [Environment]::NewLine
    throw "required local LLM assets are missing or invalid:$([Environment]::NewLine)$joined"
}

Write-Output "local LLM assets are ready: $deployRoot"
