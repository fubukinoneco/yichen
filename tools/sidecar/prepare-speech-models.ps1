#requires -Version 7.0

param(
    [switch]$VerifyOnly,
    [int]$RetryCount = 5,
    [string]$HuggingFaceEndpoint = "https://huggingface.co"
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$manifestPath = Join-Path $projectRoot "core\llm_core\local_deploy\speech_models.json"
$modelRoot = Join-Path $projectRoot "core\llm_core\local_deploy\models"
$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$endpoint = $HuggingFaceEndpoint.TrimEnd("/")
if ($endpoint -notmatch '^https://[^/]+$') {
    throw "HuggingFaceEndpoint must be an explicit HTTPS origin."
}

function Test-ModelFile {
    param([string]$Path, [long]$Size, [string]$Sha256)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    if ((Get-Item -LiteralPath $Path).Length -ne $Size) { return $false }
    $actual = Get-Sha256Hex -LiteralPath $Path
    return $actual -eq $Sha256.ToLowerInvariant()
}

function Receive-ModelFile {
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
        --connect-timeout 15 --speed-time 30 --speed-limit 1024 --continue-at - `
        --output $partial $Url
    if ($LASTEXITCODE -ne 0) {
        throw "speech model download failed: $Url"
    }
    if (-not (Test-ModelFile -Path $partial -Size $Size -Sha256 $Sha256)) {
        throw "speech model checksum failed: $partial"
    }
    Move-Item -LiteralPath $partial -Destination $Target -Force
}

$failures = @()
$deployRoot = Split-Path -Parent $manifestPath
$notice = $manifest.third_party_notice
if (
    $null -eq $notice -or
    [string]::IsNullOrWhiteSpace([string]$notice.path) -or
    [long]$notice.size -lt 1 -or
    [string]$notice.sha256 -notmatch '^[0-9a-fA-F]{64}$'
) {
    throw "speech model third-party notice metadata is invalid"
}
$noticeTarget = [System.IO.Path]::GetFullPath((Join-Path $deployRoot ([string]$notice.path)))
$deployPrefix = [System.IO.Path]::GetFullPath($deployRoot).TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
if (-not $noticeTarget.StartsWith($deployPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "speech model third-party notice escaped the deployment root"
}
if (-not (Test-ModelFile -Path $noticeTarget -Size ([long]$notice.size) -Sha256 ([string]$notice.sha256))) {
    $failures += $noticeTarget
} else {
    Write-Host "verified third-party notice"
}

foreach ($model in $manifest.models) {
    $directory = Join-Path $modelRoot $model.directory
    foreach ($file in $model.files) {
        $target = Join-Path $directory $file.path
        if (-not (Test-ModelFile -Path $target -Size $file.size -Sha256 $file.sha256)) {
            if ($VerifyOnly) {
                $failures += $target
                continue
            }
            $url = [string]$file.url
            if ($endpoint -ne "https://huggingface.co" -and $url.StartsWith("https://huggingface.co/")) {
                $url = $endpoint + $url.Substring("https://huggingface.co".Length)
            }
            Receive-ModelFile -Url $url -Target $target -Size $file.size -Sha256 $file.sha256
        }
        Write-Host "verified $($model.model_id)/$($file.path)"
    }
}

if ($failures.Count -gt 0) {
    $joined = $failures -join [Environment]::NewLine
    throw "required speech model files are missing or invalid:$([Environment]::NewLine)$joined"
}

Write-Host "speech models are ready: $modelRoot"
