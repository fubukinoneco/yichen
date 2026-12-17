[CmdletBinding()]
param(
    [switch]$OmitCommandJava,
    [string]$CandidateRoot = "build\yichen-v0.1.0-windows-x64",
    [switch]$TemporaryAuthBypassCapable,
    [switch]$IncludeModelAssets,
    [ValidateSet("test", "official", "internal")]
    [string]$PackageProfile = "test",
    [string]$ReleaseVersion,
    [string]$ProgramArchiveRoot,
    [ValidateSet('1', '2')][string]$DependencyCatalogSchemaVersion = $(if ($PackageProfile -eq 'internal') { '2' } else { '1' })
)

if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "PowerShell 7 or newer is required. Re-run this release entry with pwsh."
}

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
if ($PackageProfile -ne "test" -and $TemporaryAuthBypassCapable) {
    throw "Official Windows candidate verification forbids temporary authentication capability."
}
if ($PackageProfile -eq 'official') {
    throw 'The legacy official profile is not the sealed v2 recipe. For 0.2.1 use -PackageProfile internal.'
}
if ($DependencyCatalogSchemaVersion -eq '2' -and $TemporaryAuthBypassCapable) {
    throw 'Dependency catalog v2 requires a sealed normal-auth candidate.'
}

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
. (Join-Path $PSScriptRoot 'windows-release-policy.ps1')
if ([string]::IsNullOrWhiteSpace($ReleaseVersion)) {
    $ReleaseVersion = (Get-Content -LiteralPath (Join-Path $projectRoot 'package.json') -Raw | ConvertFrom-Json).version
}
$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot "assert-frontend-dev-server-stopped.ps1")
$preflightExitCode = $global:LASTEXITCODE
if ($preflightExitCode -ne 0) {
    throw "Frontend release isolation preflight failed with exit code $preflightExitCode"
}

if ([System.IO.Path]::IsPathRooted($CandidateRoot)) {
    $candidateRoot = [System.IO.Path]::GetFullPath($CandidateRoot)
} else {
    $candidateRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot $CandidateRoot))
}
if (-not (Test-Path -LiteralPath $candidateRoot -PathType Container)) {
    throw "Windows test candidate is unavailable: $candidateRoot"
}

$webview2SelectionPath = Join-Path $candidateRoot 'runtime/webview2-selection.json'
$webview2SelectionSource = Join-Path $projectRoot 'third_party/webview2/runtime-selection.json'
if (-not (Test-Path -LiteralPath $webview2SelectionPath -PathType Leaf) -or
    (Get-Item -LiteralPath $webview2SelectionPath).Length -gt 64KB -or
    [Convert]::ToBase64String([IO.File]::ReadAllBytes($webview2SelectionPath)) -cne
        [Convert]::ToBase64String([IO.File]::ReadAllBytes($webview2SelectionSource))) {
    throw 'The candidate shared WebView2 selection must exactly match its build source policy.'
}
$webview2Selection = Get-Content -LiteralPath $webview2SelectionPath -Raw | ConvertFrom-Json
if ($webview2Selection.schema_version -ne 1 -or $webview2Selection.platform -ne 'windows-x86_64' -or
    $webview2Selection.distribution_mode -notin @('system_registered', 'fixed_version', 'bundled_preview') -or
    [string]$webview2Selection.required_version -notmatch '^\d+\.\d+\.\d+\.\d+$') {
    throw 'The shared WebView2 runtime-selection policy is invalid.'
}
if ($PackageProfile -ne 'test' -and ($webview2Selection.distribution_mode -eq 'system_registered' -or
    $webview2Selection.acceptance -eq 'local_validation_only')) {
    throw 'A local-validation-only WebView2 selection cannot verify an official/internal runtime distribution.'
}
if ($webview2Selection.distribution_mode -eq 'bundled_preview' -and
    ($webview2Selection.required_version -cne '157.0.4341.24' -or $webview2Selection.channel -cne 'beta' -or
        $webview2Selection.acceptance -cne 'internal_testing' -or $PackageProfile -eq 'official')) {
    throw 'The selected bundled Beta preview is approved only for the exact internal-testing package, not public production distribution.'
}
$webview2Bundled = $webview2Selection.distribution_mode -in @('fixed_version', 'bundled_preview')
if ($webview2Bundled) {
    foreach ($relative in @('runtime/webview2', 'runtime/webview2-runtime-manifest.json', 'dependency-sources/webview2-windows-x86_64.json')) {
        if (-not (Test-Path -LiteralPath (Join-Path $candidateRoot $relative))) {
            throw 'The selected bundled WebView2 payload, complete inventory and source pin are required.'
        }
    }
    if ($webview2Selection.distribution_mode -eq 'fixed_version') {
        $notice = Join-Path $candidateRoot 'docs/third-party/webview2/NOTICE.txt'
        $noticeSource = Join-Path $projectRoot 'third_party/webview2/notices/NOTICE.txt'
        if (-not (Test-Path -LiteralPath $notice -PathType Leaf) -or
            (Get-Item -LiteralPath $notice).Length -gt 64KB -or
            [Convert]::ToBase64String([IO.File]::ReadAllBytes($notice)) -cne
                [Convert]::ToBase64String([IO.File]::ReadAllBytes($noticeSource))) {
            throw 'The Fixed WebView2 package notice must exactly match its reviewed source.'
        }
    }
} elseif ((Test-Path -LiteralPath (Join-Path $candidateRoot 'runtime/webview2')) -or
    (Test-Path -LiteralPath (Join-Path $candidateRoot 'runtime/webview2-runtime-manifest.json'))) {
    throw 'A system-registered WebView2 selection must not contain an unselected bundled runtime.'
}

$manifestPath = Join-Path $candidateRoot "yichen-release-manifest.json"
$candidateExecutable = Join-Path $candidateRoot "yichen.exe"
$sidecarBundle = Join-Path $candidateRoot "runtime\beichen-sidecar"
$sidecarExecutable = Join-Path $sidecarBundle "beichen-sidecar.exe"
$sidecarResourceRoot = Join-Path $sidecarBundle "_internal"
$sidecarManifest = Join-Path $candidateRoot "runtime\beichen-sidecar-manifest.json"
$workbenchBundle = Join-Path $candidateRoot "runtime\llm-workbench-sidecar"
$workbenchManifest = Join-Path $candidateRoot "runtime\llm-workbench-sidecar-manifest.json"
$ocrRuntimeRoot = Join-Path $candidateRoot "runtime\ocr-runtime"
$ocrRuntimeManifest = Join-Path $candidateRoot "runtime\ocr-runtime-manifest.json"
$postgresRuntime = Join-Path $candidateRoot "runtime\postgresql"
$toolPackageRoot = Join-Path $candidateRoot "tool_packages"
$stage1ToolManifest = Join-Path $toolPackageRoot "resource_index.stage1\manifest.json"
$stage1LegacyV4ToolManifest = Join-Path $toolPackageRoot "resource_index.stage1\versions\4\manifest.json"
$stage1LegacyV3ToolManifest = Join-Path $toolPackageRoot "resource_index.stage1\versions\3\manifest.json"
$stage1LegacyV2ToolManifest = Join-Path $toolPackageRoot "resource_index.stage1\versions\2\manifest.json"
$stage1LegacyV1ToolManifest = Join-Path $toolPackageRoot "resource_index.stage1\versions\1\manifest.json"
$stage2ToolManifest = Join-Path $toolPackageRoot "resource_index.stage2\manifest.json"
$stage2LegacyV5ToolManifest = Join-Path $toolPackageRoot "resource_index.stage2\versions\5\manifest.json"
$stage3ToolManifest = Join-Path $toolPackageRoot "resource_index.stage3\manifest.json"
$stage3LegacyV2ToolManifest = Join-Path $toolPackageRoot "resource_index.stage3\versions\2\manifest.json"
$stage3LegacyV1ToolManifest = Join-Path $toolPackageRoot "resource_index.stage3\versions\1\manifest.json"
$localTestMarker = Join-Path $candidateRoot "LOCAL-TEST.txt"
$modelAssetManifest = Join-Path $candidateRoot "yichen-model-assets-manifest.json"
$modelAssetRoot = Join-Path $candidateRoot "runtime\model-assets"
foreach ($requiredPath in @(
    $manifestPath,
    $candidateExecutable,
    (Join-Path $candidateRoot "runtime\file-worker\yichen-file-worker.exe"),
    (Join-Path $candidateRoot "runtime\file-worker\file-worker-manifest.json"),
    (Join-Path $candidateRoot 'runtime/media/manifest.json'),
    (Join-Path $candidateRoot 'runtime/media-runtime-manifest.json'),
    (Join-Path $candidateRoot 'runtime/media/ffmpeg.exe'),
    (Join-Path $candidateRoot 'runtime/media/ffprobe.exe'),
    (Join-Path $candidateRoot 'runtime/media/yt-dlp.exe'),
    (Join-Path $candidateRoot 'runtime/media/avcodec-63.dll'),
    (Join-Path $candidateRoot 'runtime/media/avdevice-63.dll'),
    (Join-Path $candidateRoot 'runtime/media/avfilter-12.dll'),
    (Join-Path $candidateRoot 'runtime/media/avformat-63.dll'),
    (Join-Path $candidateRoot 'runtime/media/avutil-61.dll'),
    (Join-Path $candidateRoot 'runtime/media/swresample-7.dll'),
    (Join-Path $candidateRoot 'runtime/media/swscale-10.dll'),
    (Join-Path $candidateRoot 'runtime/media/notices/LICENSE.txt'),
    (Join-Path $candidateRoot 'runtime/media/notices/yt-dlp-LICENSE'),
    (Join-Path $candidateRoot 'runtime/media/notices/yt-dlp-THIRD_PARTY_LICENSES.txt'),
    $sidecarBundle,
    $sidecarExecutable,
    $sidecarResourceRoot,
    $sidecarManifest,
    $workbenchBundle,
    $workbenchManifest,
    (Join-Path $workbenchBundle "_internal\base_library.zip"),
    (Join-Path $workbenchBundle "_internal\python313.dll"),
    (Join-Path $workbenchBundle "_internal\tool_packages\browser.service\manifest.json"),
    (Join-Path $workbenchBundle "_internal\tool_packages\beichen.target\manifest.json"),
    (Join-Path $workbenchBundle "_internal\tool_packages\resource_index.structure\manifest.json"),
    $ocrRuntimeRoot,
    $ocrRuntimeManifest,
    $postgresRuntime,
    $stage1ToolManifest,
    $stage1LegacyV4ToolManifest,
    $stage1LegacyV3ToolManifest,
    $stage1LegacyV2ToolManifest,
    $stage1LegacyV1ToolManifest,
    $stage2ToolManifest,
    $stage2LegacyV5ToolManifest,
    $stage3ToolManifest,
    $stage3LegacyV2ToolManifest,
    $stage3LegacyV1ToolManifest
)) {
    if (-not (Test-Path -LiteralPath $requiredPath)) {
        throw "Windows test candidate is incomplete: $requiredPath"
    }
}

& (Join-Path $projectRoot "tools\release\assert-resource-tool-package-compatibility.ps1") `
    -ToolPackageRoot $toolPackageRoot
if ($TemporaryAuthBypassCapable -and -not (Test-Path -LiteralPath $localTestMarker -PathType Leaf)) {
    throw "Temporary-auth Windows test candidate is missing LOCAL-TEST.txt"
}
if (-not $TemporaryAuthBypassCapable -and (Test-Path -LiteralPath $localTestMarker)) {
    throw "Non-temporary-auth Windows test candidate must not contain LOCAL-TEST.txt"
}

$manifestBytes = [System.IO.File]::ReadAllBytes($manifestPath)
if (
    $manifestBytes.Length -ge 3 -and
    $manifestBytes[0] -eq 0xef -and
    $manifestBytes[1] -eq 0xbb -and
    $manifestBytes[2] -eq 0xbf
) {
    throw "Windows test candidate manifest must be UTF-8 without BOM"
}
$strictUtf8 = New-Object System.Text.UTF8Encoding($false, $true)
try {
    $manifestJson = $strictUtf8.GetString($manifestBytes)
    $manifest = $manifestJson | ConvertFrom-Json
} catch {
    throw "Windows test candidate manifest is not valid UTF-8 JSON"
}
$productName = ([string][char]0x6613) + ([string][char]0x8fb0)
$expectModelAssets = $PackageProfile -eq "official" -or $IncludeModelAssets -or $DependencyCatalogSchemaVersion -eq '2'
$modelAssetProfile = if ($DependencyCatalogSchemaVersion -eq '2') { 'internal' } else { $PackageProfile }
$expectedRuntimeDirectories = @('runtime/file-worker', 'runtime/beichen-sidecar', 'runtime/llm-workbench-sidecar',
    'runtime/ocr-runtime', 'runtime/postgresql', 'runtime/data-chart', 'runtime/media')
if ($manifest.schema_version -eq 2) { $expectedRuntimeDirectories += 'runtime/maintenance' }
if ($webview2Bundled) { $expectedRuntimeDirectories += 'runtime/webview2' }
if ($manifest.runtime_directories -ccontains 'runtime/powershell') { $expectedRuntimeDirectories += 'runtime/powershell' }
if ($PackageProfile -eq 'internal' -and $DependencyCatalogSchemaVersion -eq '2' -and
    $manifest.runtime_directories -ccontains 'runtime/windows-command-sandbox') {
    $expectedRuntimeDirectories += 'runtime/windows-command-sandbox'
    if ($manifest.runtime_directories -ccontains 'runtime/windows-command-tools') {
        $expectedRuntimeDirectories += 'runtime/windows-command-tools'
        if ($manifest.runtime_directories -ccontains 'runtime/windows-command-java') {
            $expectedRuntimeDirectories += 'runtime/windows-command-java'
        }
    }
}
$runtimeDirectories = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
foreach ($relative in @($manifest.runtime_directories)) {
    if ($relative -isnot [string] -or -not $runtimeDirectories.Add($relative)) {
        throw 'Windows test candidate runtime directories contain a duplicate or invalid path.'
    }
}
if (-not $runtimeDirectories.SetEquals([string[]]$expectedRuntimeDirectories)) {
    throw 'Windows test candidate runtime directories do not match its exact selected package layout.'
}
if (
    $manifest.schema_version -notin @(1, 2) -or
    ($DependencyCatalogSchemaVersion -eq '2' -and $manifest.schema_version -ne 2) -or
    $manifest.product -ne $productName -or
    $manifest.version -ne $ReleaseVersion -or
    $manifest.platform -ne "windows-x86_64" -or
    $manifest.executable -ne "yichen.exe" -or
    $manifest.distribution -ne $(if ($PackageProfile -in @("official", "internal")) { "portable-release" } else { "portable-test-candidate" }) -or
    $manifest.package_profile -ne $PackageProfile -or
    $manifest.model_assets -ne $(if ($expectModelAssets) { "embedded" } else { "not-staged" }) -or
    $manifest.temporary_auth_bypass_capable -ne [bool]$TemporaryAuthBypassCapable -or
    ($PackageProfile -ne "test" -and [bool]$manifest.temporary_auth_bypass_capable)
) {
    throw "Windows test candidate manifest is invalid"
}
if ($PackageProfile -eq 'internal' -and ($manifest.release_channel -ne 'internal' -or
    $manifest.release_role -notin @('baseline', 'update', 'upgrade_probe') -or
    -not (Test-Path -LiteralPath (Join-Path $candidateRoot 'release-source-inputs.json') -PathType Leaf))) {
    throw 'Internal release identity or frozen source inputs are missing.'
}
$sovitsProgramSource = Join-Path $sidecarBundle '_internal/runtime/gpt-sovits-minimal/sovits-source.json'
if ($DependencyCatalogSchemaVersion -eq '2') {
    if ($manifest.activation.startup_protocol -ne 2) {
        throw 'Dependency catalog v2 requires the short-slot startup protocol.'
    }
    $entrypoints = @('maintenance.ps1', 'update.bat')
    $legacyDependencyEntrypoints = @('check-deps.bat', 'update-deps.bat')
    if (@($manifest.program_files | Where-Object { $_.path -in $legacyDependencyEntrypoints }).Count -gt 0) {
        $entrypoints += $legacyDependencyEntrypoints
    }
    foreach ($entrypoint in $entrypoints) {
        $sealedEntrypoint = @($manifest.program_files | Where-Object { $_.path -ceq $entrypoint })
        if ($sealedEntrypoint.Count -ne 1 -or $sealedEntrypoint[0].size_bytes -le 0) {
            throw 'Dependency catalog v2 requires its complete sealed maintenance entrypoints.'
        }
    }
    $sovitsAssetManifest = Join-Path $sidecarBundle '_internal/core/llm_core/local_deploy/models/sovits-native/sovits-native-assets-manifest.json'
    if (-not (Test-Path -LiteralPath $sovitsProgramSource -PathType Leaf) -or
        -not (Test-Path -LiteralPath $sovitsAssetManifest -PathType Leaf)) {
        throw 'Dependency catalog v2 requires the native SoVITS program-only projection and bundled model manifest.'
    }
} elseif ((Test-Path -LiteralPath $sovitsProgramSource) -or $manifest.activation.startup_protocol -eq 2) {
    throw 'A program-only native SoVITS projection or short-slot protocol requires dependency catalog v2.'
}
if ($manifest.schema_version -eq 2) {
    $commandJavaCatalogArgs = @(if ($OmitCommandJava) { '--omit-command-java' })
    & python (Join-Path $PSScriptRoot "generate-dependency-catalog.py") --resource-root $candidateRoot --schema-version $DependencyCatalogSchemaVersion --check @commandJavaCatalogArgs
    if ($LASTEXITCODE -ne 0) { throw "Windows candidate dependency catalog verification failed" }
    & (Join-Path $candidateRoot "runtime\maintenance\yichen-updater.exe") verify $candidateRoot
    if ($LASTEXITCODE -ne 0) { throw "Windows candidate sealed program inventory is invalid" }
} else {
    # Unsealed temporary-auth fixtures have no program seal to enforce the pinned media hashes.
    $mediaManifestPath = Join-Path $candidateRoot 'runtime/media/manifest.json'
    $mediaSourcePath = Join-Path $projectRoot 'runtime/media/manifest.json'
    $mediaRoot = Join-Path $candidateRoot 'runtime/media'
    foreach ($path in @($candidateRoot, (Join-Path $candidateRoot 'runtime'), $mediaRoot, $mediaManifestPath)) {
        if (((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw 'The unsealed candidate media runtime must not contain links/reparse points.'
        }
    }
    if ((Get-Item -LiteralPath $mediaManifestPath).Length -gt 1MB -or
        [Convert]::ToBase64String([IO.File]::ReadAllBytes($mediaManifestPath)) -cne
            [Convert]::ToBase64String([IO.File]::ReadAllBytes($mediaSourcePath))) {
        throw 'The candidate media manifest must exactly match the pinned local inventory.'
    }
    $mediaManifest = Get-Content -LiteralPath $mediaManifestPath -Raw | ConvertFrom-Json -AsHashtable
    $mediaReceiptPath = Join-Path $candidateRoot 'runtime/media-runtime-manifest.json'
    $mediaReceiptItem = Get-Item -LiteralPath $mediaReceiptPath -Force
    if (($mediaReceiptItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or $mediaReceiptItem.Length -gt 1MB) {
        throw 'The media staging receipt must be a bounded ordinary file.'
    }
    $mediaReceipt = Get-Content -LiteralPath $mediaReceiptPath -Raw | ConvertFrom-Json
    $bundledMedia = Test-BundledWindowsRelease $ReleaseVersion
    $expectedMediaScope = if ($bundledMedia) { 'bundled_package' } else { 'internal_testing_only' }
    $expectedMediaReview = if ($bundledMedia) { $null } else { $mediaManifest.redistribution_review }
    if ($mediaReceipt.schema_version -ne 1 -or $mediaReceipt.runtime_id -cne 'media' -or
        $mediaReceipt.platform -cne 'windows-x86_64' -or $mediaReceipt.package_profile -cne $PackageProfile -or
        $mediaReceipt.distribution_scope -cne $expectedMediaScope -or
        $mediaReceipt.source_manifest -cne 'runtime/media/manifest.json' -or
        $mediaReceipt.redistribution_review -cne $expectedMediaReview -or
        $mediaReceipt.runtime_acceptance -cne 'not_yet_verified' -or $mediaReceipt.file_count -ne 14) {
        throw 'The unsealed candidate media receipt does not match the selected build recipe.'
    }
    if ($bundledMedia) {
        $mediaNotice = Join-Path $candidateRoot 'docs/third-party/media/UPSTREAM-SOURCE.txt'
        if (-not (Test-Path -LiteralPath $mediaNotice -PathType Leaf) -or
            ((Get-Item -LiteralPath $mediaNotice -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
            (Get-FileHash -LiteralPath $mediaNotice -Algorithm SHA256).Hash -cne
                (Get-FileHash -LiteralPath (Join-Path $projectRoot 'tools/release/NOTICE-MEDIA-021.txt') -Algorithm SHA256).Hash) {
            throw 'The unsealed candidate media source notice does not match the bundled notice.'
        }
    }
    $expectedMediaHashes = $mediaManifest.files
    $expectedMediaHashes['manifest.json'] = (Get-FileHash -LiteralPath $mediaManifestPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $mediaItems = @(Get-ChildItem -LiteralPath $mediaRoot -Recurse -Force)
    if ($mediaItems.Count -ne 15) { throw 'The unsealed candidate media runtime must contain only its pinned payload.' }
    foreach ($item in $mediaItems) {
        $relative = [IO.Path]::GetRelativePath($mediaRoot, $item.FullName).Replace('\', '/')
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
            ($item.PSIsContainer -and $relative -cne 'notices') -or
            (-not $item.PSIsContainer -and -not $expectedMediaHashes.Contains($relative))) {
            throw 'The unsealed candidate media runtime must contain only its ordinary pinned payload.'
        }
    }
    $mediaPaths = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $mediaBytes = 0L
    foreach ($entry in $mediaReceipt.files) {
        if (-not $expectedMediaHashes.Contains($entry.path) -or -not $mediaPaths.Add([string]$entry.path) -or
            $entry.sha256 -cne $expectedMediaHashes[$entry.path]) {
            throw 'The unsealed candidate media receipt does not match the complete pinned inventory.'
        }
        $path = Join-Path (Join-Path $candidateRoot 'runtime/media') $entry.path
        if ($entry.length -ne (Get-Item -LiteralPath $path).Length -or
            ($entry.path -cne 'manifest.json' -and
                (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() -cne $entry.sha256)) {
            throw 'The unsealed candidate media runtime does not match its pinned size/SHA-256 inventory.'
        }
        $mediaBytes += [long]$entry.length
    }
    if ($mediaPaths.Count -ne 14 -or $mediaReceipt.total_bytes -ne $mediaBytes) {
        throw 'The unsealed candidate media receipt is incomplete.'
    }
}
& (Join-Path $projectRoot "tools\runtime\verify-file-worker.ps1") -ProgramRoot $candidateRoot -Profile release -PackageVersion $ReleaseVersion
if ($LASTEXITCODE -ne 0) { throw "Windows candidate file worker validation failed." }
$modelAssetExists = Test-Path -LiteralPath $modelAssetRoot -PathType Container
$isModelAssetLink = $false
if ($modelAssetExists) {
    $modelAssetItem = Get-Item -LiteralPath $modelAssetRoot -Force
    $isModelAssetLink = ($modelAssetItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
}
if (-not $expectModelAssets -and ($modelAssetExists -or (Test-Path -LiteralPath $modelAssetManifest))) {
    throw "Test candidate build must not stage or link model assets"
}
if ($expectModelAssets -and (-not $modelAssetExists -or $isModelAssetLink)) {
    throw "Model-complete candidate must embed model assets and may not depend on a directory link"
}
if ($expectModelAssets) {
    if (-not (Test-Path -LiteralPath $modelAssetManifest -PathType Leaf)) {
        throw "Model-complete candidate model asset manifest is unavailable"
    }
    $modelLinks = Get-ChildItem -LiteralPath $modelAssetRoot -Recurse -Force | Where-Object {
        ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
    }
    if ($modelLinks) {
        throw "Model-complete candidate model assets must not contain directory links"
    }
    $candidateModelsRoot = Join-Path $modelAssetRoot "models"
    $candidateModelsItem = Get-Item -LiteralPath $candidateModelsRoot -Force
    if (
        -not $candidateModelsItem.PSIsContainer -or
        ($candidateModelsItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
    ) {
        throw "Official candidate models root must be a real directory"
    }
    $modelManifest = Get-Content -LiteralPath $modelAssetManifest -Raw -Encoding UTF8 | ConvertFrom-Json
    $qwenModelId = "qwen3_5_0_8b_q8_0"
    $qwenDirectory = "qwen3.5-0.8b-q8_0"
    $qwenFilename = "Qwen3.5-0.8B-Q8_0.gguf"
    $qwenRelative = "$qwenDirectory/$qwenFilename"
    $expectedModelEntries = [ordered]@{
        pp_ocr_detector_params = "ocr/pp-ocrv5/det/inference.pdiparams"
        pp_ocr_detector_graph = "ocr/pp-ocrv5/det/inference.json"
        pp_ocr_recognizer_params = "ocr/pp-ocrv5/rec/inference.pdiparams"
        pp_ocr_recognizer_graph = "ocr/pp-ocrv5/rec/inference.json"
    }
    $expectedModelEntries[$qwenModelId] = $qwenRelative
    $selectedOcrTrees = @("ocr/pp-ocrv5")
    if ($modelAssetProfile -ne "internal") {
        $expectedModelEntries["deepseek_ocr_index"] = "ocr/deepseek-ocr/model.safetensors.index.json"
        $expectedModelEntries["deepseek_ocr_weights"] = "ocr/deepseek-ocr/model-00001-of-000001.safetensors"
        $expectedModelEntries["deepseek_ocr_config"] = "ocr/deepseek-ocr/config.json"
        $selectedOcrTrees += "ocr/deepseek-ocr"
    }

    # Match the stager's canonical source preference. A malformed preferred pin never falls back.
    try {
        $localAssetCatalog = Get-Item -LiteralPath (Join-Path $projectRoot "core/shared/local_llm/local_llm_assets.json") -Force -ErrorAction Stop
    } catch [System.Management.Automation.ItemNotFoundException] {
        $localAssetCatalog = Get-Item -LiteralPath (Join-Path $projectRoot "core/yichen_llm_workbench/local_deploy/local_llm_assets.json") -Force
    }
    if ($localAssetCatalog.PSIsContainer -or ($localAssetCatalog.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
        $localAssetCatalog.Length -gt 1MB) {
        throw "Local LLM asset manifest must be a bounded ordinary file"
    }
    $qwenCatalog = Get-Content -LiteralPath $localAssetCatalog.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($qwenCatalog.models -isnot [array] -or @($qwenCatalog.models | Where-Object {
        ([string]$_.model_id).Trim() -ieq "qwen3_5_2b_q8_0"
    }).Count -ne 0) {
        throw "Local LLM asset manifest has an invalid or retired model inventory"
    }
    $qwenRows = @($qwenCatalog.models | Where-Object { $_.model_id -ieq $qwenModelId })
    if ($qwenRows.Count -ne 1 -or $qwenRows[0].model_id -isnot [string] -or $qwenRows[0].model_id -cne $qwenModelId -or
        $qwenRows[0].directory -isnot [string] -or $qwenRows[0].directory -cne "models/$qwenDirectory" -or
        $qwenRows[0].file.path -isnot [string] -or $qwenRows[0].file.path -cne $qwenFilename -or
        ($qwenRows[0].file.size -isnot [int] -and $qwenRows[0].file.size -isnot [long]) -or $qwenRows[0].file.size -le 0 -or
        $qwenRows[0].file.sha256 -isnot [string] -or $qwenRows[0].file.sha256 -cnotmatch '^[0-9a-f]{64}$') {
        throw "Local LLM asset manifest has noncanonical bundled Qwen metadata"
    }
    $qwenPin = $qwenRows[0].file

    $presentModels = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    if ($modelManifest.present -isnot [array]) {
        throw "Model-complete candidate model asset manifest does not match staged content"
    }
    foreach ($modelId in $modelManifest.present) {
        if ($modelId -isnot [string] -or -not $presentModels.Add($modelId)) {
            throw "Model-complete candidate model asset manifest does not match staged content"
        }
    }
    $modelItems = @(Get-ChildItem -LiteralPath $candidateModelsRoot -Recurse -Force)
    $modelFilesByRelative = [System.Collections.Generic.Dictionary[string, System.IO.FileInfo]]::new(
        [System.StringComparer]::Ordinal
    )
    $modelRelativePaths = [System.Collections.Generic.List[string]]::new()
    foreach ($item in $modelItems) {
        $relative = $item.FullName.Substring($candidateModelsRoot.Length + 1).Replace("\", "/")
        $approvedQwen = ($item.PSIsContainer -and $relative -ceq $qwenDirectory) -or
            (-not $item.PSIsContainer -and $relative -ceq $qwenRelative)
        if (-not $approvedQwen) {
            $approvedOcr = $item.PSIsContainer -and $relative -ceq "ocr"
            foreach ($tree in $selectedOcrTrees) {
                $approvedOcr = $approvedOcr -or ($item.PSIsContainer -and $relative -ceq $tree) -or
                    $relative.StartsWith("$tree/", [StringComparison]::Ordinal)
            }
            $unapprovedLocalModel = ($relative -split '/' | Where-Object {
                $segment = $_.TrimEnd([char[]]'. ')
                $segment -imatch '\.gguf$' -or $segment -in @($qwenDirectory, "qwen3.5-2b-q8_0", $qwenModelId, "qwen3_5_2b_q8_0")
            })
            if (-not $approvedOcr -or $unapprovedLocalModel) {
                throw "Candidate model assets must contain only the selected OCR trees and the canonical bundled Qwen model"
            }
        }
        if (-not $item.PSIsContainer) {
            $modelFilesByRelative.Add($relative, $item)
            $modelRelativePaths.Add($relative)
        }
    }
    foreach ($required in $expectedModelEntries.Values) {
        if (-not $modelFilesByRelative.ContainsKey($required)) {
            throw "Model-complete candidate is missing a required model asset: $required"
        }
    }
    $modelRelativePaths.Sort([System.StringComparer]::Ordinal)
    $modelTreeHash = [System.Security.Cryptography.SHA256]::Create()
    try {
        foreach ($relative in $modelRelativePaths) {
            $file = $modelFilesByRelative[$relative]
            $fileHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($relative -ceq $qwenRelative -and ($file.Length -ne [long]$qwenPin.size -or $fileHash -cne $qwenPin.sha256)) {
                throw "Bundled Qwen content integrity does not match its asset manifest"
            }
            $line = "$relative`0$($file.Length)`0$fileHash`n"
            $bytes = [System.Text.Encoding]::UTF8.GetBytes($line)
            [void]$modelTreeHash.TransformBlock($bytes, 0, $bytes.Length, $null, 0)
        }
        [void]$modelTreeHash.TransformFinalBlock([byte[]]::new(0), 0, 0)
        $modelTreeDigest = ([System.BitConverter]::ToString($modelTreeHash.Hash)).Replace("-", "").ToLowerInvariant()
    } finally {
        $modelTreeHash.Dispose()
    }
    if (
        ($modelManifest.schema_version -isnot [int] -and $modelManifest.schema_version -isnot [long]) -or $modelManifest.schema_version -ne 1 -or
        $modelManifest.profile -isnot [string] -or $modelManifest.profile -cne $modelAssetProfile -or
        $modelManifest.source_kind -isnot [string] -or $modelManifest.source_kind -cne "embedded" -or
        $modelManifest.missing -isnot [array] -or $modelManifest.missing.Count -ne 0 -or
        -not $presentModels.SetEquals([string[]]@($expectedModelEntries.Keys)) -or
        ($modelManifest.file_count -isnot [int] -and $modelManifest.file_count -isnot [long]) -or
        $modelManifest.file_count -ne $modelFilesByRelative.Count -or
        ($modelManifest.total_bytes -isnot [int] -and $modelManifest.total_bytes -isnot [long]) -or
        $modelManifest.total_bytes -ne [long](($modelFilesByRelative.Values | Measure-Object Length -Sum).Sum) -or
        $modelManifest.tree_sha256 -isnot [string] -or $modelManifest.tree_sha256 -cne $modelTreeDigest
    ) {
        throw "Model-complete candidate model asset manifest does not match staged content"
    }
}
if ($PackageProfile -in @("test", "internal")) {
    $embeddedModels = Get-ChildItem -LiteralPath $workbenchBundle -Recurse -File | Where-Object {
        $_.Extension -in @(".gguf", ".safetensors", ".pdiparams")
    }
    if ($embeddedModels) {
        throw "Test candidate must not duplicate model payloads inside the LLM workbench sidecar"
    }
}

$ocrRuntimeItem = Get-Item -LiteralPath $ocrRuntimeRoot -Force
if (
    -not $ocrRuntimeItem.PSIsContainer -or
    ($ocrRuntimeItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
) {
    throw "Candidate OCR runtime must be an embedded real directory"
}
foreach ($requiredOcrRuntimePath in @(
    (Join-Path $ocrRuntimeRoot "python-runtime\paddle"),
    (Join-Path $ocrRuntimeRoot "python-runtime\paddleocr"),
    (Join-Path $ocrRuntimeRoot "python-runtime\paddlex"),
    (Join-Path $ocrRuntimeRoot "python-runtime\PIL"),
    (Join-Path $ocrRuntimeRoot "python-runtime\paddlepaddle-3.0.0.dist-info\METADATA"),
    (Join-Path $ocrRuntimeRoot "python-runtime\paddleocr-3.0.3.dist-info\METADATA"),
    (Join-Path $ocrRuntimeRoot "python-runtime\paddlex-3.0.3.dist-info\METADATA"),
    (Join-Path $ocrRuntimeRoot "python-runtime\pillow-12.0.0.dist-info\METADATA"),
    (Join-Path $ocrRuntimeRoot "assets\fonts\font-manifest.json"),
    (Join-Path $ocrRuntimeRoot "assets\fonts\NotoSansSC-VF.ttf"),
    (Join-Path $ocrRuntimeRoot "assets\fonts\LICENSE-NOTO-CJK-OFL-1.1.txt")
)) {
    if (-not (Test-Path -LiteralPath $requiredOcrRuntimePath)) {
        throw "Candidate OCR runtime is incomplete: $requiredOcrRuntimePath"
    }
}
$ocrPythonRuntime = Join-Path $ocrRuntimeRoot "python-runtime"
$deferredDeepSeekTopLevelEntries = @(
    "accelerate", "functorch", "psutil", "torch", "torchgen", "torchvision"
)
foreach ($entry in $deferredDeepSeekTopLevelEntries) {
    if (Test-Path -LiteralPath (Join-Path $ocrPythonRuntime $entry)) {
        throw "Candidate OCR runtime contains deferred DeepSeek runtime entry: $entry"
    }
}
$stagedDeepSeekDistributionMetadata = Get-ChildItem `
    -LiteralPath $ocrPythonRuntime `
    -Recurse `
    -Directory | Where-Object {
        $_.Name -match '(?i)^(accelerate|psutil|torch|torchvision)-.+\.dist-info$'
    }
if ($stagedDeepSeekDistributionMetadata) {
    $stagedNames = @($stagedDeepSeekDistributionMetadata | ForEach-Object { $_.FullName }) -join ", "
    throw "Candidate OCR runtime contains deferred DeepSeek distribution metadata: $stagedNames"
}
$stagedDeepSeekLaunchers = Get-ChildItem -LiteralPath (Join-Path $ocrPythonRuntime "bin") -File -ErrorAction SilentlyContinue | Where-Object {
    $_.Name -in @("torchfrtrace.exe", "torchrun.exe") -or
    $_.Name -match '(?i)^accelerate(?:-.+)?\.exe$'
}
if ($stagedDeepSeekLaunchers) {
    throw "Candidate OCR runtime contains deferred DeepSeek command launchers"
}
$ocrRuntimeLinks = Get-ChildItem -LiteralPath $ocrRuntimeRoot -Recurse -Force | Where-Object {
    ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
}
if ($ocrRuntimeLinks) {
    throw "Candidate OCR runtime must not contain directory links"
}
$ocrRuntimeModels = Get-ChildItem -LiteralPath $ocrRuntimeRoot -Recurse -File | Where-Object {
    $_.Extension -in @(".gguf", ".safetensors", ".pdiparams")
}
if ($ocrRuntimeModels) {
    throw "Candidate OCR runtime must not contain model payloads"
}
$fontManifestPath = Join-Path $ocrRuntimeRoot "assets\fonts\font-manifest.json"
$fontManifest = Get-Content -LiteralPath $fontManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$fontPath = Join-Path (Split-Path -Parent $fontManifestPath) ([string]$fontManifest.font_file)
$fontLicensePath = Join-Path (Split-Path -Parent $fontManifestPath) ([string]$fontManifest.license_file)
if (
    $fontManifest.font_file -ne "NotoSansSC-VF.ttf" -or
    $fontManifest.license_spdx -ne "OFL-1.1" -or
    $fontManifest.license_file -ne "LICENSE-NOTO-CJK-OFL-1.1.txt" -or
    (Get-Item -LiteralPath $fontPath).Length -ne [long]$fontManifest.size_bytes -or
    (Get-FileHash -LiteralPath $fontPath -Algorithm SHA256).Hash.ToLowerInvariant() -ne ([string]$fontManifest.sha256).ToLowerInvariant() -or
    (Get-Item -LiteralPath $fontLicensePath).Length -ne [long]$fontManifest.license_size_bytes -or
    (Get-FileHash -LiteralPath $fontLicensePath -Algorithm SHA256).Hash.ToLowerInvariant() -ne ([string]$fontManifest.license_sha256).ToLowerInvariant()
) {
    throw "Candidate OCR runtime font or license does not match its pinned manifest"
}
$ocrManifest = Get-Content -LiteralPath $ocrRuntimeManifest -Raw -Encoding UTF8 | ConvertFrom-Json
$expectedDeepSeekExcludedEntries = @(
    "accelerate", "functorch", "psutil", "torch", "torchgen", "torchvision"
)
$observedDeepSeekExcludedEntries = @(
    $ocrManifest.deepseek_ocr_excluded_entries | ForEach-Object { [string]$_ }
)
$ocrFiles = Get-ChildItem -LiteralPath $ocrRuntimeRoot -Recurse -File
$ocrTreeHash = [System.Security.Cryptography.SHA256]::Create()
try {
    foreach ($file in ($ocrFiles | Sort-Object FullName)) {
        $relative = $file.FullName.Substring($ocrRuntimeRoot.Length + 1).Replace("\", "/")
        $fileHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $line = "$relative`0$($file.Length)`0$fileHash`n"
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($line)
        [void]$ocrTreeHash.TransformBlock($bytes, 0, $bytes.Length, $null, 0)
    }
    [void]$ocrTreeHash.TransformFinalBlock([byte[]]::new(0), 0, 0)
    $ocrTreeDigest = ([System.BitConverter]::ToString($ocrTreeHash.Hash)).Replace("-", "").ToLowerInvariant()
} finally {
    $ocrTreeHash.Dispose()
}
if (
    $ocrManifest.schema_version -ne 1 -or
    $ocrManifest.runtime_id -ne "yichen-ocr-runtime" -or
    $ocrManifest.pp_ocr_runtime -ne "required" -or
    $ocrManifest.deepseek_ocr_runtime -ne "deferred_not_packaged" -or
    @($observedDeepSeekExcludedEntries).Count -ne @($expectedDeepSeekExcludedEntries).Count -or
    @($expectedDeepSeekExcludedEntries | Where-Object { $observedDeepSeekExcludedEntries -notcontains $_ }).Count -ne 0 -or
    [long]$ocrManifest.file_count -ne @($ocrFiles).Count -or
    [long]$ocrManifest.total_bytes -ne [long](($ocrFiles | Measure-Object Length -Sum).Sum) -or
    [string]$ocrManifest.tree_sha256 -ne $ocrTreeDigest
) {
    throw "Candidate OCR runtime manifest does not match staged content"
}

$global:LASTEXITCODE = 0
& cargo run `
    --locked `
    --offline `
    -p yichen-llm-toolbox `
    --example verify_resource_index_tool_packages `
    -- `
    $toolPackageRoot
$toolPackageValidationExitCode = $global:LASTEXITCODE
if ($toolPackageValidationExitCode -ne 0) {
    throw "Windows test candidate resource tool-package validation failed with exit code $toolPackageValidationExitCode"
}

$global:LASTEXITCODE = 0
& (Join-Path $projectRoot "tools\sidecar\verify-beichen-sidecar-manifest.ps1") `
    -Bundle $sidecarBundle `
    -ManifestPath $sidecarManifest `
    -FixedChartVendorLock (Join-Path $projectRoot 'tools/sidecar/beichen-data-chart-vendor.lock.json')
$beichenManifestExitCode = $global:LASTEXITCODE
if ($beichenManifestExitCode -ne 0) {
    throw "Windows test candidate Beichen sidecar manifest verification failed with exit code $beichenManifestExitCode"
}

# Exercise target enumeration through the frozen candidate itself. The probe
# runs outside the repository with an empty PATH and no Python overrides so a
# source checkout or system Python cannot make a broken package appear healthy.
$visionProbeParent = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath())
$visionProbeRoot = [System.IO.Path]::GetFullPath(
    (Join-Path $visionProbeParent ("yichen-candidate-vision-" + [guid]::NewGuid().ToString("N")))
)
$projectRootPrefix = $projectRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
if (
    $visionProbeRoot.Equals($projectRoot, [System.StringComparison]::OrdinalIgnoreCase) -or
    $visionProbeRoot.StartsWith($projectRootPrefix, [System.StringComparison]::OrdinalIgnoreCase)
) {
    throw "Candidate vision probe working directory must be outside the repository: $visionProbeRoot"
}
$visionDataRoot = Join-Path $visionProbeRoot "beichen-data"
$visionStdoutPath = Join-Path $visionProbeRoot "targets.stdout.json"
$visionStderrPath = Join-Path $visionProbeRoot "targets.stderr.log"
$previousPath = $env:PATH
$previousPythonHome = $env:PYTHONHOME
$previousPythonPath = $env:PYTHONPATH
$visionProcess = $null
New-Item -ItemType Directory -Path $visionDataRoot -Force | Out-Null
try {
    $env:PATH = ""
    Remove-Item Env:PYTHONHOME -ErrorAction SilentlyContinue
    Remove-Item Env:PYTHONPATH -ErrorAction SilentlyContinue
    if ($visionDataRoot.Contains('"') -or $sidecarResourceRoot.Contains('"')) {
        throw "Frozen candidate vision-control probe paths must not contain quotes"
    }
    $visionStartInfo = New-Object System.Diagnostics.ProcessStartInfo
    $visionStartInfo.FileName = $sidecarExecutable
    $visionStartInfo.Arguments = "--vision-control-utility quick-capture --data-root `"$visionDataRoot`" --resource-root `"$sidecarResourceRoot`" --list-targets"
    $visionStartInfo.WorkingDirectory = $visionProbeRoot
    $visionStartInfo.UseShellExecute = $false
    $visionStartInfo.CreateNoWindow = $true
    $visionStartInfo.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Hidden
    $visionStartInfo.RedirectStandardOutput = $true
    $visionStartInfo.RedirectStandardError = $true
    $visionProcess = New-Object System.Diagnostics.Process
    $visionProcess.StartInfo = $visionStartInfo
    [void]$visionProcess.Start()
    $visionStdoutTask = $visionProcess.StandardOutput.ReadToEndAsync()
    $visionStderrTask = $visionProcess.StandardError.ReadToEndAsync()
    if (-not $visionProcess.WaitForExit(30000)) {
        $visionProcess.Kill()
        $visionProcess.WaitForExit()
        throw "Frozen candidate vision-control target enumeration timed out"
    }
    $visionProcess.WaitForExit()
    $visionStdout = [string]::Concat($visionStdoutTask.Result)
    $visionStderr = [string]::Concat($visionStderrTask.Result)
    if ($visionStdout.Length -gt 4MB -or $visionStderr.Length -gt 256KB) {
        throw "Frozen candidate vision-control target enumeration exceeded its output limit"
    }
    [System.IO.File]::WriteAllText($visionStdoutPath, $visionStdout, [System.Text.UTF8Encoding]::new($false))
    [System.IO.File]::WriteAllText($visionStderrPath, $visionStderr, [System.Text.UTF8Encoding]::new($false))
    $visionStderr = $visionStderr.Trim()
    if ($visionProcess.ExitCode -ne 0) {
        throw "Frozen candidate vision-control target enumeration failed with exit code $($visionProcess.ExitCode): $visionStderr"
    }
    if (-not [string]::IsNullOrWhiteSpace($visionStderr)) {
        throw "Frozen candidate vision-control target enumeration wrote unexpected stderr: $visionStderr"
    }
    try {
        $visionTargets = $visionStdout | ConvertFrom-Json -ErrorAction Stop
    } catch {
        throw "Frozen candidate vision-control target enumeration did not return valid JSON"
    }
    if (
        $null -eq $visionTargets -or
        -not ($visionTargets.PSObject.Properties.Name -contains "displays") -or
        @($visionTargets.displays).Count -lt 1
    ) {
        throw "Frozen candidate vision-control target enumeration returned no displays"
    }
    Write-Output "Frozen candidate vision-control target enumeration passed with $(@($visionTargets.displays).Count) display(s)."
} finally {
    if ($null -ne $visionProcess) {
        try {
            if (-not $visionProcess.HasExited) {
                $visionProcess.Kill()
                $visionProcess.WaitForExit()
            }
        } catch {
            # Preserve the verification error if process startup itself failed.
        }
        $visionProcess.Dispose()
    }
    if ($null -eq $previousPath) {
        Remove-Item Env:PATH -ErrorAction SilentlyContinue
    } else {
        $env:PATH = $previousPath
    }
    if ($null -eq $previousPythonHome) {
        Remove-Item Env:PYTHONHOME -ErrorAction SilentlyContinue
    } else {
        $env:PYTHONHOME = $previousPythonHome
    }
    if ($null -eq $previousPythonPath) {
        Remove-Item Env:PYTHONPATH -ErrorAction SilentlyContinue
    } else {
        $env:PYTHONPATH = $previousPythonPath
    }
    if (Test-Path -LiteralPath $visionProbeRoot -PathType Container) {
        $resolvedVisionProbeRoot = (Resolve-Path -LiteralPath $visionProbeRoot).Path
        $visionProbeParentPrefix = $visionProbeParent.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
        if (
            $resolvedVisionProbeRoot.StartsWith($visionProbeParentPrefix, [System.StringComparison]::OrdinalIgnoreCase) -and
            -not $resolvedVisionProbeRoot.Equals($visionProbeParent, [System.StringComparison]::OrdinalIgnoreCase)
        ) {
            Remove-Item -LiteralPath $resolvedVisionProbeRoot -Recurse -Force
        }
    }
}

$global:LASTEXITCODE = 0
$localRuntimeLayout = if ($DependencyCatalogSchemaVersion -eq '2') { 'external' } else { 'bundled' }
& (Join-Path $projectRoot "tools\sidecar\verify-llm-workbench-sidecar.ps1") `
    -BundleRoot $workbenchBundle `
    -ManifestPath $workbenchManifest `
    -OcrRuntimeRoot $ocrRuntimeRoot `
    -ExpectedVersion $ReleaseVersion `
    -LocalRuntimeLayout $localRuntimeLayout
$workbenchExitCode = $global:LASTEXITCODE
if ($workbenchExitCode -ne 0) {
    throw "Windows test candidate LLM workbench sidecar verification failed with exit code $workbenchExitCode"
}

if ($expectModelAssets) {
    $global:LASTEXITCODE = 0
    & python -B `
        (Join-Path $projectRoot "tools\verify\verify-packaged-ocr-deployment.py") `
        --candidate-root $candidateRoot `
        --package-profile $PackageProfile `
        --deepseek-runtime-policy deferred
    $packagedOcrExitCode = $global:LASTEXITCODE
    if ($packagedOcrExitCode -ne 0) {
        throw "Model-complete Windows candidate packaged OCR deployment gate failed with exit code $packagedOcrExitCode"
    }
    foreach ($forbiddenStateRoot in @("data", "runtime_state")) {
        if (Test-Path -LiteralPath (Join-Path $candidateRoot $forbiddenStateRoot)) {
            throw "Model-complete packaged OCR verification created forbidden candidate state: $forbiddenStateRoot"
        }
    }
}

$global:LASTEXITCODE = 0
& (Join-Path $projectRoot "tools\release\check-release-purity.ps1") `
    -CandidateRoot $candidateRoot `
    -VerifiedOcrRuntime
$purityExitCode = $global:LASTEXITCODE
if ($purityExitCode -ne 0) {
    throw "Windows test candidate purity validation failed with exit code $purityExitCode"
}

$global:LASTEXITCODE = 0
& (Join-Path $projectRoot "tools\verify\check-windows-executable.ps1") -ExecutablePath $candidateExecutable
$executableExitCode = $global:LASTEXITCODE
if ($executableExitCode -ne 0) {
    throw "Windows test candidate executable validation failed with exit code $executableExitCode"
}

$global:LASTEXITCODE = 0
& (Join-Path $projectRoot "tools\verify\smoke-desktop-launch.ps1") -ExecutablePath $candidateExecutable -ValidateFrontend -StartupTimeoutSeconds 60 `
    -IsolateSealedProgram:($manifest.schema_version -eq 2) -ProgramArchiveRoot $ProgramArchiveRoot
$desktopSmokeExitCode = $global:LASTEXITCODE
if ($desktopSmokeExitCode -ne 0) {
    throw "Windows test candidate desktop launch smoke failed with exit code $desktopSmokeExitCode"
}

& python `
    (Join-Path $projectRoot "tools\verify\smoke-beichen-sidecar-integration.py") `
    --sidecar-bundle $sidecarBundle `
    --supervised-timeout-seconds 120
if ($LASTEXITCODE -ne 0) {
    throw "Windows test candidate Beichen sidecar smoke failed"
}

$postgresVersion = (& (Join-Path $postgresRuntime "bin\postgres.exe") --version 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $postgresVersion -ne "postgres (PostgreSQL) 17.10") {
    throw "Windows test candidate PostgreSQL runtime version probe failed"
}

$previousRuntime = $env:YICHEN_POSTGRES_RUNTIME
try {
    $env:YICHEN_POSTGRES_RUNTIME = $postgresRuntime
    # These integration tests each provision real PostgreSQL clusters and process trees. Running
    # cases from the same test binary concurrently adds disk/process contention without increasing
    # coverage and can obscure the bounded health/restart assertions they are meant to verify.
    # real_process requires the owned postmaster's complete startup listener log and
    # authenticated effective settings. IP Helper / netstat remain opt-in diagnostics;
    # neither a missing LISTEN status nor a successful TCP connection proves the bind scope.
    & cargo test -p yichen-postgres-runtime --test real_cluster --test real_process --test real_database --test real_migration --test real_backup --test real_diagnostics --locked --offline -- --ignored --nocapture --test-threads=1
    if ($LASTEXITCODE -ne 0) {
        throw "Windows test candidate PostgreSQL integration tests failed"
    }
    & cargo test `
        -p yichen-desktop `
        --bin yichen-desktop `
        --locked `
        --offline `
        interconnect_runtime::tests::desktop_server_listener_completes_registration_auth_role_filter_and_live_catalog_refresh `
        -- `
        --ignored `
        --exact `
        --nocapture
    if ($LASTEXITCODE -ne 0) {
        throw "Windows test candidate server TLS, registration, role, and forum integration test failed"
    }
} finally {
    if ($null -eq $previousRuntime) {
        Remove-Item Env:YICHEN_POSTGRES_RUNTIME -ErrorAction SilentlyContinue
    } else {
        $env:YICHEN_POSTGRES_RUNTIME = $previousRuntime
    }
}

if ($manifest.schema_version -eq 2) {
    $createdState = @(Get-ChildItem -LiteralPath $candidateRoot -Force | Where-Object {
        $_.Name.TrimEnd([char[]]'. ') -in @('data', 'resource-data', 'runtime_state')
    })
    if ($createdState.Count) { throw 'Candidate verification left forbidden state in the sealed program.' }
}

Write-Output "Windows test candidate verification passed."
