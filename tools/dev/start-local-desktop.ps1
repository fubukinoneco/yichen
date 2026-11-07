#requires -Version 7.0

[CmdletBinding()]
param(
    [switch]$Rebuild,
    [switch]$RestoreArchive,
    [switch]$NoLaunch,
    [switch]$TemporaryAuthBypass,
    [switch]$ClearTemporaryAuthCredential,
    [switch]$IsolatedRuntimeState,
    [switch]$StartupDiagnostics,
    [string]$StartupDiagnosticPath = "",
    [string]$LocalRoot = "build\yichen-local-test",
    [Parameter(DontShow)][string]$InstallCandidateRoot = "",
    [Parameter(DontShow)][switch]$SkipExecutableValidation
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

if ($Rebuild -and $RestoreArchive) {
    throw "Choose either -Rebuild or -RestoreArchive, not both."
}
if ($RestoreArchive -and $TemporaryAuthBypass) {
    throw "TemporaryAuthBypass is unavailable for retained release archives. Rebuild a local test candidate instead."
}
if ($ClearTemporaryAuthCredential -and -not $TemporaryAuthBypass) {
    throw "ClearTemporaryAuthCredential requires TemporaryAuthBypass."
}
if ($ClearTemporaryAuthCredential -and $NoLaunch) {
    throw "ClearTemporaryAuthCredential cannot be combined with NoLaunch because credential cleanup runs the candidate."
}
if ($TemporaryAuthBypass -and -not $IsolatedRuntimeState) {
    throw "TemporaryAuthBypass requires IsolatedRuntimeState so portable data and WebView state cannot reconnect to an existing installation."
}
if ($StartupDiagnostics -and $NoLaunch) {
    throw "StartupDiagnostics cannot be combined with NoLaunch."
}
if ($StartupDiagnostics -and $ClearTemporaryAuthCredential) {
    throw "StartupDiagnostics is unavailable for credential cleanup launches."
}
if (-not $StartupDiagnostics -and -not [string]::IsNullOrWhiteSpace($StartupDiagnosticPath)) {
    throw "StartupDiagnosticPath requires StartupDiagnostics."
}

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$buildRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot "build"))

function Resolve-BuildChild {
    param([Parameter(Mandatory)][string]$Path)

    $resolved = if ([System.IO.Path]::IsPathRooted($Path)) {
        [System.IO.Path]::GetFullPath($Path)
    } else {
        [System.IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
    }
    $prefix = $buildRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    if (-not $resolved.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "The local desktop root must be inside build/: $resolved"
    }
    return $resolved
}

function Get-IsolatedRuntimeIdentifier {
    param([Parameter(Mandatory)][string]$CandidateRoot)

    $normalized = [System.IO.Path]::GetFullPath($CandidateRoot).ToLowerInvariant()
    $sha256 = [System.Security.Cryptography.SHA256]::Create()
    try {
        $digest = $sha256.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($normalized))
    } finally {
        $sha256.Dispose()
    }
    $suffix = -join ($digest[0..7] | ForEach-Object { $_.ToString("x2") })
    return "io.yichen.desktop.localtest.$suffix"
}

function Resolve-StartupDiagnosticOutput {
    param(
        [Parameter(Mandatory)][string]$CandidateRoot,
        [string]$RequestedPath
    )

    $defaultPath = Join-Path $CandidateRoot "startup-diagnostic.json"
    $resolved = if ([string]::IsNullOrWhiteSpace($RequestedPath)) {
        [System.IO.Path]::GetFullPath($defaultPath)
    } elseif ([System.IO.Path]::IsPathRooted($RequestedPath)) {
        [System.IO.Path]::GetFullPath($RequestedPath)
    } else {
        [System.IO.Path]::GetFullPath((Join-Path $projectRoot $RequestedPath))
    }
    if ([System.IO.Path]::GetExtension($resolved) -ne ".json") {
        throw "The startup diagnostic output must be a JSON file."
    }

    $artifactRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot "artifacts"))
    $allowedRoots = @(
        [System.IO.Path]::GetFullPath($CandidateRoot),
        $artifactRoot
    )
    $allowedRoot = $allowedRoots | Where-Object {
        $prefix = $_.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
        $resolved.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
    } | Select-Object -First 1
    if ($null -eq $allowedRoot) {
        throw "StartupDiagnosticPath must be inside the exact local root or project artifacts directory."
    }

    $parent = Split-Path -Parent $resolved
    $cursor = $parent
    while ($cursor.StartsWith($allowedRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
        if (Test-Path -LiteralPath $cursor) {
            $item = Get-Item -LiteralPath $cursor -Force
            if (
                -not $item.PSIsContainer -or
                ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
            ) {
                throw "Refusing a linked or invalid startup diagnostic directory: $cursor"
            }
        }
        if ($cursor -eq $allowedRoot) {
            break
        }
        $cursor = Split-Path -Parent $cursor
    }
    if (Test-Path -LiteralPath $resolved) {
        $item = Get-Item -LiteralPath $resolved -Force
        if (
            $item.PSIsContainer -or
            ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
        ) {
            throw "Refusing a linked or invalid startup diagnostic output: $resolved"
        }
    }
    return $resolved
}

function Write-StartupDiagnostic {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][System.Collections.IDictionary]$Record
    )

    $parent = Split-Path -Parent $Path
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $temporaryPath = Join-Path $parent (".startup-diagnostic-" + [guid]::NewGuid().ToString("N") + ".json")
    try {
        $Record | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $temporaryPath -Encoding UTF8
        Move-Item -LiteralPath $temporaryPath -Destination $Path -Force
    } finally {
        if (Test-Path -LiteralPath $temporaryPath) {
            Remove-Item -LiteralPath $temporaryPath -Force
        }
    }
}

function Resolve-StartupFailureReceipt {
    param([Parameter(Mandatory)][string]$CandidateRoot)

    $root = [System.IO.Path]::GetFullPath($CandidateRoot)
    $cursor = $root
    while (-not [string]::IsNullOrEmpty($cursor)) {
        $item = Get-Item -LiteralPath $cursor -Force
        if (-not $item.PSIsContainer -or ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw 'Refusing a linked or invalid startup failure receipt directory.'
        }
        $parent = [System.IO.Directory]::GetParent($cursor)
        $cursor = if ($null -eq $parent) { $null } else { $parent.FullName }
    }
    $path = Join-Path $root 'startup-failure-v1.json'
    if (Test-Path -LiteralPath $path) {
        $item = Get-Item -LiteralPath $path -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw 'Refusing a linked or invalid startup failure receipt.'
        }
    }
    return $path
}

function Read-StartupFailureReceipt {
    param(
        [Parameter(Mandatory)][string]$CandidateRoot,
        [Parameter(Mandatory)][int]$ProcessId,
        [Parameter(Mandatory)][int]$ExitCode
    )

    $projection = [ordered]@{ state = 'unavailable'; failure_code = $null; cause_code = $null }
    if ($ExitCode -ne 78) {
        $projection.state = 'not_applicable'
        return $projection
    }
    $allowedFailures = @(
        'webview2_unavailable', 'executable_unavailable', 'installation_instance_unavailable',
        'data_root_resolve_unavailable', 'data_root_writer_lease_unavailable',
        'data_root_materialization_unavailable', 'mode_configuration_unavailable',
        'temporary_auth_bypass_failed', 'dev_auto_login_failed', 'external_platform_unavailable',
        'interconnect_network_settings_unavailable', 'component_registry_unavailable',
        'component_user_data_unavailable', 'lifecycle_configuration_unavailable',
        'workbench_asset_store_unavailable', 'annotation_store_unavailable',
        'annotation_cleanup_recovery_unavailable', 'visual_asset_storage_unavailable',
        'resource_use_coordinator_unavailable', 'conversation_attachments_unavailable',
        'page_capture_unavailable', 'capability_registry_unavailable', 'xingshi_recovery_unavailable',
        'xingshi_recovery_fence_unavailable', 'xingshi_formal_runtime_unavailable',
        'workbench_tools_unavailable', 'desktop_outbound_unavailable', 'desktop_tools_unavailable',
        'windows_firewall_state_unavailable', 'local_test_instance_identifier_invalid'
    ) | ForEach-Object { "desktop.startup.$_" }
    try {
        $path = Resolve-StartupFailureReceipt -CandidateRoot $CandidateRoot
        if (-not (Test-Path -LiteralPath $path)) { return $projection }
        $item = Get-Item -LiteralPath $path -Force
        if ($item.Length -gt 4096) { return $projection }
        $receipt = [System.IO.File]::ReadAllText($path) | ConvertFrom-Json -AsHashtable
        if ($receipt -isnot [System.Collections.IDictionary] -or $receipt.Count -ne 5) { return $projection }
        foreach ($key in @('schema_version', 'process_id', 'exit_code', 'failure_code', 'cause_code')) {
            if (-not $receipt.Contains($key)) { return $projection }
        }
        foreach ($key in @('schema_version', 'process_id', 'exit_code')) {
            if ($receipt[$key] -isnot [int] -and $receipt[$key] -isnot [long]) { return $projection }
        }
        if ($receipt.schema_version -ne 1 -or $receipt.process_id -ne $ProcessId -or $receipt.exit_code -ne 78) { return $projection }
        if ($receipt.failure_code -isnot [string] -or $allowedFailures -cnotcontains $receipt.failure_code) { return $projection }
        if ($null -ne $receipt.cause_code -and (
            $receipt.cause_code -isnot [string] -or $receipt.cause_code -cnotmatch '\A[A-Za-z0-9._-]{1,128}\z'
        )) { return $projection }
        $projection.state = 'verified'
        $projection.failure_code = $receipt.failure_code
        $projection.cause_code = $receipt.cause_code
    } catch {
        # Missing, unsafe or malformed receipts must never become inferred causes.
    }
    return $projection
}

function Remove-VerifiedStagingRoot {
    param([Parameter(Mandatory)][string]$Path)

    $resolved = Resolve-BuildChild -Path $Path
    if (Test-Path -LiteralPath $resolved) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

function Assert-LocalCandidateComplete {
    param([Parameter(Mandatory)][string]$CandidateRoot)

    $required = @(
        (Join-Path $CandidateRoot "yichen.exe"),
        (Join-Path $CandidateRoot "runtime\file-worker\yichen-file-worker.exe"),
        (Join-Path $CandidateRoot "runtime\file-worker\file-worker-manifest.json"),
        (Join-Path $CandidateRoot "runtime\beichen-sidecar\beichen-sidecar.exe"),
        (Join-Path $CandidateRoot "runtime\beichen-sidecar\_internal"),
        (Join-Path $CandidateRoot "runtime\beichen-sidecar-manifest.json"),
        (Join-Path $CandidateRoot "runtime\llm-workbench-sidecar\llm-workbench-sidecar.exe"),
        (Join-Path $CandidateRoot "runtime\llm-workbench-sidecar\_internal"),
        (Join-Path $CandidateRoot "runtime\llm-workbench-sidecar-manifest.json"),
        (Join-Path $CandidateRoot "runtime\ocr-runtime\python-runtime"),
        (Join-Path $CandidateRoot "runtime\ocr-runtime\assets\fonts\font-manifest.json"),
        (Join-Path $CandidateRoot "runtime\postgresql\bin\postgres.exe"),
        (Join-Path $CandidateRoot "yichen-release-manifest.json")
    )
    foreach ($path in $required) {
        if (-not (Test-Path -LiteralPath $path)) {
            throw "The local desktop candidate is incomplete: $path. Run npm run desktop:local:build."
        }
    }
    & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $projectRoot "tools\runtime\verify-file-worker.ps1") -ProgramRoot $CandidateRoot -Profile release
    if ($LASTEXITCODE -ne 0) { throw "Local desktop file worker validation failed." }
}

function Install-LocalCandidate {
    param(
        [Parameter(Mandatory)][string]$CandidateRoot,
        [Parameter(Mandatory)][string]$Origin
    )

    $required = @(
        (Join-Path $CandidateRoot "yichen.exe"),
        (Join-Path $CandidateRoot "runtime\file-worker\yichen-file-worker.exe"),
        (Join-Path $CandidateRoot "runtime\file-worker\file-worker-manifest.json"),
        (Join-Path $CandidateRoot "runtime\beichen-sidecar\beichen-sidecar.exe"),
        (Join-Path $CandidateRoot "runtime\beichen-sidecar\_internal"),
        (Join-Path $CandidateRoot "runtime\beichen-sidecar-manifest.json"),
        (Join-Path $CandidateRoot "runtime\llm-workbench-sidecar\llm-workbench-sidecar.exe"),
        (Join-Path $CandidateRoot "runtime\llm-workbench-sidecar\_internal"),
        (Join-Path $CandidateRoot "runtime\llm-workbench-sidecar-manifest.json"),
        (Join-Path $CandidateRoot "runtime\ocr-runtime\python-runtime"),
        (Join-Path $CandidateRoot "runtime\ocr-runtime\assets\fonts\font-manifest.json"),
        (Join-Path $CandidateRoot "runtime\postgresql\bin\postgres.exe"),
        (Join-Path $CandidateRoot "yichen-release-manifest.json")
    )
    foreach ($path in $required) {
        if (-not (Test-Path -LiteralPath $path)) {
            throw "The local desktop candidate is incomplete: $path"
        }
    }
    $candidateManifest = Get-Content -LiteralPath (Join-Path $CandidateRoot "yichen-release-manifest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $projectRoot "tools\runtime\verify-file-worker.ps1") -ProgramRoot $CandidateRoot -Profile release
    if ($LASTEXITCODE -ne 0) { throw "Staged candidate file worker validation failed." }
    if ($candidateManifest.model_assets -notin @("not-staged", "embedded")) {
        throw "The local desktop candidate has an invalid model asset profile."
    }
    $preserveReusedModels = $candidateManifest.model_assets -eq "not-staged"
    if (
        $preserveReusedModels -and
        (Test-Path -LiteralPath (Join-Path $CandidateRoot "runtime\model-assets"))
    ) {
        throw "A not-staged local candidate must not contain model assets."
    }

    if (-not $SkipExecutableValidation) {
        & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $projectRoot "tools\verify\check-windows-executable.ps1") -ExecutablePath (Join-Path $CandidateRoot "yichen.exe")
        if ($LASTEXITCODE -ne 0) {
            throw "The staged YiChen desktop executable failed validation."
        }
    }

    if (Test-Path -LiteralPath $localDesktopRoot) {
        $rootItem = Get-Item -LiteralPath $localDesktopRoot -Force
        if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "The local desktop root must not be a reparse point: $localDesktopRoot"
        }
    } else {
        New-Item -ItemType Directory -Path $localDesktopRoot -Force | Out-Null
    }

    # A source/test rebuild replaces programs and dependencies, but locally reused
    # model bundles remain user-managed deployment input. Preserve only models;
    # never carry an old Python runtime or font asset into the new program.
    $existingModels = Join-Path $localDesktopRoot "runtime\model-assets\models"
    $preservedModels = $null
    if ($preserveReusedModels -and (Test-Path -LiteralPath $existingModels)) {
        foreach ($path in @(
            (Join-Path $localDesktopRoot "runtime"),
            (Join-Path $localDesktopRoot "runtime\model-assets"),
            $existingModels
        )) {
            $item = Get-Item -LiteralPath $path -Force
            if (
                -not $item.PSIsContainer -or
                ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
            ) {
                throw "Refusing to preserve a linked or invalid local model directory: $path"
            }
        }
        $linkedModelEntry = Get-ChildItem -LiteralPath $existingModels -Recurse -Force | Where-Object {
            ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
        } | Select-Object -First 1
        if ($null -ne $linkedModelEntry) {
            throw "Refusing to preserve a linked local model entry: $($linkedModelEntry.FullName)"
        }
        $preservedModels = Join-Path $localDesktopRoot (".yichen-model-preserve-" + [guid]::NewGuid().ToString("N"))
        Move-Item -LiteralPath $existingModels -Destination $preservedModels
    }

    $installCompleted = $false
    try {
        # Only replace generated program files. Adjacent local test data is deliberately preserved.
        foreach ($name in @("yichen.exe", "runtime", "tool_packages", "yichen-release-manifest.json", "README.txt", "SHA256SUMS.txt", "LOCAL-TEST.txt")) {
            $target = Join-Path $localDesktopRoot $name
            if (Test-Path -LiteralPath $target) {
                Remove-Item -LiteralPath $target -Recurse -Force
            }
        }

        Copy-Item -LiteralPath (Join-Path $CandidateRoot "yichen.exe") -Destination (Join-Path $localDesktopRoot "yichen.exe") -Force
        Copy-Item -LiteralPath (Join-Path $CandidateRoot "runtime") -Destination (Join-Path $localDesktopRoot "runtime") -Recurse -Force
        if (Test-Path -LiteralPath (Join-Path $CandidateRoot "tool_packages")) {
            Copy-Item -LiteralPath (Join-Path $CandidateRoot "tool_packages") -Destination (Join-Path $localDesktopRoot "tool_packages") -Recurse -Force
        }
        Copy-Item -LiteralPath (Join-Path $CandidateRoot "yichen-release-manifest.json") -Destination (Join-Path $localDesktopRoot "yichen-release-manifest.json") -Force

        if (
            $null -ne $preservedModels -and
            -not (Test-Path -LiteralPath (Join-Path $localDesktopRoot "runtime\model-assets\models"))
        ) {
            $modelAssetRoot = Join-Path $localDesktopRoot "runtime\model-assets"
            New-Item -ItemType Directory -Path $modelAssetRoot -Force | Out-Null
            Move-Item -LiteralPath $preservedModels -Destination (Join-Path $modelAssetRoot "models")
            $preservedModels = $null
        }
        $installCompleted = $true
    } finally {
        if ($null -ne $preservedModels -and (Test-Path -LiteralPath $preservedModels)) {
            if (-not $installCompleted) {
                $modelAssetRoot = Join-Path $localDesktopRoot "runtime\model-assets"
                New-Item -ItemType Directory -Path $modelAssetRoot -Force | Out-Null
                $restoreTarget = Join-Path $modelAssetRoot "models"
                if (-not (Test-Path -LiteralPath $restoreTarget)) {
                    Move-Item -LiteralPath $preservedModels -Destination $restoreTarget
                    $preservedModels = $null
                }
            }
            if ($null -ne $preservedModels -and (Test-Path -LiteralPath $preservedModels)) {
                throw "Local model restoration was blocked; preserved models remain at: $preservedModels"
            }
        }
    }

    @(
        "YiChen local desktop test entry",
        "Origin: $Origin",
        "Executable: yichen.exe",
        "Local data: data\",
        "Regenerate from source: npm run desktop:local:build"
    ) | Set-Content -LiteralPath (Join-Path $localDesktopRoot "LOCAL-TEST.txt") -Encoding UTF8
}

function Install-FromSource {
    $stagingRoot = Resolve-BuildChild -Path ("build\.yichen-local-source-" + [guid]::NewGuid().ToString("N"))
    try {
        $buildArguments = @(
            "-NoProfile",
            "-ExecutionPolicy", "Bypass",
            "-File", (Join-Path $projectRoot "tools\release\build-windows-test-candidate.ps1"),
            "-OutputRoot", $stagingRoot
        )
        if ($TemporaryAuthBypass) {
            $buildArguments += "-TemporaryAuthBypassCapable"
        }
        & pwsh @buildArguments
        if ($LASTEXITCODE -ne 0) {
            throw "Building the local desktop candidate from source failed."
        }
        $verifyArguments = @(
            "-NoProfile",
            "-ExecutionPolicy", "Bypass",
            "-File", (Join-Path $projectRoot "tools\release\verify-windows-test-candidate.ps1"),
            "-CandidateRoot", $stagingRoot
        )
        if ($TemporaryAuthBypass) {
            $verifyArguments += "-TemporaryAuthBypassCapable"
        }
        & pwsh @verifyArguments
        if ($LASTEXITCODE -ne 0) {
            throw "Verifying the local desktop candidate from source failed."
        }
        Install-LocalCandidate -CandidateRoot $stagingRoot -Origin "current source tree"
    } finally {
        Remove-VerifiedStagingRoot -Path $stagingRoot
    }
}

function Install-FromReleaseArchive {
    $version = (Get-Content -LiteralPath (Join-Path $projectRoot "package.json") -Raw -Encoding UTF8 | ConvertFrom-Json).version
    $archive = Join-Path $projectRoot "dist\yichen-v$version-windows-x64.zip"
    if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) {
        throw "The retained Windows release archive is unavailable: $archive"
    }

    $stagingRoot = Resolve-BuildChild -Path ("build\.yichen-local-archive-" + [guid]::NewGuid().ToString("N"))
    try {
        New-Item -ItemType Directory -Path $stagingRoot -Force | Out-Null
        Expand-Archive -LiteralPath $archive -DestinationPath $stagingRoot -Force
        $candidate = Get-ChildItem -LiteralPath $stagingRoot -Directory | Where-Object {
            Test-Path -LiteralPath (Join-Path $_.FullName "yichen.exe") -PathType Leaf
        } | Select-Object -First 1
        if ($null -eq $candidate) {
            throw "The retained Windows release archive does not contain yichen.exe."
        }
        Install-LocalCandidate -CandidateRoot $candidate.FullName -Origin $archive
    } finally {
        Remove-VerifiedStagingRoot -Path $stagingRoot
    }
}

$localDesktopRoot = Resolve-BuildChild -Path $LocalRoot
$localExecutable = Join-Path $localDesktopRoot "yichen.exe"
$startupDiagnosticOutput = $null
if ($StartupDiagnostics) {
    $startupDiagnosticOutput = Resolve-StartupDiagnosticOutput -CandidateRoot $localDesktopRoot -RequestedPath $StartupDiagnosticPath
}
$packageVersion = (Get-Content -LiteralPath (Join-Path $projectRoot "package.json") -Raw -Encoding UTF8 | ConvertFrom-Json).version
$releaseArchive = Join-Path $projectRoot "dist\yichen-v$packageVersion-windows-x64.zip"

if (-not [string]::IsNullOrWhiteSpace($InstallCandidateRoot)) {
    $installCandidate = Resolve-BuildChild -Path $InstallCandidateRoot
    Install-LocalCandidate -CandidateRoot $installCandidate -Origin "explicit test fixture"
} elseif ($Rebuild) {
    Install-FromSource
} elseif ($RestoreArchive) {
    Install-FromReleaseArchive
} elseif (-not (Test-Path -LiteralPath $localExecutable -PathType Leaf)) {
    if (Test-Path -LiteralPath $releaseArchive -PathType Leaf) {
        Install-FromReleaseArchive
    } else {
        Install-FromSource
    }
}

Assert-LocalCandidateComplete -CandidateRoot $localDesktopRoot
if (-not $SkipExecutableValidation) {
    & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $projectRoot "tools\verify\check-windows-executable.ps1") -ExecutablePath $localExecutable
    if ($LASTEXITCODE -ne 0) {
        throw "The YiChen local desktop executable failed validation."
    }
}

Write-Output "YiChen local desktop entry: $localExecutable"
$isolatedRuntimeIdentifier = $null
if ($IsolatedRuntimeState) {
    $isolatedRuntimeIdentifier = Get-IsolatedRuntimeIdentifier -CandidateRoot $localDesktopRoot
    Write-Output "YiChen isolated portable data: $(Join-Path $localDesktopRoot 'data')"
    Write-Output "YiChen isolated WebView data: $(Join-Path $env:LOCALAPPDATA $isolatedRuntimeIdentifier)"
}
if ($TemporaryAuthBypass) {
    $manifest = Get-Content -LiteralPath (Join-Path $localDesktopRoot "yichen-release-manifest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($manifest.temporary_auth_bypass_capable -ne $true) {
        throw "The installed local candidate is not TemporaryAuthBypass-capable. Run again with -Rebuild -TemporaryAuthBypass."
    }
}

function Invoke-TemporaryAuthCredentialCleanup {
    $previousBypass = $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS
    $previousCleanup = $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_CREDENTIAL_CLEANUP
    $previousDataRoot = $env:YICHEN_DATA_ROOT
    $previousStartupDiagnostics = $env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS
    try {
        Remove-Item Env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS -ErrorAction SilentlyContinue
        Remove-Item Env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS -ErrorAction SilentlyContinue
        $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_CREDENTIAL_CLEANUP = "1"
        if ($IsolatedRuntimeState) {
            Remove-Item Env:YICHEN_DATA_ROOT -ErrorAction SilentlyContinue
        }
        $cleanupProcess = Start-Process -FilePath $localExecutable -Wait -PassThru
        if ($cleanupProcess.ExitCode -ne 0) {
            throw "The exact-root temporary authentication credential cleanup was refused or failed."
        }
    } finally {
        if ($null -eq $previousStartupDiagnostics) {
            Remove-Item Env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS = $previousStartupDiagnostics
        }
        if ($null -eq $previousBypass) {
            Remove-Item Env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS = $previousBypass
        }
        if ($null -eq $previousCleanup) {
            Remove-Item Env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_CREDENTIAL_CLEANUP -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_CREDENTIAL_CLEANUP = $previousCleanup
        }
        if ($null -eq $previousDataRoot) {
            Remove-Item Env:YICHEN_DATA_ROOT -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_DATA_ROOT = $previousDataRoot
        }
    }
}

if ($TemporaryAuthBypass -and -not $NoLaunch) {
    if ($ClearTemporaryAuthCredential) {
        Invoke-TemporaryAuthCredentialCleanup
    }
    if ($ClearTemporaryAuthCredential) {
        Write-Output "Temporary authentication credential cleared for: $localDesktopRoot"
        return
    }
}

if (-not $NoLaunch) {
    $previousTemporaryAuthBypass = $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS
    $previousRuntimeIdentifier = $env:YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER
    $previousDataRoot = $env:YICHEN_DATA_ROOT
    $previousStartupDiagnostics = $env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS
    try {
        if ($StartupDiagnostics) {
            $startupReceiptPath = Resolve-StartupFailureReceipt -CandidateRoot $localDesktopRoot
            if ($startupReceiptPath -eq $startupDiagnosticOutput) {
                throw 'StartupDiagnosticPath cannot replace the application failure receipt.'
            }
            if (Test-Path -LiteralPath $startupReceiptPath) {
                Remove-Item -LiteralPath $startupReceiptPath -Force
            }
            $env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS = '1'
        } else {
            Remove-Item Env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS -ErrorAction SilentlyContinue
        }
        if ($TemporaryAuthBypass) {
            $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS = "1"
        } else {
            Remove-Item Env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS -ErrorAction SilentlyContinue
        }
        if ($IsolatedRuntimeState) {
            $env:YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER = $isolatedRuntimeIdentifier
            # Do not let an inherited override reconnect a clean candidate to old data.
            Remove-Item Env:YICHEN_DATA_ROOT -ErrorAction SilentlyContinue
        } else {
            Remove-Item Env:YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER -ErrorAction SilentlyContinue
        }
        if ($StartupDiagnostics) {
            $startupObservationSeconds = 10
            $startupProcess = $null
            try {
                $startupProcess = Start-Process -FilePath $localExecutable -PassThru
            } catch {
                Write-StartupDiagnostic -Path $startupDiagnosticOutput -Record ([ordered]@{
                    schema_version = 1
                    observation_seconds = $startupObservationSeconds
                    process_id = $null
                    state = "launch_failed"
                    exit_code = $null
                    failure_codes = @("desktop.launch.start_failed")
                })
                throw "Desktop startup failed before a process identifier was returned. Diagnostic: $startupDiagnosticOutput"
            }

            $exitedEarly = $startupProcess.WaitForExit($startupObservationSeconds * 1000)
            if ($exitedEarly) {
                $failureCodes = @("desktop.launch.process_exited_early")
                if ($startupProcess.ExitCode -eq 0) {
                    $failureCodes += "desktop.launch.early_exit_zero"
                } else {
                    $failureCodes += "desktop.launch.early_exit_nonzero"
                }
                Write-StartupDiagnostic -Path $startupDiagnosticOutput -Record ([ordered]@{
                    schema_version = 1
                    observation_seconds = $startupObservationSeconds
                    process_id = $startupProcess.Id
                    state = "exited_early"
                    exit_code = $startupProcess.ExitCode
                    failure_codes = $failureCodes
                    startup_failure = Read-StartupFailureReceipt -CandidateRoot $localDesktopRoot -ProcessId $startupProcess.Id -ExitCode $startupProcess.ExitCode
                })
            } else {
                # Keep the original process object so a later PID reuse cannot supply its birth.
                $startupProcessCreatedFileTime = $null
                try { $startupProcessCreatedFileTime = $startupProcess.StartTime.ToUniversalTime().ToFileTimeUtc() } catch { }
                Write-StartupDiagnostic -Path $startupDiagnosticOutput -Record ([ordered]@{
                    schema_version = 1
                    observation_seconds = $startupObservationSeconds
                    process_id = $startupProcess.Id
                    process_created_filetime_100ns = $startupProcessCreatedFileTime
                    state = "running_after_observation"
                    exit_code = $null
                    failure_codes = @()
                })
            }
            Write-Output "YiChen startup diagnostic: $startupDiagnosticOutput"
        } else {
            Start-Process -FilePath $localExecutable | Out-Null
        }
    } finally {
        if ($null -eq $previousStartupDiagnostics) {
            Remove-Item Env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS = $previousStartupDiagnostics
        }
        if ($null -eq $previousTemporaryAuthBypass) {
            Remove-Item Env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS = $previousTemporaryAuthBypass
        }
        if ($null -eq $previousRuntimeIdentifier) {
            Remove-Item Env:YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER = $previousRuntimeIdentifier
        }
        if ($null -eq $previousDataRoot) {
            Remove-Item Env:YICHEN_DATA_ROOT -ErrorAction SilentlyContinue
        } else {
            $env:YICHEN_DATA_ROOT = $previousDataRoot
        }
    }
}
