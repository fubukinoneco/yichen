[CmdletBinding()]
param(
    [string]$OutputRoot = "build\yichen-v0.1.0-windows-x64",
    [string]$NodeHome = "var\build-tools\node-v24.22.1-win-x64",
    [string]$WebView2Archive,
    [string]$WebView2SourceDirectory,
    [switch]$SkipFrontendBuild,
    [switch]$SkipDesktopBuild,
    [switch]$SkipSidecarBuild,
    [switch]$SkipFileWorkerBuild,
    [switch]$SkipMaintenanceBuild,
    [switch]$SkipDataChartBuild,
    [switch]$TemporaryAuthBypassCapable,
    [ValidateSet("test", "official", "internal")]
    [string]$PackageProfile = "test",
    [string]$ReleaseVersion,
    [ValidateSet("baseline", "update", "upgrade_probe")]
    [string]$InternalReleaseRole = "baseline",
    [string[]]$ValidatedFromBuildIds = @(),
    [switch]$IncludeModelAssets,
    [string]$ModelAssetRoot = "build\model-assets",
    [string]$OcrRuntimeSourceRoot = "build\ocr-runtime-source",
    [string]$SoVitsNativeRuntimeSourceRoot,
    [string]$SoVitsNativeAssetSourceRoot,
    [switch]$SoVitsNativeAssetsLocalOnly,
    [string]$SourceExportReceipt,
    [string]$SourceExportSha256,
    [ValidateSet('1', '2')][string]$DependencyCatalogSchemaVersion = $(if ($PackageProfile -eq 'internal') { '2' } else { '1' })
)

if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "PowerShell 7 or newer is required. Re-run this release entry with pwsh."
}

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$buildClock = [Diagnostics.Stopwatch]::StartNew()
function Write-BuildPhase([string]$Name) {
    Write-Output "[release-phase] $Name at $([DateTime]::UtcNow.ToString('o')); elapsed $([int]$buildClock.Elapsed.TotalSeconds)s"
}
Write-BuildPhase 'preflight'
if ($PackageProfile -ne "test" -and $TemporaryAuthBypassCapable) {
    throw "Official Windows candidates forbid temporary authentication capability."
}
if ($PackageProfile -eq 'official') {
    throw 'The pinned media runtime is internal-development-only; only test/internal candidates are permitted until exact public redistribution is approved.'
}
if ($DependencyCatalogSchemaVersion -eq '2' -and $TemporaryAuthBypassCapable) {
    throw 'Dependency catalog v2 requires a sealed normal-auth candidate.'
}
$hasSoVitsNativeAssets = -not [string]::IsNullOrWhiteSpace($SoVitsNativeAssetSourceRoot)
$hasSoVitsNativeRuntime = -not [string]::IsNullOrWhiteSpace($SoVitsNativeRuntimeSourceRoot)
$externalSoVitsEnvironment = $DependencyCatalogSchemaVersion -eq '2'
if ([bool]$SourceExportReceipt -ne [bool]$SourceExportSha256 -or
    ($SourceExportReceipt -and (-not $externalSoVitsEnvironment -or $PackageProfile -ne 'internal'))) {
    throw 'A source export receipt and SHA-256 are accepted together for internal v2 builds only.'
}
$sourceExportArgs = @()
if ($SourceExportReceipt) { $sourceExportArgs = @('--source-export-receipt', $SourceExportReceipt, '--source-export-sha256', $SourceExportSha256) }
if ($externalSoVitsEnvironment -and (-not $hasSoVitsNativeRuntime -or -not $hasSoVitsNativeAssets)) {
    throw 'Dependency catalog v2 requires explicit native SoVITS program and bundled model sources.'
}
if ($externalSoVitsEnvironment) { $IncludeModelAssets = $true }
$modelAssetProfile = if ($externalSoVitsEnvironment) { 'internal' } else { $PackageProfile }
if ($SoVitsNativeAssetsLocalOnly -and (
    (-not $hasSoVitsNativeAssets -and -not $hasSoVitsNativeRuntime) -or $PackageProfile -eq "official"
)) {
    throw "Local-only native SoVITS resources require an explicit source and a test or internal package profile; public distribution remains prohibited."
}

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if ($PackageProfile -eq 'internal' -and ((Get-Location).Provider.Name -ne 'FileSystem' -or
    -not [IO.Path]::GetFullPath((Get-Location).Path).Equals($projectRoot, [StringComparison]::OrdinalIgnoreCase))) {
    throw 'Run the candidate builder from the root of the checkout being built.'
}
if ([string]::IsNullOrWhiteSpace($ReleaseVersion)) {
    $ReleaseVersion = (Get-Content -LiteralPath (Join-Path $projectRoot 'package.json') -Raw | ConvertFrom-Json).version
}
if ($ReleaseVersion -notmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$') {
    throw 'A valid explicit product release version is required.'
}
if ($PackageProfile -eq 'internal') {
    if ($SkipFrontendBuild -or $SkipDesktopBuild -or $SkipSidecarBuild -or $SkipFileWorkerBuild -or $SkipMaintenanceBuild -or $SkipDataChartBuild) {
        throw 'An internal release must build every first-party program from the frozen source inputs.'
    }
    if (($InternalReleaseRole -eq 'baseline') -ne ($ValidatedFromBuildIds.Count -eq 0)) {
        throw 'The internal baseline is fresh-only; an update/probe requires exact approved internal source builds.'
    }
    if (@($ValidatedFromBuildIds | Where-Object { $_ -cnotmatch '^[0-9a-f]{64}$' }).Count -gt 0 -or
        @($ValidatedFromBuildIds | Select-Object -Unique).Count -ne $ValidatedFromBuildIds.Count) {
        throw 'ValidatedFromBuildIds must contain unique exact lowercase build identifiers.'
    }
    if (Test-Path Env:YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS) {
        throw 'Internal releases require explicit ValidatedFromBuildIds, not inherited compatibility environment.'
    }
    if ($externalSoVitsEnvironment -and -not $PSBoundParameters.ContainsKey('OutputRoot')) {
        throw 'Internal v2 releases require an explicit new OutputRoot.'
    }
    & python (Join-Path $PSScriptRoot 'release_source_inputs.py') --check-version $ReleaseVersion
    if ($LASTEXITCODE -ne 0) { throw 'First-party product versions do not match the internal release.' }
}
$resolvedNodeHome = if ([System.IO.Path]::IsPathRooted($NodeHome)) { $NodeHome } else { Join-Path $projectRoot $NodeHome }
if (-not (Test-Path -LiteralPath (Join-Path $resolvedNodeHome "node.exe") -PathType Leaf)) {
    throw "Prepared project Node.js runtime is missing: $resolvedNodeHome"
}
$webview2SelectionPath = Join-Path $projectRoot 'third_party\webview2\runtime-selection.json'
$webview2Selection = Get-Content -LiteralPath $webview2SelectionPath -Raw | ConvertFrom-Json
if ($webview2Selection.schema_version -ne 1 -or $webview2Selection.platform -ne 'windows-x86_64' -or
    $webview2Selection.distribution_mode -notin @('system_registered', 'fixed_version', 'bundled_preview') -or
    [string]$webview2Selection.required_version -notmatch '^\d+\.\d+\.\d+\.\d+$') {
    throw 'The shared WebView2 runtime-selection policy is invalid.'
}
if ($PackageProfile -ne 'test' -and ($webview2Selection.distribution_mode -eq 'system_registered' -or
    $webview2Selection.acceptance -eq 'local_validation_only')) {
    throw 'The current WebView2 selection is local-validation-only, not an approved complete official/internal runtime distribution.'
}
$webview2Bundled = $webview2Selection.distribution_mode -in @('fixed_version', 'bundled_preview')
if ($webview2Selection.distribution_mode -eq 'bundled_preview' -and
    ($webview2Selection.required_version -cne '157.0.4341.24' -or $webview2Selection.channel -cne 'beta' -or
        $webview2Selection.acceptance -cne 'internal_testing' -or $PackageProfile -eq 'official')) {
    throw 'The selected bundled Beta preview is approved only for the exact internal-testing package, not public production distribution.'
}
if ($webview2Bundled) {
    $webview2PinPath = Join-Path $projectRoot 'third_party\webview2\windows-x86_64.json'
    if (-not (Test-Path -LiteralPath $webview2PinPath -PathType Leaf)) {
        throw 'A matching pinned bundled WebView2 source is not available for the selected version.'
    }
    $webview2Pin = Get-Content -LiteralPath $webview2PinPath -Raw | ConvertFrom-Json
    if ($webview2Pin.version -ne $webview2Selection.required_version -or
        $webview2Pin.distribution_mode -ne $webview2Selection.distribution_mode) {
        throw 'A matching pinned bundled WebView2 source is not available for the selected version.'
    }
    if ($webview2Selection.distribution_mode -eq 'bundled_preview') {
        if ($webview2Pin.product -cne 'Microsoft Edge Beta' -or $webview2Pin.channel -cne 'beta' -or
            $webview2Pin.acceptance -cne 'internal_testing' -or $webview2Pin.archive_format -cne 'msi' -or
            $webview2Pin.source_kind -cne 'installed_version_directory') {
            throw 'The bundled preview source must declare its actual Beta MSI and installed-version-directory provenance.'
        }
        foreach ($relative in @($webview2Pin.source_directory, $webview2Pin.archive_source)) {
            if ([string]::IsNullOrWhiteSpace($relative) -or $relative -match '(^/|\\|:|(^|/)\.\.?(/|$)|//|/$)') {
                throw 'Bundled preview source paths must be ordinary project-relative paths.'
            }
        }
        $pinnedDirectory = [IO.Path]::GetFullPath((Join-Path $projectRoot $webview2Pin.source_directory))
        if ([string]::IsNullOrWhiteSpace($WebView2SourceDirectory)) {
            $WebView2SourceDirectory = $pinnedDirectory
        } elseif (-not [IO.Path]::IsPathRooted($WebView2SourceDirectory)) {
            $WebView2SourceDirectory = Join-Path $projectRoot $WebView2SourceDirectory
        }
        if (-not [IO.Path]::GetFullPath($WebView2SourceDirectory).Equals($pinnedDirectory, [StringComparison]::OrdinalIgnoreCase) -or
            -not (Test-Path -LiteralPath $WebView2SourceDirectory -PathType Container)) {
            throw 'The exact pinned project-owned bundled preview source directory must be prepared before building.'
        }
    } elseif (-not [string]::IsNullOrWhiteSpace($WebView2SourceDirectory)) {
        throw 'A Fixed WebView2 selection must not import a preview browser directory.'
    }
    if ([string]::IsNullOrWhiteSpace($WebView2Archive)) {
        $WebView2Archive = if ($webview2Selection.distribution_mode -eq 'bundled_preview') {
            Join-Path $projectRoot $webview2Pin.archive_source
        } else {
            Join-Path $projectRoot (Join-Path 'var\build-tools\webview2' $webview2Pin.archive_file)
        }
    } elseif (-not [System.IO.Path]::IsPathRooted($WebView2Archive)) {
        $WebView2Archive = Join-Path $projectRoot $WebView2Archive
    }
    if (-not (Test-Path -LiteralPath $WebView2Archive -PathType Leaf)) {
        throw 'The selected pinned WebView2 source CAB/MSI must be prepared before building this bundled-runtime candidate.'
    }
} elseif (-not [string]::IsNullOrWhiteSpace($WebView2Archive) -or -not [string]::IsNullOrWhiteSpace($WebView2SourceDirectory)) {
    throw 'A system-registered WebView2 selection must not import a Fixed Runtime CAB.'
}
$env:PATH = "$resolvedNodeHome;" + $env:PATH
$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot "assert-frontend-dev-server-stopped.ps1")
$preflightExitCode = $global:LASTEXITCODE
if ($preflightExitCode -ne 0) {
    throw "Frontend release isolation preflight failed with exit code $preflightExitCode"
}

# Refuse stale owner versions before compiling or staging a sealed candidate.
& python (Join-Path $projectRoot "tools/architecture/check_release_schema_matrix.py")
if ($LASTEXITCODE -ne 0) {
    throw "Release owner schema matrix preflight failed"
}

if ([System.IO.Path]::IsPathRooted($OutputRoot)) {
    $candidateRoot = [System.IO.Path]::GetFullPath($OutputRoot)
} else {
    $candidateRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot $OutputRoot))
}
$allowedRoots = @(
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "build")),
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "dist"))
)

function Test-IsChildPath {
    param(
        [Parameter(Mandatory)][string]$Candidate,
        [Parameter(Mandatory)][string]$Parent
    )

    $prefix = $Parent.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    return $Candidate.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

$allowedCandidate = $false
foreach ($allowedRoot in $allowedRoots) {
    if (Test-IsChildPath -Candidate $candidateRoot -Parent $allowedRoot) {
        $allowedCandidate = $true
        break
    }
}
if (-not $allowedCandidate) {
    throw "Windows test candidate must be staged inside build/ or dist/"
}
$nativeStages = @()
if ($hasSoVitsNativeRuntime) {
    $nativeStages += @{
        kind = 'runtime'; source = $SoVitsNativeRuntimeSourceRoot
        relative_root = '_internal/runtime/gpt-sovits-minimal'
        manifest_name = if ($externalSoVitsEnvironment) { 'sovits-source.json' } else { 'sovits-runtime-manifest.json' }
        program_only = $externalSoVitsEnvironment
    }
}
if ($hasSoVitsNativeAssets) {
    $nativeStages += @{
        kind = 'assets'; source = $SoVitsNativeAssetSourceRoot
        relative_root = '_internal/core/llm_core/local_deploy/models/sovits-native'
        manifest_name = 'sovits-native-assets-manifest.json'
        program_only = $false
    }
}
foreach ($nativeStage in $nativeStages) {
    $nativeSource = if ([IO.Path]::IsPathRooted($nativeStage.source)) {
        [IO.Path]::GetFullPath($nativeStage.source)
    } else {
        [IO.Path]::GetFullPath((Join-Path $projectRoot $nativeStage.source))
    }
    $nativeStage.source = $nativeSource
    if ($nativeStage.kind -eq 'runtime') {
        . (Join-Path $projectRoot 'tools/powershell/native-cpu-dependency-policy.ps1')
        if (-not $nativeStage.program_only) {
            [void](Assert-ApprovedNativeCpuManifest -ManifestPath (Join-Path $nativeSource $nativeStage.manifest_name))
        }
    }
    $global:LASTEXITCODE = 0
    & (Join-Path $PSScriptRoot 'stage-windows-sovits-native-files.ps1') `
        -Kind $nativeStage.kind -SourceRoot $nativeSource -ManifestOnly `
        -LocalOnly:$SoVitsNativeAssetsLocalOnly -ProgramOnly:$nativeStage.program_only
    if ($global:LASTEXITCODE -ne 0) { throw 'Native SoVITS manifest contract preflight failed.' }
}
$sourceSnapshot = $null
if ($PackageProfile -eq 'internal') {
    if (Test-Path -LiteralPath $candidateRoot) { throw 'Internal release candidates are create-only.' }
    $sourceSnapshot = $candidateRoot + '.source-inputs.json'
    & python (Join-Path $PSScriptRoot 'release_source_inputs.py') --output $sourceSnapshot @sourceExportArgs
    if ($LASTEXITCODE -ne 0) { throw 'Cannot freeze first-party source inputs.' }
}

if (-not $SkipFrontendBuild) {
    Write-BuildPhase 'frontend'
    & npm.cmd run frontend:build
    if ($LASTEXITCODE -ne 0) {
        throw "Frontend build failed"
    }
}

$desktopFeatures = if ($TemporaryAuthBypassCapable) {
    "custom-protocol,temporary-auth-bypass"
} else {
    "custom-protocol"
}
if (-not $SkipDesktopBuild) {
    Write-BuildPhase 'desktop'
    & cargo build -p yichen-desktop --release --features $desktopFeatures --locked --offline
    if ($LASTEXITCODE -ne 0) {
        throw "Desktop release build failed"
    }
}

if (-not $SkipMaintenanceBuild) {
    Write-BuildPhase 'maintenance'
    & cargo build -p yichen-maintenance --bin yichen-updater --release --locked --offline
    if ($LASTEXITCODE -ne 0) { throw "Independent version maintenance helper build failed" }
}

if (-not $SkipDataChartBuild) {
    Write-BuildPhase 'data-chart'
    & cargo build -p yichen-data-chart-renderer --bin yichen-data-chart-renderer --release --locked --offline
    if ($LASTEXITCODE -ne 0) { throw "Independent data chart renderer build failed" }
}

Write-BuildPhase 'file-worker'
& (Join-Path $projectRoot "tools\runtime\prepare-file-worker.ps1") -Profile release -PackageVersion $ReleaseVersion -SkipBuild:$SkipFileWorkerBuild
if ($LASTEXITCODE -ne 0) { throw "Production file worker staging failed." }

if (-not $SkipSidecarBuild) {
    Write-BuildPhase 'beichen-sidecar'
    $global:LASTEXITCODE = 0
    & (Join-Path $projectRoot "tools\sidecar\build-beichen-sidecar.ps1")
    $beichenBuildExitCode = $global:LASTEXITCODE
    if ($beichenBuildExitCode -ne 0) {
        throw "Beichen sidecar build failed with exit code $beichenBuildExitCode"
    }
    $global:LASTEXITCODE = 0
    Write-BuildPhase 'workbench-sidecar'
    $localRuntimeLayout = if ($DependencyCatalogSchemaVersion -eq '2') { 'external' } else { 'bundled' }
    & (Join-Path $projectRoot "tools\sidecar\build-llm-workbench-sidecar.ps1") -LocalRuntimeLayout $localRuntimeLayout
    $workbenchBuildExitCode = $global:LASTEXITCODE
    if ($workbenchBuildExitCode -ne 0) {
        throw "LLM workbench sidecar build failed with exit code $workbenchBuildExitCode"
    }
}

$desktopExecutable = Join-Path $projectRoot "target\release\yichen-desktop.exe"
$maintenanceExecutable = Join-Path $projectRoot "target\release\yichen-updater.exe"
$dataChartExecutable = Join-Path $projectRoot "target\release\yichen-data-chart-renderer.exe"
$fileWorkerBundle = Join-Path $projectRoot "target\release\runtime\file-worker"
$sidecarBundle = Join-Path $projectRoot "build\runtime\beichen-sidecar"
$sidecarManifest = Join-Path $projectRoot "build\runtime\beichen-sidecar-manifest.json"
$workbenchBundle = Join-Path $projectRoot "build\runtime\llm-workbench-sidecar"
$workbenchManifest = Join-Path $projectRoot "build\runtime\llm-workbench-sidecar-manifest.json"
foreach ($requiredSource in @($desktopExecutable, $maintenanceExecutable, $dataChartExecutable, $fileWorkerBundle, $sidecarBundle, $sidecarManifest, $workbenchBundle, $workbenchManifest)) {
    if (-not (Test-Path -LiteralPath $requiredSource)) {
        throw "Required release source is unavailable: $requiredSource"
    }
}

$global:LASTEXITCODE = 0
& (Join-Path $projectRoot "tools\verify\check-windows-executable.ps1") -ExecutablePath $desktopExecutable
$executableExitCode = $global:LASTEXITCODE
if ($executableExitCode -ne 0) {
    throw "Desktop release executable validation failed with exit code $executableExitCode"
}

Write-BuildPhase 'candidate-staging'
& (Join-Path $PSScriptRoot "release-target-safety.ps1") `
    -TargetRoot $candidateRoot `
    -Remove `
    -AllowEmbeddedDependencyData
New-Item -ItemType Directory -Path $candidateRoot -Force | Out-Null
$runtimeRoot = Join-Path $candidateRoot "runtime"
New-Item -ItemType Directory -Path $runtimeRoot -Force | Out-Null

[System.IO.File]::Copy($webview2SelectionPath, (Join-Path $runtimeRoot 'webview2-selection.json'), $false)
if ($webview2Bundled) {
    $global:LASTEXITCODE = 0
    & (Join-Path $PSScriptRoot 'stage-windows-webview2-runtime.ps1') `
        -ArchivePath $WebView2Archive -CandidateRoot $candidateRoot -SourcePinPath $webview2PinPath -SourceDirectory $WebView2SourceDirectory
    if ($global:LASTEXITCODE -ne 0) {
        throw 'The complete selected bundled WebView2 runtime could not be staged.'
    }
}

$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot 'stage-windows-data-chart-runtime.ps1') -CandidateRoot $candidateRoot
if ($global:LASTEXITCODE -ne 0) {
    throw 'The pinned independent data chart runtime could not be staged.'
}

$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot 'stage-windows-media-runtime.ps1') -CandidateRoot $candidateRoot -PackageProfile $PackageProfile
if ($global:LASTEXITCODE -ne 0) {
    throw 'The pinned internal-testing media runtime could not be staged.'
}

$candidateExecutable = Join-Path $candidateRoot "yichen.exe"
Copy-Item -LiteralPath $desktopExecutable -Destination $candidateExecutable -Force
$maintenanceRoot = Join-Path $runtimeRoot "maintenance"
New-Item -ItemType Directory -Path $maintenanceRoot -Force | Out-Null
Copy-Item -LiteralPath $maintenanceExecutable -Destination (Join-Path $maintenanceRoot "yichen-updater.exe") -Force
& (Join-Path $PSScriptRoot "stage-managed-maintenance.ps1") -CandidateRoot $candidateRoot
Copy-Item -LiteralPath $fileWorkerBundle -Destination (Join-Path $runtimeRoot "file-worker") -Recurse -Force
Copy-Item -LiteralPath $sidecarBundle -Destination (Join-Path $runtimeRoot "beichen-sidecar") -Recurse -Force
Copy-Item -LiteralPath $sidecarManifest -Destination (Join-Path $runtimeRoot "beichen-sidecar-manifest.json") -Force
foreach ($nativeStage in $nativeStages) {
    Write-BuildPhase "native-$($nativeStage.kind)-staging"
    $nativeSource = if ([System.IO.Path]::IsPathRooted($nativeStage.source)) {
        [System.IO.Path]::GetFullPath($nativeStage.source)
    } else {
        [System.IO.Path]::GetFullPath((Join-Path $projectRoot $nativeStage.source))
    }
    $nativeResourceRoot = Join-Path $runtimeRoot "beichen-sidecar\_internal"
    $global:LASTEXITCODE = 0
    & (Join-Path $PSScriptRoot "stage-windows-sovits-native-files.ps1") `
        -Kind $nativeStage.kind -SourceRoot $nativeSource -ResourceRoot $nativeResourceRoot `
        -LocalOnly:$SoVitsNativeAssetsLocalOnly -ProgramOnly:$nativeStage.program_only
    $nativeAssetStagingExitCode = $global:LASTEXITCODE
    if ($nativeAssetStagingExitCode -ne 0) {
        throw "Windows native SoVITS asset staging failed with exit code $nativeAssetStagingExitCode"
    }

    # The strict stager already verified every payload while copying it once into the candidate.
    . (Join-Path $projectRoot "tools\powershell\file-hash.ps1")
    $nativeRelativeRoot = $nativeStage.relative_root
    $nativeManifestName = $nativeStage.manifest_name
    $nativeManifestPath = Join-Path (Join-Path $runtimeRoot "beichen-sidecar") "$nativeRelativeRoot/$nativeManifestName"
    $nativeManifest = Get-Content -LiteralPath $nativeManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $candidateSidecarManifestPath = Join-Path $runtimeRoot "beichen-sidecar-manifest.json"
    $candidateSidecarManifest = Get-Content -LiteralPath $candidateSidecarManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($candidateSidecarManifest.schema_version -ne 1 -or $candidateSidecarManifest.runtime_id -ne "beichen-sidecar") {
        throw "Native SoVITS assets require the standard Beichen sidecar manifest."
    }
    $nativeEntries = @(foreach ($entry in $nativeManifest.files) {
        if ($nativeStage.program_only -and -not (Test-NativeSovitsProgramPath ([string]$entry.path))) { continue }
        [ordered]@{
            path = "$nativeRelativeRoot/$($entry.path)"
            length = [long]$entry.length
            sha256 = [string]$entry.sha256
        }
    })
    $nativeEntries += [ordered]@{
        path = "$nativeRelativeRoot/$nativeManifestName"
        length = (Get-Item -LiteralPath $nativeManifestPath).Length
        sha256 = Get-Sha256Hex -LiteralPath $nativeManifestPath
    }
    $completeEntries = @($candidateSidecarManifest.files) + $nativeEntries
    $manifestPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $completeEntries) {
        if (-not $manifestPaths.Add([string]$entry.path)) {
            throw "Native SoVITS assets conflict with the Beichen sidecar manifest: $($entry.path)"
        }
    }
    $candidateSidecarManifest.files = @($completeEntries | Sort-Object path)
    $candidateSidecarManifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $candidateSidecarManifestPath -Encoding utf8
}
Copy-Item -LiteralPath $workbenchBundle -Destination (Join-Path $runtimeRoot "llm-workbench-sidecar") -Recurse -Force
Copy-Item -LiteralPath $workbenchManifest -Destination (Join-Path $runtimeRoot "llm-workbench-sidecar-manifest.json") -Force
$global:LASTEXITCODE = 0
& (Join-Path $PSScriptRoot "stage-windows-ocr-runtime.ps1") -CandidateRoot $candidateRoot -SourceRoot $OcrRuntimeSourceRoot
$ocrRuntimeStagingExitCode = $global:LASTEXITCODE
if ($ocrRuntimeStagingExitCode -ne 0) {
    throw "Windows OCR runtime staging failed with exit code $ocrRuntimeStagingExitCode"
}
if (Test-Path -LiteralPath (Join-Path $projectRoot "tool_packages")) {
    Copy-Item -LiteralPath (Join-Path $projectRoot "tool_packages") -Destination (Join-Path $candidateRoot "tool_packages") -Recurse -Force
}

$global:LASTEXITCODE = 0
if ($PackageProfile -eq "official" -or $IncludeModelAssets) {
    & (Join-Path $PSScriptRoot "stage-windows-model-assets.ps1") `
        -Profile $modelAssetProfile `
        -CandidateRoot $candidateRoot `
        -ReuseRoot $ModelAssetRoot
    $modelStagingExitCode = $global:LASTEXITCODE
    if ($modelStagingExitCode -ne 0) {
        throw "Windows model asset staging failed with exit code $modelStagingExitCode"
    }
}

$global:LASTEXITCODE = 0
Write-BuildPhase 'postgresql-staging'
& (Join-Path $projectRoot "tools\runtime\stage-postgresql.ps1") `
    -ReleaseRoot $candidateRoot `
    -AllowEmbeddedDependencyData
$postgresStagingExitCode = $global:LASTEXITCODE
if ($postgresStagingExitCode -ne 0) {
    throw "PostgreSQL runtime staging failed with exit code $postgresStagingExitCode"
}

$requiredPaths = @(
    $candidateExecutable,
    (Join-Path $runtimeRoot 'webview2-selection.json'),
    (Join-Path $runtimeRoot 'data-chart/node/node.exe'),
    (Join-Path $runtimeRoot 'data-chart/node/LICENSE'),
    (Join-Path $runtimeRoot 'data-chart/yichen-data-chart-renderer.exe'),
    (Join-Path $runtimeRoot 'data-chart/runtime-selection.json'),
    (Join-Path $runtimeRoot 'data-chart-runtime-manifest.json'),
    (Join-Path $candidateRoot 'dependency-sources/node-windows-x86_64.json'),
    (Join-Path $runtimeRoot 'media/manifest.json'),
    (Join-Path $runtimeRoot 'media-runtime-manifest.json'),
    (Join-Path $runtimeRoot 'media/ffmpeg.exe'),
    (Join-Path $runtimeRoot 'media/ffprobe.exe'),
    (Join-Path $runtimeRoot 'media/yt-dlp.exe'),
    (Join-Path $runtimeRoot 'media/avcodec-63.dll'),
    (Join-Path $runtimeRoot 'media/avdevice-63.dll'),
    (Join-Path $runtimeRoot 'media/avfilter-12.dll'),
    (Join-Path $runtimeRoot 'media/avformat-63.dll'),
    (Join-Path $runtimeRoot 'media/avutil-61.dll'),
    (Join-Path $runtimeRoot 'media/swresample-7.dll'),
    (Join-Path $runtimeRoot 'media/swscale-10.dll'),
    (Join-Path $runtimeRoot 'media/notices/LICENSE.txt'),
    (Join-Path $runtimeRoot 'media/notices/yt-dlp-LICENSE'),
    (Join-Path $runtimeRoot 'media/notices/yt-dlp-THIRD_PARTY_LICENSES.txt'),
    (Join-Path $runtimeRoot "maintenance\yichen-updater.exe"),
    (Join-Path $runtimeRoot "file-worker\yichen-file-worker.exe"),
    (Join-Path $runtimeRoot "file-worker\file-worker-manifest.json"),
    (Join-Path $runtimeRoot "beichen-sidecar\beichen-sidecar.exe"),
    (Join-Path $runtimeRoot "beichen-sidecar\_internal"),
    (Join-Path $runtimeRoot "llm-workbench-sidecar\llm-workbench-sidecar.exe"),
    (Join-Path $runtimeRoot "llm-workbench-sidecar\_internal"),
    (Join-Path $runtimeRoot "llm-workbench-sidecar\_internal\base_library.zip"),
    (Join-Path $runtimeRoot "llm-workbench-sidecar\_internal\python313.dll"),
    (Join-Path $runtimeRoot "llm-workbench-sidecar\_internal\tool_packages\browser.service\manifest.json"),
    (Join-Path $runtimeRoot "llm-workbench-sidecar\_internal\tool_packages\beichen.target\manifest.json"),
    (Join-Path $runtimeRoot "llm-workbench-sidecar\_internal\tool_packages\resource_index.structure\manifest.json"),
    (Join-Path $runtimeRoot "ocr-runtime\python-runtime"),
    (Join-Path $runtimeRoot "ocr-runtime\assets\fonts\font-manifest.json"),
    (Join-Path $runtimeRoot "ocr-runtime-manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage1\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage1\versions\4\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage1\versions\3\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage1\versions\2\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage1\versions\1\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage2\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage2\versions\5\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage3\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage3\versions\2\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\resource_index.stage3\versions\1\manifest.json"),
    (Join-Path $candidateRoot "tool_packages\browser.service\manifest.json"),
    (Join-Path $runtimeRoot "postgresql\bin\postgres.exe"),
    (Join-Path $runtimeRoot "postgresql\bin\initdb.exe")
)
foreach ($requiredPath in $requiredPaths) {
    if (-not (Test-Path -LiteralPath $requiredPath)) {
        throw "Windows test candidate is incomplete: $requiredPath"
    }
}

& (Join-Path $PSScriptRoot "assert-resource-tool-package-compatibility.ps1") `
    -ToolPackageRoot (Join-Path $candidateRoot "tool_packages")

if ((Test-Path -LiteralPath (Join-Path $candidateRoot "data")) -or
    (Test-Path -LiteralPath (Join-Path $candidateRoot "resource-data"))) {
    throw "Windows test candidate must not contain pre-created personal data or user resources"
}

$productName = ([string][char]0x6613) + ([string][char]0x8fb0)
$releaseManifest = [ordered]@{
    schema_version = 1
    product = $productName
    version = $ReleaseVersion
    platform = "windows-x86_64"
    executable = "yichen.exe"
    runtime_directories = @("runtime/file-worker", "runtime/beichen-sidecar", "runtime/llm-workbench-sidecar", "runtime/ocr-runtime", "runtime/postgresql", "runtime/data-chart", "runtime/media")
    data_directory = "data"
    distribution = if ($PackageProfile -in @("official", "internal")) { "portable-release" } else { "portable-test-candidate" }
    package_profile = $PackageProfile
    model_assets = if ($PackageProfile -eq "official" -or $IncludeModelAssets) { "embedded" } else { "not-staged" }
    temporary_auth_bypass_capable = [bool]$TemporaryAuthBypassCapable
}
if ($webview2Bundled) {
    $releaseManifest.runtime_directories += 'runtime/webview2'
}
if ($PackageProfile -eq 'internal') {
    $releaseManifest.release_channel = 'internal'
    $releaseManifest.release_role = $InternalReleaseRole
    Copy-Item -LiteralPath $sourceSnapshot -Destination (Join-Path $candidateRoot 'release-source-inputs.json')
}
$manifestPath = Join-Path $candidateRoot "yichen-release-manifest.json"
$manifestJson = ($releaseManifest | ConvertTo-Json -Depth 4) + [Environment]::NewLine
$utf8WithoutBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($manifestPath, $manifestJson, $utf8WithoutBom)
if ($TemporaryAuthBypassCapable) {
    $localTestMarker = @(
        "YiChen portable test candidate"
        "Executable: yichen.exe"
        "Local data: data\"
        "Temporary authentication: enabled"
    ) -join [Environment]::NewLine
    [System.IO.File]::WriteAllText(
        (Join-Path $candidateRoot "LOCAL-TEST.txt"),
        $localTestMarker + [Environment]::NewLine,
        $utf8WithoutBom
    )
}

Copy-Item -LiteralPath (Join-Path $PSScriptRoot "README-PORTABLE.txt") -Destination (Join-Path $candidateRoot "README.txt") -Force
if ($PackageProfile -eq 'internal') {
    $readme = if ($externalSoVitsEnvironment) { 'README-INTERNAL-MANAGED.txt' } else { 'README-INTERNAL.txt' }
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $readme) -Destination (Join-Path $candidateRoot 'README.txt') -Force
}
Copy-Item -LiteralPath (Join-Path $projectRoot "assets\help\deps.txt") -Destination (Join-Path $candidateRoot "README-DEPENDENCIES.txt") -Force
Copy-Item -LiteralPath (Join-Path $projectRoot "assets\help\connect.txt") -Destination (Join-Path $candidateRoot "README-INTERCONNECT-GUIDE.txt") -Force
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "README-INTERCONNECT-TEST.txt") -Destination (Join-Path $candidateRoot "README-INTERCONNECT-TEST.txt") -Force
$pixelRoomGuideRoot = Join-Path $projectRoot "apps\yichen-desktop-ui\src\modules\pixel-room\scene\docs"
if (Test-Path -LiteralPath $pixelRoomGuideRoot -PathType Container) {
    $guideDestination = Join-Path $candidateRoot "docs\pixel-room"
    New-Item -ItemType Directory -Path $guideDestination -Force | Out-Null
    Copy-Item -Path (Join-Path $pixelRoomGuideRoot "*.md") -Destination $guideDestination -Force
}
if (-not $TemporaryAuthBypassCapable) {
    Write-BuildPhase 'catalog-and-seal'
    & python (Join-Path $PSScriptRoot "generate-dependency-catalog.py") --resource-root $candidateRoot --schema-version $DependencyCatalogSchemaVersion
    if ($LASTEXITCODE -ne 0) { throw "Windows candidate dependency catalog generation failed" }
    $env:YICHEN_RELEASE_BUILT_AT_UTC = [DateTime]::UtcNow.ToString("o")
    if ($PackageProfile -eq 'internal') {
        & python (Join-Path $PSScriptRoot 'release_source_inputs.py') --check $sourceSnapshot @sourceExportArgs
        if ($LASTEXITCODE -ne 0) { throw 'First-party source changed during the build; preserve this attempt, do not seal it.' }
        $env:YICHEN_RELEASE_SOURCE_REVISION = (Get-Content -LiteralPath $sourceSnapshot -Raw | ConvertFrom-Json).source_revision
        if ($ValidatedFromBuildIds.Count -gt 0) { $env:YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS = $ValidatedFromBuildIds -join ',' }
    } else {
        $env:YICHEN_RELEASE_SOURCE_REVISION = (& git -C $projectRoot rev-parse HEAD)
    }
    $previousStartupProtocol = [Environment]::GetEnvironmentVariable('YICHEN_RELEASE_STARTUP_PROTOCOL', 'Process')
    try {
        $env:YICHEN_RELEASE_STARTUP_PROTOCOL = $DependencyCatalogSchemaVersion
        & $maintenanceExecutable seal $candidateRoot
        if ($LASTEXITCODE -ne 0) { throw "Windows candidate program manifest sealing failed" }
    } finally {
        [Environment]::SetEnvironmentVariable('YICHEN_RELEASE_STARTUP_PROTOCOL', $previousStartupProtocol, 'Process')
        Remove-Item Env:YICHEN_RELEASE_BUILT_AT_UTC -ErrorAction SilentlyContinue
        Remove-Item Env:YICHEN_RELEASE_SOURCE_REVISION -ErrorAction SilentlyContinue
        if ($PackageProfile -eq 'internal') { Remove-Item Env:YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS -ErrorAction SilentlyContinue }
    }
}

Write-Output "Windows test candidate staged at $candidateRoot"
Write-BuildPhase 'complete'
