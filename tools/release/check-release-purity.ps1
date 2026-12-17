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

function Assert-ReleaseBundledModelPath {
    param([string]$RelativePath, [bool]$IsDirectory)

    $relative = $RelativePath.Replace("\", "/")
    $approvedDirectory = "runtime/model-assets/models/qwen3.5-0.8b-q8_0"
    $approvedFile = "$approvedDirectory/Qwen3.5-0.8B-Q8_0.gguf"
    $hasApprovedName = $false
    foreach ($segment in $relative -split '/') {
        $normalized = $segment.TrimEnd([char[]]'. ').ToLowerInvariant()
        if ($normalized -in @("qwen3.5-2b-q8_0", "qwen3.5-2b-q8_0.gguf")) {
            throw "Release contains a retired bundled model: $RelativePath"
        }
        if ($normalized -in @("qwen3.5-0.8b-q8_0", "qwen3.5-0.8b-q8_0.gguf")) {
            $hasApprovedName = $true
        }
    }
    if ($hasApprovedName -and -not (
        ($relative -ceq $approvedDirectory -and $IsDirectory) -or
        ($relative -ceq $approvedFile -and -not $IsDirectory)
    )) {
        throw "Release contains an unapproved bundled model path: $RelativePath"
    }
}

function Assert-ReleaseChannelModelIds {
    param(
        [object]$Channel,
        [string]$Location,
        [System.Collections.Generic.List[string]]$SeenApprovedChannels
    )

    $modelsProperty = $Channel.PSObject.Properties["models"]
    if ($null -eq $modelsProperty) { return }
    foreach ($model in @($modelsProperty.Value)) {
        if ($null -eq $model) { continue }
        $idProperty = $model.PSObject.Properties["model_id"]
        if ($null -eq $idProperty) { continue }
        $modelId = [string]$idProperty.Value
        $normalized = $modelId.Trim().ToLowerInvariant()
        if ($normalized -in @("qwen3_5_2b_q8_0", "qwen3.5-2b-q8_0", "qwen3.5-2b-q8_0.gguf")) {
            throw "Release contains a retired bundled model channel: $($Channel.channel_id)"
        }
        if ($normalized -in @("qwen3_5_0_8b_q8_0", "qwen3.5-0.8b-q8_0", "qwen3.5-0.8b-q8_0.gguf")) {
            if ($modelId -cne "qwen3_5_0_8b_q8_0") {
                throw "Release contains noncanonical bundled model metadata: $($Channel.channel_id)"
            }
            if ($SeenApprovedChannels.Count -ne 0) {
                throw "Release contains duplicate bundled model channels: $($SeenApprovedChannels[0]), $Location/$($Channel.channel_id)"
            }
            $SeenApprovedChannels.Add("$Location/$($Channel.channel_id)")
        }
    }
}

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

$approvedModelRelative = "runtime/model-assets/models/qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf"
$approvedModelFound = $false
foreach ($entry in $contents) {
    $relative = $entry.FullName.Substring($candidateRoot.Length + 1).Replace("\", "/")
    Assert-ReleaseBundledModelPath -RelativePath $relative -IsDirectory ([bool]$entry.PSIsContainer)
    if (-not $entry.PSIsContainer -and $relative -ceq $approvedModelRelative) {
        $approvedModelFound = $true
    }
}
if (-not $approvedModelFound) {
    throw "Release is missing the canonical bundled Qwen model: $approvedModelRelative"
}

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
        $normalized = $segment.TrimEnd([char[]]'. ')
        if (
            $normalized -in @("runtime_state", "resource-data", ".secrets", ".minisign", ".ssh", ".gnupg") -or
            $normalized -match '\.(key|pfx|p12|jks|keystore|yid)$' -or
            (
                $normalized.Equals("data", [System.StringComparison]::OrdinalIgnoreCase) -and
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

$workbenchConfig = "runtime\llm-workbench-sidecar\_internal\core\yichen_llm_workbench\config"
foreach ($relativePath in @(
    "$workbenchConfig\channels.json",
    "$workbenchConfig\search.json",
    "$workbenchConfig\templates\deepseek.json",
    "$workbenchConfig\templates\glm.json",
    "$workbenchConfig\templates\ollama.json",
    "$workbenchConfig\templates\openai.json",
    "$workbenchConfig\templates\qwen.json",
    "$workbenchConfig\templates\volcengine.json",
    "runtime\beichen-sidecar\_internal\core\browser_security\financial_policy_cases.json",
    "runtime\llm-workbench-sidecar\_internal\core\browser_security\financial_policy_cases.json"
)) {
    if (Test-Path -LiteralPath (Join-Path $candidateRoot $relativePath)) {
        throw "Release contains an obsolete sidecar payload: $relativePath"
    }
}

$requiredWorkbenchRuntime = @(
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\llm-workbench-sidecar.exe"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\base_library.zip"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\python313.dll"),
    (Join-Path $candidateRoot "$workbenchConfig\runtime.json"),
    (Join-Path $candidateRoot "$workbenchConfig\settings.json"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\tool_packages\browser.service\manifest.json"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\tool_packages\beichen.target\manifest.json"),
    (Join-Path $candidateRoot "runtime\llm-workbench-sidecar\_internal\tool_packages\resource_index.structure\manifest.json")
)
foreach ($runtimePath in $requiredWorkbenchRuntime) {
    if (-not (Test-Path -LiteralPath $runtimePath -PathType Leaf)) {
        throw "LLM workbench compatibility runtime is unavailable: $runtimePath"
    }
}
foreach ($sidecar in @("beichen-sidecar", "llm-workbench-sidecar")) {
    foreach ($fileName in @("financial_policy.json", "financial_guard.js")) {
        $relativePath = "runtime\$sidecar\_internal\core\browser_security\$fileName"
        if (-not (Test-Path -LiteralPath (Join-Path $candidateRoot $relativePath) -PathType Leaf)) {
            throw "Release browser security policy resource is unavailable: $relativePath"
        }
    }
}

$channelsPath = Join-Path $candidateRoot "runtime\beichen-sidecar\_internal\core\llm_core\config\channels.json"
if (-not (Test-Path -LiteralPath $channelsPath -PathType Leaf)) {
    throw "Packaged 星核熔炉 channel configuration is unavailable"
}
$channels = Get-Content -LiteralPath $channelsPath -Raw -Encoding UTF8 | ConvertFrom-Json
$approvedModelChannels = [System.Collections.Generic.List[string]]::new()
foreach ($channel in $channels.channels) {
    Assert-ReleaseChannelModelIds -Channel $channel -Location "beichen" -SeenApprovedChannels $approvedModelChannels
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
$textExtensions = @(".cfg", ".conf", ".ini", ".json", ".md", ".ps1", ".py", ".txt", ".toml", ".yaml", ".yml", ".pem")
$secretPatterns = @(
    '-----BEGIN (?:RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----',
    '(?i)\bsk-[A-Za-z0-9_-]{16,}\b',
    '(?i)\bgh[pousr]_[A-Za-z0-9]{20,}\b',
    '(?i)\bxox[baprs]-[A-Za-z0-9-]{10,}\b',
    '(?i)[A-Z]:\\Users\\[^\\\r\n]+',
    '(?i)\b[A-Z]:\\yichen(?:\\|$)'
)
foreach ($file in $contents | Where-Object { -not $_.PSIsContainer }) {
    if ($file.Extension -eq ".pem" -and $file.Length -gt 8MB) {
        throw "Release certificate bundle exceeds the inspection limit: $($file.FullName.Substring($candidateRoot.Length + 1))"
    }
    if ($file.Length -gt 8MB -or $textExtensions -notcontains $file.Extension.ToLowerInvariant()) {
        continue
    }
    if ($file.Extension -ne ".pem" -and (
        ($VerifiedOcrRuntime -and $file.FullName.StartsWith($verifiedPythonRuntimePrefix, [System.StringComparison]::OrdinalIgnoreCase)) -or
        ($null -ne $nativeCpuDependencies -and $nativeCpuDependencies.Files.Contains($file.FullName))
    )) {
        continue
    }
    try {
        $content = [System.IO.File]::ReadAllText($file.FullName)
    } catch {
        throw "Release text could not be checked: $($file.FullName.Substring($candidateRoot.Length + 1))"
    }
    foreach ($pattern in $secretPatterns) {
        if ($content -match $pattern) {
            $relative = $file.FullName.Substring($candidateRoot.Length + 1)
            throw "Release text contains secret-like or machine-local content: $relative"
        }
    }
}

Write-Output "Release purity verification passed: $candidateRoot"
