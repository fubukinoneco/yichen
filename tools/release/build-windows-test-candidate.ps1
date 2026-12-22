[CmdletBinding()]
param(
    [string]$OutputRoot = "build\yichen-v0.1.0-windows-x64",
    [string]$NodeHome = "var\build-tools\node-v24.22.1-win-x64",
    [string]$WebView2Archive,
    [string]$WebView2SourceDirectory,
    [string]$WindowsCommandSandboxSource,
    [string]$WindowsCommandPythonArchive,
    [string]$WindowsCommandJavaArchive,
    [switch]$OmitCommandJava,
    [string]$WindowsPowerShellArchive,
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
    [string]$SoVitsPublisherWheelhouse,
    [string]$NoteConversionWheelhouse,
    [string]$SourceExportReceipt,
    [string]$SourceExportSha256,
    [string]$MaintenanceGateReceipt,
    [string]$ForwardCodecReviewRoot,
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
function Assert-CargoReleaseExecutable([string[]]$Messages, [string]$Expected) {
    $name = [IO.Path]::GetFileNameWithoutExtension($Expected)
    $matchesFound = 0
    foreach ($line in $Messages) {
        # Cargo's JSON stream may also contain stdout from external build tools.
        if ([string]::IsNullOrWhiteSpace($line) -or !$line.StartsWith('{')) { continue }
        try { $record = ConvertFrom-Json -AsHashtable -InputObject $line -ErrorAction Stop }
        catch [System.ArgumentException] { continue }
        if ($record['reason'] -cne 'compiler-artifact' -or $record.target.name -cne $name -or
            $record.target.kind -notcontains 'bin' -or !$record.executable) { continue }
        $path = [string]$record.executable
        if ($path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            $path = '\\' + $path.Substring(8)
        } elseif ($path.StartsWith('\\?\')) {
            $path = $path.Substring(4)
        }
        if (![IO.Path]::IsPathFullyQualified($path) -or [IO.Path]::GetFullPath($path) -ine $Expected) {
            throw "Cargo reported a different executable than the candidate stages: $name"
        }
        $matchesFound++
    }
    if ($matchesFound -ne 1) { throw "Expected one Cargo executable for $name; got $matchesFound." }
}
Write-BuildPhase 'preflight'
if ($PackageProfile -ne "test" -and $TemporaryAuthBypassCapable) {
    throw "Official Windows candidates forbid temporary authentication capability."
}
if ($PackageProfile -eq 'official') {
    throw 'The legacy official profile is not the sealed v2 recipe. For 0.2.1 use -PackageProfile internal -InternalReleaseRole update.'
}
if ($DependencyCatalogSchemaVersion -eq '2' -and $TemporaryAuthBypassCapable) {
    throw 'Dependency catalog v2 requires a sealed normal-auth candidate.'
}
$hasSoVitsNativeAssets = -not [string]::IsNullOrWhiteSpace($SoVitsNativeAssetSourceRoot)
$hasSoVitsNativeRuntime = -not [string]::IsNullOrWhiteSpace($SoVitsNativeRuntimeSourceRoot)
$externalSoVitsEnvironment = $DependencyCatalogSchemaVersion -eq '2'
$bundleCommandSandbox = $PackageProfile -eq 'internal' -and $DependencyCatalogSchemaVersion -eq '2'
if ($OmitCommandJava -and (-not $bundleCommandSandbox -or $PSBoundParameters.ContainsKey('WindowsCommandJavaArchive'))) {
    throw '-OmitCommandJava requires internal v2 and cannot be combined with -WindowsCommandJavaArchive.'
}
$bundleCommandJava = $bundleCommandSandbox -and -not $OmitCommandJava
if (-not $bundleCommandSandbox -and ($PSBoundParameters.ContainsKey('WindowsCommandSandboxSource') -or
        $PSBoundParameters.ContainsKey('WindowsCommandPythonArchive') -or
        $PSBoundParameters.ContainsKey('WindowsCommandJavaArchive'))) {
    throw 'The bundled Windows command sandbox requires the sealed internal v2 recipe.'
}
if ([bool]$SourceExportReceipt -ne [bool]$SourceExportSha256 -or
    ($SourceExportReceipt -and (-not $externalSoVitsEnvironment -or $PackageProfile -ne 'internal'))) {
    throw 'A source export receipt and SHA-256 are accepted together for internal v2 builds only.'
}
$sourceExportArgs = @()
if ($SourceExportReceipt) { $sourceExportArgs = @('--source-export-receipt', $SourceExportReceipt, '--source-export-sha256', $SourceExportSha256) }
$requiresMaintenanceGate = $PackageProfile -eq 'internal' -and $externalSoVitsEnvironment
if ($requiresMaintenanceGate -ne (-not [string]::IsNullOrWhiteSpace($MaintenanceGateReceipt))) {
    throw 'Internal v2 candidates require -MaintenanceGateReceipt from verify_internal_maintenance.py --execute-v2 for these source inputs.'
}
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
. (Join-Path $PSScriptRoot 'windows-release-policy.ps1')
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
$requiresWindows11 = Test-Windows11Release $ReleaseVersion
$bundledWindowsDelivery = Test-BundledWindowsRelease $ReleaseVersion
$useFurnaceLlvmOpenMp = $bundledWindowsDelivery -and $PackageProfile -ceq 'internal' -and
    $InternalReleaseRole -cin @('baseline', 'update') -and $DependencyCatalogSchemaVersion -ceq '2'
if ($useFurnaceLlvmOpenMp) {
    if ($SoVitsNativeAssetsLocalOnly) {
        throw 'The sealed Windows recipe requires the reviewed bundled SoVITS model source.'
    }
    & python -B (Join-Path $PSScriptRoot 'stage-furnace-openmp.py') --check-source
    if ($LASTEXITCODE -ne 0) { throw 'The exact reviewed LLVM OpenMP DLL and notices are required for the bundled Furnace.' }
}
if ($ReleaseVersion -match '^0\.2\.6(?:$|[-+])' -and $PackageProfile -ne 'test') {
    $localPolicy = Get-Content -LiteralPath (Join-Path $projectRoot 'architecture/windows_local_setup_0_2_6.json') -Raw | ConvertFrom-Json
    $localSources = @($localPolicy.predecessors | ForEach-Object { [string]$_.build_id })
    if ($ReleaseVersion -cne '0.2.6' -or $PackageProfile -cne 'internal' -or $InternalReleaseRole -cne 'update' -or
        -not $requiresMaintenanceGate -or -not $ForwardCodecReviewRoot -or $localPolicy.target_version -cne $ReleaseVersion -or
        $localPolicy.target_support_sha256 -cnotmatch '^[0-9a-f]{64}$' -or $localSources.Count -ne 2 -or
        $ValidatedFromBuildIds.Count -ne 2 -or @($localSources | Where-Object { $_ -cnotin $ValidatedFromBuildIds }).Count) {
        throw '0.2.6 requires the complete local Setup gate, both pinned Q1/A25 predecessors and their independent owner reviews.'
    }
} elseif ($ReleaseVersion -match '^0\.2\.0(?:$|[-+])' -and $PackageProfile -ne 'test') {
    if ($ReleaseVersion -cne '0.2.0' -or $PackageProfile -cne 'internal' -or $InternalReleaseRole -cne 'update' -or
        -not $requiresMaintenanceGate -or $PSBoundParameters.ContainsKey('ValidatedFromBuildIds')) {
        throw 'The formal 0.2.0 candidate requires the reviewed internal v2 update, with no override of its predecessors.'
    }
    $formalSources = & python -B (Join-Path $PSScriptRoot 'formal_upgrade_policy.py')
    if ($LASTEXITCODE -ne 0) { throw 'A complete, exact source and owner review is required for 0.2.0.' }
    $ValidatedFromBuildIds = @($formalSources | ConvertFrom-Json)
} elseif ($PackageProfile -eq 'internal' -and $InternalReleaseRole -eq 'update') {
    $review = Get-Content -LiteralPath (Join-Path $projectRoot 'architecture/reviewed_short_slot_upgrade_sources.json') -Raw -Encoding UTF8 | ConvertFrom-Json -AsHashtable
    if ($review.schema_version -ne 1 -or $review.target_version -cnotmatch '^\d+\.\d+\.\d+$' -or $review.sources.Count -lt 1 -or $review.sources.Count -gt 100) {
        throw 'Reviewed short-slot upgrade source catalog is invalid.'
    }
    if ($ReleaseVersion -ceq $review.target_version) {
        if (-not $requiresMaintenanceGate -or $PSBoundParameters.ContainsKey('ValidatedFromBuildIds')) {
            throw 'The reviewed short-slot target requires an internal v2 update using the complete reviewed source catalog; omit ValidatedFromBuildIds.'
        }
        $ValidatedFromBuildIds = @($review.sources | ForEach-Object { [string]$_.build_id })
    }
}
$managedLockPath = Join-Path $projectRoot 'assets/maintenance/dependencies.json'
$managedLock = Get-Content -LiteralPath $managedLockPath -Raw -Encoding UTF8 | ConvertFrom-Json -AsHashtable
$requiresWheelhouse = @($managedLock.families.wheels | Where-Object { $_.artifact['bundled'] -eq $true }).Count -gt 0
$managedStageArgs = @{}
if ($requiresWheelhouse -ne (-not [string]::IsNullOrWhiteSpace($SoVitsPublisherWheelhouse))) {
    throw 'Supply -SoVitsPublisherWheelhouse only for an admitted lock with reviewed bundled SoVITS wheels.'
}
if ($requiresWheelhouse) {
    $managedStageArgs.SoVitsPublisherWheelhouse = [IO.Path]::GetFullPath($SoVitsPublisherWheelhouse, $projectRoot)
    if (-not (Test-Path -LiteralPath $managedStageArgs.SoVitsPublisherWheelhouse -PathType Container)) {
        throw 'The explicit SoVITS publisher wheelhouse is missing.'
    }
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
if ($bundleCommandSandbox) {
    if ([string]::IsNullOrWhiteSpace($WindowsCommandSandboxSource)) {
        $WindowsCommandSandboxSource = 'var/build-tools/windows-command-sandbox/codex-app-server-x86_64-pc-windows-msvc.exe'
    }
    $WindowsCommandSandboxSource = [IO.Path]::GetFullPath($WindowsCommandSandboxSource, $projectRoot)
    if (-not (Test-Path -LiteralPath $WindowsCommandSandboxSource -PathType Leaf)) {
        throw 'The pinned standalone Windows command sandbox source is missing. Prepare the exact reviewed App Server executable; an installed Codex does not qualify.'
    }
    if ([string]::IsNullOrWhiteSpace($WindowsCommandPythonArchive)) {
        $toolsPin = Get-Content -Raw -LiteralPath (Join-Path $projectRoot 'architecture/windows_command_tools_runtime.json') | ConvertFrom-Json
        $WindowsCommandPythonArchive = 'var/build-tools/windows-command-tools/' + (Split-Path -Leaf $toolsPin.archive.path)
    }
    $WindowsCommandPythonArchive = [IO.Path]::GetFullPath($WindowsCommandPythonArchive, $projectRoot)
    if (-not (Test-Path -LiteralPath $WindowsCommandPythonArchive -PathType Leaf)) {
        throw 'The pinned CPython Windows embeddable archive is missing. Prepare the exact cached ZIP before building; installed Python does not qualify.'
    }
}
if ($bundleCommandJava) {
    $javaPin = Get-Content -Raw -LiteralPath (Join-Path $projectRoot 'architecture/windows_command_java_runtime.json') | ConvertFrom-Json
    $javaName = Split-Path -Leaf $javaPin.archive.path
    if ([string]::IsNullOrWhiteSpace($WindowsCommandJavaArchive)) {
        $WindowsCommandJavaArchive = 'var/build-tools/windows-command-tools/' + $javaName
    }
    $WindowsCommandJavaArchive = [IO.Path]::GetFullPath($WindowsCommandJavaArchive, $projectRoot)
    if (-not (Test-Path -LiteralPath $WindowsCommandJavaArchive -PathType Leaf)) {
        throw 'The pinned Temurin Windows x64 JDK archive is missing. Prepare the exact cached ZIP before building; installed Java does not qualify.'
    }
    $javaSource = Get-Item -LiteralPath $WindowsCommandJavaArchive -Force
    if ($javaSource.Name -cne $javaName -or $javaSource.Length -ne $javaPin.archive.size_bytes -or
        ($javaSource.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw 'The prepared Temurin JDK archive is not the pinned Windows x64 source.'
    }
}
if ([string]::IsNullOrWhiteSpace($WindowsPowerShellArchive)) {
    $powerShellPin = Get-Content -Raw -LiteralPath (Join-Path $projectRoot 'architecture/windows_powershell_runtime.json') | ConvertFrom-Json
    $WindowsPowerShellArchive = 'var/build-tools/powershell/' + (Split-Path -Leaf $powerShellPin.archive.path)
}
$WindowsPowerShellArchive = [IO.Path]::GetFullPath($WindowsPowerShellArchive, $projectRoot)
if (-not (Test-Path -LiteralPath $WindowsPowerShellArchive -PathType Leaf)) {
    throw 'The pinned official PowerShell 7 Windows x64 ZIP is required. Prepare the archive in the build cache; an installed pwsh does not qualify.'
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
    } else {
        if (-not [string]::IsNullOrWhiteSpace($WebView2SourceDirectory)) {
            throw 'A Fixed WebView2 selection must not import a preview browser directory.'
        }
        if ($webview2Pin.archive_format -cne 'cab' -or
            $webview2Pin.archive_source -cne ('var/build-tools/webview2/' + $webview2Pin.archive_file) -or
            $webview2Pin.release_notice -cne 'docs/third-party/webview2/NOTICE.txt') {
            throw 'The Fixed WebView2 source must identify its pinned x64 CAB, project cache and packaged notice.'
        }
    }
    if ([string]::IsNullOrWhiteSpace($WebView2Archive)) {
        $WebView2Archive = Join-Path $projectRoot $webview2Pin.archive_source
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
        -LocalOnly:$SoVitsNativeAssetsLocalOnly -ProgramOnly:$nativeStage.program_only -ReleaseVersion $ReleaseVersion
    if ($global:LASTEXITCODE -ne 0) { throw 'Native SoVITS manifest contract preflight failed.' }
}

if (-not $SkipSidecarBuild) {
    if ([string]::IsNullOrWhiteSpace($NoteConversionWheelhouse)) {
        if ($requiresMaintenanceGate) {
            throw 'Internal v2 candidates require an explicit -NoteConversionWheelhouse.'
        }
        $NoteConversionWheelhouse = 'var/build-tools/note-conversion-wheels'
    }
    $NoteConversionWheelhouse = [IO.Path]::GetFullPath($NoteConversionWheelhouse, $projectRoot)
    & python -I -B (Join-Path $projectRoot 'tools/sidecar/note_conversion_wheels.py') check-shape `
        --wheelhouse $NoteConversionWheelhouse
    if ($LASTEXITCODE -ne 0) { throw 'The offline Beichen note conversion wheelhouse is incomplete or invalid.' }
}

$sourceSnapshot = $null
if ($PackageProfile -eq 'internal') {
    if (Test-Path -LiteralPath $candidateRoot) { throw 'Internal release candidates are create-only.' }
    $sourceSnapshot = $candidateRoot + '.source-inputs.json'
    & python (Join-Path $PSScriptRoot 'release_source_inputs.py') --output $sourceSnapshot @sourceExportArgs
    if ($LASTEXITCODE -ne 0) { throw 'Cannot freeze first-party source inputs.' }
    if ($requiresMaintenanceGate) {
        Write-BuildPhase 'maintenance-gate'
        & python -E -s -B (Join-Path $PSScriptRoot 'verify_internal_maintenance.py') `
            --check-receipt $MaintenanceGateReceipt --source-inputs $sourceSnapshot
        if ($LASTEXITCODE -ne 0) { throw 'The internal v2 maintenance gate did not pass for the frozen source inputs.' }
    }
}

if (-not $SkipFrontendBuild) {
    Write-BuildPhase 'frontend'
    & npm.cmd run frontend:build
    if ($LASTEXITCODE -ne 0) {
        throw "Frontend build failed"
    }
}

$cargoTargetRoot = Join-Path $projectRoot 'target'
$releaseBinRoot = Join-Path $cargoTargetRoot 'release'
$desktopExecutable = Join-Path $releaseBinRoot "yichen-desktop.exe"
$maintenanceExecutable = Join-Path $releaseBinRoot "yichen-updater.exe"
$dataChartExecutable = Join-Path $releaseBinRoot "yichen-data-chart-renderer.exe"
$desktopFeatures = if ($TemporaryAuthBypassCapable) {
    "custom-protocol,temporary-auth-bypass"
} else {
    "custom-protocol"
}
if (-not $SkipDesktopBuild) {
    Write-BuildPhase 'desktop'
    $artifacts = & cargo build -p yichen-desktop --release --features $desktopFeatures --locked --offline --target-dir $cargoTargetRoot --message-format=json-render-diagnostics
    if ($LASTEXITCODE -ne 0) {
        throw "Desktop release build failed"
    }
    Assert-CargoReleaseExecutable $artifacts $desktopExecutable
}

if (-not $SkipMaintenanceBuild) {
    Write-BuildPhase 'maintenance'
    $artifacts = & cargo build -p yichen-maintenance --bin yichen-updater --release --locked --offline --target-dir $cargoTargetRoot --message-format=json-render-diagnostics
    if ($LASTEXITCODE -ne 0) { throw "Independent version maintenance helper build failed" }
    Assert-CargoReleaseExecutable $artifacts $maintenanceExecutable
}

if (-not $SkipDataChartBuild) {
    Write-BuildPhase 'data-chart'
    $artifacts = & cargo build -p yichen-data-chart-renderer --bin yichen-data-chart-renderer --release --locked --offline --target-dir $cargoTargetRoot --message-format=json-render-diagnostics
    if ($LASTEXITCODE -ne 0) { throw "Independent data chart renderer build failed" }
    Assert-CargoReleaseExecutable $artifacts $dataChartExecutable
}

Write-BuildPhase 'file-worker'
& (Join-Path $projectRoot "tools\runtime\prepare-file-worker.ps1") -Profile release -PackageVersion $ReleaseVersion -SkipBuild:$SkipFileWorkerBuild
if ($LASTEXITCODE -ne 0) { throw "Production file worker staging failed." }

if (-not $SkipSidecarBuild) {
    Write-BuildPhase 'beichen-sidecar'
    $global:LASTEXITCODE = 0
    & (Join-Path $projectRoot "tools\sidecar\build-beichen-sidecar.ps1") -NoteConversionWheelhouse $NoteConversionWheelhouse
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

$fileWorkerBundle = Join-Path $releaseBinRoot "runtime\file-worker"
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
$stageTarget = if ($PackageProfile -eq 'internal') { @{ CreateOnly = $true } } else { @{ Remove = $true } }
& (Join-Path $PSScriptRoot "release-target-safety.ps1") `
    -TargetRoot $candidateRoot `
    @stageTarget `
    -AllowEmbeddedDependencyData
if ($PackageProfile -ne 'internal') { New-Item -ItemType Directory -Path $candidateRoot -Force | Out-Null }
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
& (Join-Path $PSScriptRoot 'stage-windows-media-runtime.ps1') -CandidateRoot $candidateRoot -PackageProfile $PackageProfile -ReleaseVersion $ReleaseVersion
if ($global:LASTEXITCODE -ne 0) {
    throw 'The locally prepared media payload could not be staged.'
}
if ($bundledWindowsDelivery) {
    $mediaNoticeRoot = Join-Path $candidateRoot 'docs/third-party/media'
    [void][IO.Directory]::CreateDirectory($mediaNoticeRoot)
    [IO.File]::Copy((Join-Path $PSScriptRoot 'NOTICE-MEDIA-021.txt'), (Join-Path $mediaNoticeRoot 'UPSTREAM-SOURCE.txt'), $false)
}
if ($bundleCommandSandbox) {
    & python -B (Join-Path $PSScriptRoot 'stage-windows-command-sandbox.py') `
        --candidate $candidateRoot --profile $PackageProfile --source $WindowsCommandSandboxSource
    if ($LASTEXITCODE -ne 0) {
        throw 'The pinned bundled Windows command sandbox could not be staged.'
    }
    & python -B (Join-Path $PSScriptRoot 'stage-windows-command-sandbox.py') `
        --candidate $candidateRoot --profile $PackageProfile --python-source $WindowsCommandPythonArchive
    if ($LASTEXITCODE -ne 0) {
        throw 'The pinned offline Windows command tools could not be staged.'
    }
}
if ($bundleCommandJava) {
    & python -B (Join-Path $PSScriptRoot 'stage-windows-command-sandbox.py') `
        --candidate $candidateRoot --profile $PackageProfile --java-source $WindowsCommandJavaArchive
    if ($LASTEXITCODE -ne 0) {
        throw 'The pinned offline Windows command JDK could not be staged.'
    }
}

& python -B (Join-Path $PSScriptRoot 'windows_powershell_assets.py') --candidate $candidateRoot --source $WindowsPowerShellArchive
if ($LASTEXITCODE -ne 0) { throw 'The pinned app-local PowerShell 7 could not be staged.' }

$candidateExecutable = Join-Path $candidateRoot "yichen.exe"
Copy-Item -LiteralPath $desktopExecutable -Destination $candidateExecutable -Force
$maintenanceRoot = Join-Path $runtimeRoot "maintenance"
New-Item -ItemType Directory -Path $maintenanceRoot -Force | Out-Null
Copy-Item -LiteralPath $maintenanceExecutable -Destination (Join-Path $maintenanceRoot "yichen-updater.exe") -Force
& (Join-Path $PSScriptRoot "stage-managed-maintenance.ps1") -CandidateRoot $candidateRoot @managedStageArgs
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
        -LocalOnly:$SoVitsNativeAssetsLocalOnly -ProgramOnly:$nativeStage.program_only -ReleaseVersion $ReleaseVersion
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
    runtime_directories = @("runtime/file-worker", "runtime/beichen-sidecar", "runtime/llm-workbench-sidecar", "runtime/ocr-runtime", "runtime/postgresql", "runtime/data-chart", "runtime/media", "runtime/powershell")
    data_directory = "data"
    distribution = if ($PackageProfile -in @("official", "internal")) { "portable-release" } else { "portable-test-candidate" }
    package_profile = $PackageProfile
    model_assets = if ($PackageProfile -eq "official" -or $IncludeModelAssets) { "embedded" } else { "not-staged" }
    temporary_auth_bypass_capable = [bool]$TemporaryAuthBypassCapable
}
if ($webview2Bundled) {
    $releaseManifest.runtime_directories += 'runtime/webview2'
}
if ($bundleCommandSandbox) {
    $releaseManifest.runtime_directories += @('runtime/windows-command-sandbox', 'runtime/windows-command-tools')
}
if ($bundleCommandJava) {
    $releaseManifest.runtime_directories += 'runtime/windows-command-java'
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

$readme = 'README-PORTABLE.txt'
if ($PackageProfile -eq 'internal') {
    $readme = if ($externalSoVitsEnvironment) { 'README-INTERNAL-MANAGED.txt' } else { 'README-INTERNAL.txt' }
}
$readmeSource = Join-Path $PSScriptRoot $readme
$readmeDestination = Join-Path $candidateRoot 'README.txt'
if ($requiresWindows11) {
    $requirement = "系统要求：Windows 11（x64）。不支持 Windows 10、Windows Server 或 ARM64。`r`n" +
        "Requires Windows 11 on x64 (AMD64). Windows 10, Windows Server and ARM64 are not supported.`r`n`r`n"
    if ($bundledWindowsDelivery -and $bundleCommandSandbox) {
        $requirement += "浏览器、命令工具、媒体工具均随程序附带，不需要另外下载安装。授权及源代码说明见 docs/third-party/。`r`n`r`n"
    }
    [IO.File]::WriteAllText($readmeDestination, $requirement + [IO.File]::ReadAllText($readmeSource), $utf8WithoutBom)
} else {
    Copy-Item -LiteralPath $readmeSource -Destination $readmeDestination -Force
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
    if ($externalSoVitsEnvironment -and $ReleaseVersion -match '^(\d+\.\d+\.\d+)(?:$|[-+])' -and
        [version]$Matches[1] -gt [version]'0.2.0') {
        & python -B (Join-Path $PSScriptRoot 'stage-builtin-model-assets.py') --candidate $candidateRoot
        if ($LASTEXITCODE -ne 0) { throw 'Windows builtin model inventory staging failed.' }
    }
    if ($useFurnaceLlvmOpenMp) {
        & python -B (Join-Path $PSScriptRoot 'stage-furnace-openmp.py') --candidate $candidateRoot
        if ($LASTEXITCODE -ne 0) { throw 'Windows Furnace OpenMP staging failed; do not seal this candidate.' }
    }
    $commandJavaCatalogArgs = @(if ($OmitCommandJava) { '--omit-command-java' })
    if ($DependencyCatalogSchemaVersion -eq '2' -and $ReleaseVersion -match '^(\d+\.\d+\.\d+)(?:$|[-+])' -and
        [version]$Matches[1] -ge [version]'0.2.3') {
        $sourceDir = Join-Path $candidateRoot 'dependency-sources'
        [void][IO.Directory]::CreateDirectory($sourceDir)
        [IO.File]::Copy((Join-Path $projectRoot 'architecture/live2d_optional_model.json'), (Join-Path $sourceDir 'live2d-optional-model.json'), $false)
    }
    & python (Join-Path $PSScriptRoot "generate-dependency-catalog.py") --resource-root $candidateRoot --schema-version $DependencyCatalogSchemaVersion @commandJavaCatalogArgs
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
    if ($ForwardCodecReviewRoot) {
        if (-not $requiresMaintenanceGate -or $InternalReleaseRole -ne 'update' -or $ValidatedFromBuildIds.Count -eq 0) {
            throw 'Forward codec reviews require a sealed v2 internal update with explicit predecessors.'
        }
        & python -B (Join-Path $PSScriptRoot 'stage-forward-codec-review.py') --reviews $ForwardCodecReviewRoot --candidate $candidateRoot --catalog (Join-Path $projectRoot 'architecture/persistent_owner_catalog.json') --revision $env:YICHEN_RELEASE_SOURCE_REVISION --target-version $ReleaseVersion --from-build @ValidatedFromBuildIds
        if ($LASTEXITCODE -ne 0) { throw 'Cannot stage the reviewed forward codec edge.' }
    }
    $previousStartupProtocol = [Environment]::GetEnvironmentVariable('YICHEN_RELEASE_STARTUP_PROTOCOL', 'Process')
    try {
        if ($PackageProfile -eq 'internal') {
            Write-BuildPhase 'beichen-sidecar-chart-verification'
            $global:LASTEXITCODE = 0
            & (Join-Path $projectRoot 'tools/sidecar/verify-beichen-sidecar-manifest.ps1') `
                -Bundle (Join-Path $runtimeRoot 'beichen-sidecar') `
                -ManifestPath (Join-Path $runtimeRoot 'beichen-sidecar-manifest.json') `
                -FixedChartVendorLock (Join-Path $projectRoot 'tools/sidecar/beichen-data-chart-vendor.lock.json')
            if ($LASTEXITCODE -ne 0) { throw 'The final Beichen sidecar or chart vendor lock failed verification.' }
        }
        $env:YICHEN_RELEASE_STARTUP_PROTOCOL = $DependencyCatalogSchemaVersion
        & $maintenanceExecutable seal $candidateRoot
        if ($LASTEXITCODE -ne 0) { throw "Windows candidate program manifest sealing failed" }
        if ($useFurnaceLlvmOpenMp) {
            & python -B (Join-Path $PSScriptRoot 'stage-furnace-openmp.py') --candidate $candidateRoot --check-seal
            if ($LASTEXITCODE -ne 0) { throw 'The sealed Furnace OpenMP closure does not match the reviewed release inputs.' }
        }
        if ($bundleCommandSandbox) {
            & python -B (Join-Path $PSScriptRoot 'stage-windows-command-sandbox.py') --candidate $candidateRoot --check-seal --require-symphonia-notices
            if ($LASTEXITCODE -ne 0) { throw 'The sealed command sandbox or its companion notices differ from the reviewed inputs.' }
        }
        & python -B (Join-Path $PSScriptRoot 'stage_sovits_bundled_wheels.py') `
            --lock $managedLockPath --manifest (Join-Path $candidateRoot 'yichen-release-manifest.json')
        if ($LASTEXITCODE -ne 0) { throw 'The sealed SoVITS dependency payload differs from the reviewed build inputs.' }
    } finally {
        [Environment]::SetEnvironmentVariable('YICHEN_RELEASE_STARTUP_PROTOCOL', $previousStartupProtocol, 'Process')
        Remove-Item Env:YICHEN_RELEASE_BUILT_AT_UTC -ErrorAction SilentlyContinue
        Remove-Item Env:YICHEN_RELEASE_SOURCE_REVISION -ErrorAction SilentlyContinue
        if ($PackageProfile -eq 'internal') { Remove-Item Env:YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS -ErrorAction SilentlyContinue }
    }
}

Write-Output "Windows test candidate staged at $candidateRoot"
Write-BuildPhase 'complete'
