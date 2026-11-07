[CmdletBinding()]
param(
    [string]$CandidateRoot = "dist\yichen-v0.1.0-windows-x64",
    [switch]$VerifiedOcrRuntime
)

if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "PowerShell 7 or newer is required. Re-run this release entry with pwsh."
}

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot '..\powershell\native-cpu-dependency-policy.ps1')

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if ([System.IO.Path]::IsPathRooted($CandidateRoot)) {
    $candidateRoot = [System.IO.Path]::GetFullPath($CandidateRoot)
} else {
    $candidateRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot $CandidateRoot))
}
if (-not (Test-Path -LiteralPath $candidateRoot -PathType Container)) {
    throw "Release candidate is unavailable: $candidateRoot"
}
Assert-NativeCpuPlainPath $candidateRoot

$manifestPath = Join-Path $candidateRoot "yichen-release-manifest.json"
if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    throw "Release manifest is unavailable"
}
Assert-NativeCpuPlainPath $manifestPath -File
$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$productName = ([string][char]0x6613) + ([string][char]0x8fb0)
if ($manifest.product -ne $productName -or $manifest.version -notmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$') {
    throw "Release identity must be 易辰 with a valid product version"
}

foreach ($relativePath in @(
    "data",
    "resource-data",
    "logs",
    "runtime_state",
    "runtime_traces",
    "var",
    ".tmp",
    ".git"
)) {
    if (Test-Path -LiteralPath (Join-Path $candidateRoot $relativePath)) {
        throw "Release contains a forbidden runtime or source path: $relativePath"
    }
}

$verifiedPythonRuntime = [System.IO.Path]::GetFullPath(
    (Join-Path $candidateRoot "runtime\ocr-runtime\python-runtime")
)
$verifiedPythonRuntimePrefix = $verifiedPythonRuntime.TrimEnd(
    [System.IO.Path]::DirectorySeparatorChar
) + [System.IO.Path]::DirectorySeparatorChar
if ($VerifiedOcrRuntime -and -not (Test-Path -LiteralPath $verifiedPythonRuntime -PathType Container)) {
    throw "Verified OCR Python runtime is unavailable for purity validation"
}
$contents = @(Get-ChildItem -LiteralPath $candidateRoot -Recurse -Force -ErrorAction Stop)
$reparse = @($contents | Where-Object { ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 } | Select-Object -First 1)
if ($reparse.Count -ne 0) { throw "Release contains a reparse point: $($reparse[0].FullName)" }
$nativeCpuDependencies = Get-ApprovedNativeCpuDependencyInventory -CandidateRoot $candidateRoot -Entries $contents

$forbiddenPersistentPath = @($contents | Where-Object {
    $relative = $_.FullName.Substring($candidateRoot.Length + 1)
    $isVerifiedOcrDependency = $VerifiedOcrRuntime -and (
        $_.FullName.Equals($verifiedPythonRuntime, [System.StringComparison]::OrdinalIgnoreCase) -or
        $_.FullName.StartsWith($verifiedPythonRuntimePrefix, [System.StringComparison]::OrdinalIgnoreCase)
    )
    $isVerifiedCpuDependency = $null -ne $nativeCpuDependencies -and (
        $nativeCpuDependencies.Files.Contains($_.FullName) -or $nativeCpuDependencies.Directories.Contains($_.FullName)
    )
    foreach ($segment in @($relative -split '[\\/]')) {
        if ($segment.TrimEnd([char[]]'. ') -in @("qwen3.5-0.8b-q8_0", "qwen3.5-2b-q8_0")) {
            throw "Release contains a retired bundled model: $relative"
        }
        if (
            $segment.Equals("runtime_state", [System.StringComparison]::OrdinalIgnoreCase) -or
            $segment.TrimEnd([char[]]'. ').Equals("resource-data", [System.StringComparison]::OrdinalIgnoreCase) -or
            (
                $segment.Equals("data", [System.StringComparison]::OrdinalIgnoreCase) -and
                -not ($isVerifiedOcrDependency -or $isVerifiedCpuDependency)
            )
        ) {
            return $true
        }
    }
    return $false
} | Select-Object -First 1)
if ($forbiddenPersistentPath.Count -gt 0) {
    $relative = $forbiddenPersistentPath[0].FullName.Substring($candidateRoot.Length + 1)
    throw "Release contains a forbidden persistent path: $relative"
}

$forbiddenRuntimeArtifacts = $contents | Where-Object {
    if ($_.PSIsContainer) { return $false }
    $_.Name -match '(?i)^(postmaster\.pid|pg_internal\.init)$' -or
    ($_.Extension -match '(?i)^\.(db|sqlite|sqlite3|log|pid)$' -and
        -not ($null -ne $nativeCpuDependencies -and $nativeCpuDependencies.Files.Contains($_.FullName)))
}
if ($forbiddenRuntimeArtifacts) {
    $relative = $forbiddenRuntimeArtifacts[0].FullName.Substring($candidateRoot.Length + 1)
    throw "Release contains generated runtime state: $relative"
}

$toolPackageRoot = Join-Path $candidateRoot "tool_packages"
& (Join-Path $PSScriptRoot "assert-resource-tool-package-compatibility.ps1") `
    -ToolPackageRoot $toolPackageRoot
$requiredWorkbenchRuntime = @(
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\llm-workbench-sidecar.exe"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\base_library.zip"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\python313.dll"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\tool_packages\browser.service\manifest.json"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\tool_packages\beichen.target\manifest.json"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\tool_packages\resource_index.structure\manifest.json")
)
foreach ($runtimePath in $requiredWorkbenchRuntime) {
    if (-not (Test-Path -LiteralPath $runtimePath -PathType Leaf)) {
        throw "LLM workbench compatibility runtime is unavailable: $runtimePath"
    }
}

$channelsPath = Join-Path $candidateRoot "runtime\beichen-sidecar\_internal\core\llm_core\config\channels.json"
if (-not (Test-Path -LiteralPath $channelsPath -PathType Leaf)) {
    throw "Packaged 星核熔炉 channel configuration is unavailable"
}
$channels = Get-Content -LiteralPath $channelsPath -Raw -Encoding UTF8 | ConvertFrom-Json
foreach ($channel in $channels.channels) {
    $apiKeyProperty = $channel.PSObject.Properties["api_key"]
    if ($null -ne $apiKeyProperty -and -not [string]::IsNullOrEmpty([string]$apiKeyProperty.Value)) {
        throw "Packaged channel contains an API key: $($channel.channel_id)"
    }
    if (
        $channel.channel_id -notin @("local_placeholder", "local_stt", "local_tts") -and
        [bool]$channel.enabled
    ) {
        throw "Remote channel must be disabled in the clean release: $($channel.channel_id)"
    }
}

$beichenWorkbenchPath = Join-Path $candidateRoot "runtime\beichen-sidecar\_internal\core\yichen_llm_workbench"
if (Test-Path -LiteralPath $beichenWorkbenchPath) {
    throw "Beichen runtime must not contain the YiChen LLM workbench package"
}
$workbenchInternal = Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal"
foreach ($forbiddenPackage in @("core\beichen_hub", "core\llm_core", "sherpa_onnx")) {
    if (Test-Path -LiteralPath (Join-Path $workbenchInternal $forbiddenPackage)) {
        throw "LLM workbench runtime contains a forbidden package: $forbiddenPackage"
    }
}
$workbenchChannelsPath = Join-Path $workbenchInternal "core\yichen_llm_workbench\config\channels.json"
if (-not (Test-Path -LiteralPath $workbenchChannelsPath -PathType Leaf)) {
    throw "Packaged LLM workbench channel configuration is unavailable"
}
$workbenchChannels = Get-Content -LiteralPath $workbenchChannelsPath -Raw -Encoding UTF8 | ConvertFrom-Json
foreach ($channel in $workbenchChannels.channels) {
    if ($channel.channel_id -in @("local_placeholder", "local_speech", "local_qwen")) {
        throw "LLM workbench package contains a Star Forge local channel: $($channel.channel_id)"
    }
    if ([bool]$channel.system_managed) {
        $modelIds = @($channel.models | ForEach-Object { [string]$_.model_id })
        if (
            $modelIds -contains "qwen3_5_0_8b_q8_0" -or
            $modelIds -contains "qwen3_5_2b_q8_0"
        ) {
            throw "LLM workbench package contains a retired bundled model channel: $($channel.channel_id)"
        }
    }
    if (-not [string]::IsNullOrEmpty([string]$channel.api_key) -or [bool]$channel.enabled) {
        throw "LLM workbench packaged channel is not a clean disabled template: $($channel.channel_id)"
    }
}

$textExtensions = @(".cfg", ".conf", ".ini", ".json", ".md", ".ps1", ".py", ".txt", ".toml", ".yaml", ".yml")
$secretPatterns = @(
    '-----BEGIN (?:RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----',
    '(?i)\bsk-[A-Za-z0-9_-]{16,}\b',
    '(?i)\bgh[pousr]_[A-Za-z0-9]{20,}\b',
    '(?i)\bxox[baprs]-[A-Za-z0-9-]{10,}\b',
    '(?i)[A-Z]:\\Users\\[^\\\r\n]+',
    '(?i)I:\\yichen'
)
foreach ($file in $contents | Where-Object { -not $_.PSIsContainer }) {
    if ($file.Length -gt 8MB -or $textExtensions -notcontains $file.Extension.ToLowerInvariant()) {
        continue
    }
    if (
        ($VerifiedOcrRuntime -and $file.FullName.StartsWith($verifiedPythonRuntimePrefix, [System.StringComparison]::OrdinalIgnoreCase)) -or
        ($null -ne $nativeCpuDependencies -and $nativeCpuDependencies.Files.Contains($file.FullName))
    ) {
        continue
    }
    try {
        $content = [System.IO.File]::ReadAllText($file.FullName)
    } catch {
        continue
    }
    foreach ($pattern in $secretPatterns) {
        if ($content -match $pattern) {
            $relative = $file.FullName.Substring($candidateRoot.Length + 1)
            throw "Release text contains secret-like or machine-local content: $relative"
        }
    }
}

Write-Output "Release purity verification passed: $candidateRoot"
