[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CandidateRoot,
    [Parameter(Mandatory)][string]$CompilerPath,
    [Parameter(Mandatory)][string]$OutputExe,
    [ValidateSet('test', 'internal')][string]$PackageProfile = 'test',
    [switch]$CpuDataCompanion,
    [switch]$SoVitsNativeAssetsLocalOnly,
    [string]$CpuCompanionCacheRoot,
    [string]$CpuCompanionSourceInstaller,
    [string]$PythonPath,
    [ValidateSet('prefer', 'strict', 'off')][string]$CpuCompanionCachePolicy = 'prefer',
    [string]$PackagingEvidenceRoot,
    [string]$PackagingRecipe,
    [string]$ProgramArchiveRoot,
    [string]$SourceExportReceipt,
    [string]$SourceExportSha256,
    [string]$MaintenanceGateReceipt,
    [switch]$OmitCommandJava,
    [ValidateSet('1', '2')][string]$DependencyCatalogSchemaVersion = $(if ($PackageProfile -eq 'internal') { '2' } else { '1' })
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$packagingWatch = [Diagnostics.Stopwatch]::StartNew()

function Get-PlainAbsolutePath([string]$Path) {
    if ($Path.IndexOfAny([char[]]('$', '"', "`r", "`n")) -ge 0) {
        throw 'Installer paths must not contain NSIS substitutions or quotes.'
    }
    $full = [IO.Path]::GetFullPath($Path, $projectRoot)
    $cursor = $full
    while ($cursor) {
        if (Test-Path -LiteralPath $cursor) {
            $item = Get-Item -LiteralPath $cursor -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Installer paths must not contain reparse points: $cursor"
            }
        }
        $cursor = [IO.Path]::GetDirectoryName($cursor)
    }
    return $full
}

function Resolve-PackagingPython([string]$ExplicitPath) {
    if ($ExplicitPath) {
        if ($ExplicitPath -notmatch '^[A-Za-z]:[\\/]') { throw 'PythonPath must be an explicit local absolute executable.' }
        $selected = Get-PlainAbsolutePath $ExplicitPath
    } else {
        $commands = @(Get-Command python.exe -CommandType Application -All -ErrorAction Stop)
        $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($command in $commands) { [void]$paths.Add([IO.Path]::GetFullPath($command.Source, $projectRoot)) }
        if ($paths.Count -ne 1) { throw 'Python discovery is ambiguous; specify the verified interpreter with -PythonPath.' }
        # Index only after canonical path deduplication proves there is exactly one interpreter.
        $onlyPath = @($paths)[0]
        $selected = Get-PlainAbsolutePath $onlyPath
    }
    if ($selected -notmatch '^[A-Za-z]:\\' -or [IO.Path]::GetExtension($selected) -ine '.exe' -or
        -not (Test-Path -LiteralPath $selected -PathType Leaf) -or (Get-Item -LiteralPath $selected).Length -le 0) {
        throw 'PythonPath must identify an existing ordinary local executable, not an execution alias.'
    }
    return [string]$selected
}

function Test-InstallerCommands($Interface) {
    $commands = $Interface.PSObject.Properties['commands']
    $recovery = $Interface.PSObject.Properties['installer_pending_setup_recovery_v1']
    if ($null -eq $commands -or $commands.Name -cne 'commands' -or $commands.Value -isnot [array]) { return $false }

    # Bind the exact command set to the advertised capability, independent of order.
    $required = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    [void]$required.Add('installer-preview')
    [void]$required.Add('installer-update')
    if ($null -ne $recovery) {
        if ($recovery.Name -cne 'installer_pending_setup_recovery_v1' -or $recovery.Value -isnot [bool]) { return $false }
        if ($recovery.Value) { [void]$required.Add('installer-recover') }
    }
    foreach ($command in $commands.Value) {
        if ($command -isnot [string] -or -not $required.Remove($command)) { return $false }
    }
    return $required.Count -eq 0
}

function Get-InstallerPayloadSize([string]$Root) {
    $pending = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    $directory = Get-Item -LiteralPath $Root -Force
    if ($directory -isnot [IO.DirectoryInfo] -or
        ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Installer payload must be a plain directory.'
    }
    $pending.Push($directory)
    [long]$bytes = 0
    [long]$files = 0
    while ($pending.Count) {
        foreach ($entry in $pending.Pop().EnumerateFileSystemInfos()) {
            if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Installer payload must not contain reparse points: $($entry.FullName)"
            }
            if ($entry -is [IO.DirectoryInfo]) {
                $pending.Push($entry)
            } elseif ($entry -is [IO.FileInfo]) {
                if ($entry.Length -gt [long]::MaxValue - $bytes) { throw 'Installer payload size overflow.' }
                $bytes += $entry.Length
                $files += 1
            } else { throw 'Installer payload contains an unsupported filesystem entry.' }
        }
    }
    if ($bytes -le 0) { throw 'Installer payload must not be empty.' }
    [long]$remainder = 0
    [long]$kib = [Math]::DivRem($bytes, 1024L, [ref]$remainder)
    if ($remainder) { $kib += 1 }
    [long]$headroom = 64L * 1024 * 1024
    if ($bytes -gt [long]::MaxValue - $headroom) { throw 'Installer payload size overflow.' }
    [long]$requiredKib = $kib + ($headroom / 1024)
    if ($requiredKib -gt [int]::MaxValue) { throw 'Installer payload exceeds NSIS section size accounting.' }
    return [pscustomobject]@{ bytes = $bytes; files = $files; kib = $kib;
        headroom_bytes = $headroom; required_bytes = $bytes + $headroom; required_kib = $requiredKib }
}

function Write-NewPackagingJson([string]$Path, $Value) {
    $stream = [IO.FileStream]::new($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    try {
        $bytes = [Text.UTF8Encoding]::new($false).GetBytes(($Value | ConvertTo-Json -Depth 32) + "`n")
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
}

function Write-PackagingEvent($Value) {
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes(($Value | ConvertTo-Json -Depth 8 -Compress) + "`n")
    $script:PackagingEventStream.Write($bytes, 0, $bytes.Length)
    $script:PackagingEventStream.Flush($true)
}

function Invoke-PackagingProcess([string]$Stage, [string]$Executable, [string[]]$Arguments) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $script:PackagingStage = $Stage
    $stdoutPath = Join-Path $script:PackagingEvidence ($Stage + '.stdout.log')
    $stderrPath = Join-Path $script:PackagingEvidence ($Stage + '.stderr.log')
    $stdout = [IO.FileStream]::new($stdoutPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    $stderr = $null
    $process = [Diagnostics.Process]::new()
    try {
        $stderr = [IO.FileStream]::new($stderrPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
        $info = [Diagnostics.ProcessStartInfo]::new()
        $info.FileName = $Executable
        $info.WorkingDirectory = $projectRoot
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        foreach ($argument in $Arguments) { $info.ArgumentList.Add($argument) }
        $process.StartInfo = $info
        Write-PackagingEvent @{ stage = $Stage; event = 'start'; utc = [DateTime]::UtcNow.ToString('o'); executable = $Executable }
        if (-not $process.Start()) { throw 'Packaging process did not start.' }
        Write-PackagingEvent @{ stage = $Stage; event = 'started'; pid = $process.Id; utc = [DateTime]::UtcNow.ToString('o') }
        $outTask = $process.StandardOutput.BaseStream.CopyToAsync($stdout)
        $errTask = $process.StandardError.BaseStream.CopyToAsync($stderr)
        $process.WaitForExit()
        [void]$outTask.GetAwaiter().GetResult()
        [void]$errTask.GetAwaiter().GetResult()
        $stdout.Flush($true)
        $stderr.Flush($true)
        $code = $process.ExitCode
        Write-PackagingEvent @{ stage = $Stage; event = 'natural_exit'; pid = $process.Id; exit_code = $code;
            utc = [DateTime]::UtcNow.ToString('o'); stdout = $stdoutPath; stderr = $stderrPath; duration_ms = $watch.Elapsed.TotalMilliseconds }
        return [pscustomobject]@{ exit_code = $code; stdout = $stdoutPath; stderr = $stderrPath }
    } finally {
        $process.Dispose()
        $stdout.Dispose()
        if ($stderr) { $stderr.Dispose() }
    }
}

function Read-PackagingJson($Result) {
    if ($Result.exit_code -ne 0) { throw 'Packaging child failed; preserve its natural exit and raw logs.' }
    if ((Get-Item -LiteralPath $Result.stdout).Length -gt 16MB) { throw 'Packaging JSON exceeds the bounded response size.' }
    return Get-Content -LiteralPath $Result.stdout -Raw -Encoding utf8 | ConvertFrom-Json -Depth 32
}

$candidate = Get-PlainAbsolutePath $CandidateRoot
$compiler = Get-PlainAbsolutePath $CompilerPath
$output = Get-PlainAbsolutePath $OutputExe
$outputParent = [IO.Path]::GetDirectoryName($output)
$buildPrefix = (Join-Path $projectRoot 'build') + '\'
if (-not $output.StartsWith($buildPrefix, [StringComparison]::OrdinalIgnoreCase) -or
    [IO.Path]::GetExtension($output) -ne '.exe' -or
    -not (Test-Path -LiteralPath $outputParent -PathType Container) -or
    (Test-Path -LiteralPath $output) -or (Test-Path -LiteralPath ($output + '.json')) -or
    (Test-Path -LiteralPath ($output + '.cpu-data.zip'))) {
    throw 'Installer output must be a new EXE in an existing project build directory.'
}
if ($output.StartsWith($candidate.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Installer output must not be inside the sealed payload.'
}
if (@(([IO.Path]::GetRelativePath($projectRoot, $output) -split '[\\/]') | Where-Object {
    $_.TrimEnd([char[]]'. ').Equals('resource-data', [StringComparison]::OrdinalIgnoreCase)
}).Count -gt 0) {
    throw 'Installer output must not be inside user resources.'
}
if (-not (Test-Path -LiteralPath $compiler -PathType Leaf) -or
    -not (Test-Path -LiteralPath $candidate -PathType Container)) {
    throw 'Compiler or sealed candidate is unavailable.'
}
if ($CpuCompanionCacheRoot -and -not $CpuDataCompanion) { throw 'CPU cache requires CPU companion packaging.' }
if ($CpuCompanionSourceInstaller -and (-not $CpuDataCompanion -or $CpuCompanionCacheRoot)) {
    throw 'A verified prebuilt CPU companion requires CPU packaging and cannot be combined with the cache.'
}
$programArchive = $DependencyCatalogSchemaVersion -eq '2'
if ($OmitCommandJava -and (-not $programArchive -or $PackageProfile -ne 'internal')) {
    throw '-OmitCommandJava requires an internal v2 installer.'
}
if ($programArchive -and $CpuDataCompanion) { throw 'The v2 whole-program archive cannot use the legacy CPU companion.' }
$requiresMaintenanceGate = $PackageProfile -eq 'internal' -and $programArchive
if ($requiresMaintenanceGate -ne (-not [string]::IsNullOrWhiteSpace($MaintenanceGateReceipt))) {
    throw 'Internal v2 installers require -MaintenanceGateReceipt from verify_internal_maintenance.py --execute-v2 for this candidate.'
}
if ([bool]$SourceExportReceipt -ne [bool]$SourceExportSha256 -or
    ($SourceExportReceipt -and (-not $programArchive -or $PackageProfile -ne 'internal'))) {
    throw 'A source export receipt and SHA-256 are accepted together for internal v2 builds only.'
}
if ($programArchive -ne (-not [string]::IsNullOrWhiteSpace($ProgramArchiveRoot))) {
    throw 'Specify ProgramArchiveRoot for v2 only; it must contain the prepared whole-program archive.'
}
if ($programArchive) {
    $programArchiveDirectory = Get-PlainAbsolutePath $ProgramArchiveRoot
    if (-not $programArchiveDirectory.Equals($outputParent, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'The v2 installer and its complete program archive must be in the same directory.'
    }
}
if (-not $PackagingEvidenceRoot) { $PackagingEvidenceRoot = $output + '.packaging-evidence' }
$script:PackagingEvidence = Get-PlainAbsolutePath $PackagingEvidenceRoot
$evidenceRelative = [IO.Path]::GetRelativePath($projectRoot, $script:PackagingEvidence)
if (-not $script:PackagingEvidence.StartsWith($projectRoot + '\', [StringComparison]::OrdinalIgnoreCase) -or
    $script:PackagingEvidence.StartsWith($candidate.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase) -or
    @($evidenceRelative -split '[\\/]' | Where-Object { $_ -in @('data', 'resource-data') }).Count -or
    -not (Test-Path -LiteralPath ([IO.Path]::GetDirectoryName($script:PackagingEvidence)) -PathType Container) -or
    (Test-Path -LiteralPath $script:PackagingEvidence)) {
    throw 'Packaging evidence requires a new independent project directory with an existing parent.'
}
New-Item -ItemType Directory -Path $script:PackagingEvidence -ErrorAction Stop | Out-Null
$script:PackagingStage = 'preflight'
$script:PackagingEventStream = [IO.FileStream]::new((Join-Path $script:PackagingEvidence 'events.jsonl'),
    [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
try {
$manifestPath = Join-Path $candidate 'yichen-release-manifest.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding utf8 | ConvertFrom-Json
if ($manifest.schema_version -ne 2 -or $manifest.package_profile -ne $PackageProfile -or
    $manifest.temporary_auth_bypass_capable -or (Test-Path -LiteralPath (Join-Path $candidate 'data')) -or
    (Test-Path -LiteralPath (Join-Path $candidate 'resource-data'))) {
    throw 'Installer requires a sealed normal-auth candidate of the selected profile without personal data.'
}
if ($PackageProfile -eq 'internal' -and ($manifest.release_channel -ne 'internal' -or
    $manifest.distribution -ne 'portable-release' -or $manifest.release_role -notin @('baseline', 'update', 'upgrade_probe'))) {
    throw 'Internal installer requires its explicit channel and release role.'
}
$startupProtocol = 1
if ($manifest.PSObject.Properties.Name -contains 'activation' -and $null -ne $manifest.activation) {
    $startupProtocol = $manifest.activation.startup_protocol
}
if ($startupProtocol -ne [int]$DependencyCatalogSchemaVersion) {
    throw 'The packaging recipe must match the sealed startup protocol.'
}
if (($CpuDataCompanion -and ($PackageProfile -ne 'internal' -or -not $SoVitsNativeAssetsLocalOnly)) -or
    ($SoVitsNativeAssetsLocalOnly -and -not $CpuDataCompanion -and $DependencyCatalogSchemaVersion -ne '2')) {
    throw 'CPU companion requires explicit internal profile and SoVitsNativeAssetsLocalOnly; it is not public redistribution approval.'
}
$script:PackagingStage = 'python-discovery'
$python = Resolve-PackagingPython $PythonPath
$pythonInfo = Read-PackagingJson (Invoke-PackagingProcess 'python-version' $python @('-I', '-B', '-c',
    'import json,sys;print(json.dumps({"executable":sys.executable,"version":list(sys.version_info[:3])}))'))
if (-not (Get-PlainAbsolutePath $pythonInfo.executable).Equals($python, [StringComparison]::OrdinalIgnoreCase) -or
    @($pythonInfo.version).Count -ne 3 -or $pythonInfo.version[0] -ne 3 -or $pythonInfo.version[1] -lt 11) {
    throw 'The selected executable must be the verified Python 3.11+ interpreter.'
}
$maintenanceGate = $null
if ($requiresMaintenanceGate) {
    $maintenanceGate = Read-PackagingJson (Invoke-PackagingProcess 'maintenance-gate' $python @('-E', '-s', '-B',
        (Join-Path $PSScriptRoot 'verify_internal_maintenance.py'), '--check-receipt',
        (Get-PlainAbsolutePath $MaintenanceGateReceipt), '--candidate-root', $candidate))
    if ($maintenanceGate.status -cne 'passed' -or $maintenanceGate.candidate_build_id -cne $manifest.build_id) {
        throw 'The maintenance gate does not bind to the sealed installer candidate.'
    }
}
$versionProbe = Invoke-PackagingProcess 'compiler-version' $compiler @('/VERSION')
$version = (Get-Content -LiteralPath $versionProbe.stdout -Raw -Encoding utf8).Trim()
if ($versionProbe.exit_code -ne 0 -or "$version" -cne 'v3.13') {
    throw 'The already cached NSIS 3.13 portable compiler is required.'
}
$helper = Join-Path $candidate 'runtime\maintenance\yichen-updater.exe'
$verified = Invoke-PackagingProcess 'candidate-verify' $helper @('verify', $candidate)
if ($verified.exit_code -ne 0) { throw 'Installer payload inventory verification failed.' }
$layout = $null
$programDefines = @()
if ($programArchive) {
    $commandJavaCatalogArgs = @(if ($OmitCommandJava) { '--omit-command-java' })
    $catalogCheck = Invoke-PackagingProcess 'catalog-v2-verify' $python @('-I', '-B',
        (Join-Path $PSScriptRoot 'generate-dependency-catalog.py'), '--resource-root', $candidate,
        '--schema-version', $DependencyCatalogSchemaVersion, '--check'
        $commandJavaCatalogArgs)
    if ($catalogCheck.exit_code -ne 0) { throw 'Installer requires a verified dependency catalog v2.' }
    $layout = Read-PackagingJson (Invoke-PackagingProcess 'catalog-v2-layout' $python @('-I', '-B',
        (Join-Path $PSScriptRoot 'prepare-signed-update.py'), '--candidate', $candidate,
        '--check-installer-archive', $programArchiveDirectory))
    if ($layout.status -cne 'sealed_catalog_layout_admitted' -or $layout.schema_version -ne 2 -or
        $layout.build_id -cne $manifest.build_id -or $layout.descriptor_sha256 -cnotmatch '^[0-9a-f]{64}$' -or
        ($requiresMaintenanceGate -and $layout.manifest_sha256 -cne $maintenanceGate.candidate_manifest_sha256)) {
        throw 'Installer dependency layout does not bind to the verified candidate.'
    }
    $descriptor = Join-Path $script:PackagingEvidence 'installer-program.json'
    [IO.File]::Copy((Join-Path $programArchiveDirectory 'installer-program.json'), $descriptor, $false)
    if ((Get-FileHash -LiteralPath $descriptor -Algorithm SHA256).Hash.ToLowerInvariant() -cne $layout.descriptor_sha256) {
        throw 'The installer archive descriptor changed before the compiler snapshot.'
    }
    $programDefines = @('/DPAYLOAD_PROGRAM_ARCHIVE=1', "/DPAYLOAD_PROGRAM_DESCRIPTOR=$descriptor",
        "/DPAYLOAD_PROGRAM_DESCRIPTOR_SHA256=$($layout.descriptor_sha256)")
}
$interface = Read-PackagingJson (Invoke-PackagingProcess 'installer-interface' $helper @('installer-interface'))
if ($interface.schema_version -ne 1 -or $interface.scope -ne 'whole_release_program_only' -or
    -not (Test-InstallerCommands $interface) -or
    $interface.PSObject.Properties.Name -notcontains 'dependency_report_utf16le' -or
    $interface.dependency_report_utf16le -isnot [bool] -or -not $interface.dependency_report_utf16le -or
    $interface.PSObject.Properties.Name -notcontains 'automatic_installation_backup_v1' -or
    $interface.automatic_installation_backup_v1 -isnot [bool] -or -not $interface.automatic_installation_backup_v1 -or
    $interface.PSObject.Properties.Name -notcontains 'installer_cleanup_recovery_result_v1' -or
    $interface.installer_cleanup_recovery_result_v1 -isnot [bool] -or -not $interface.installer_cleanup_recovery_result_v1 -or
    $interface.PSObject.Properties.Name -notcontains 'installer_stage_progress_v1' -or
    $interface.installer_stage_progress_v1 -isnot [bool] -or -not $interface.installer_stage_progress_v1 -or
    $interface.PSObject.Properties.Name -notcontains 'backup_retention_confirmation_v1' -or
    $interface.backup_retention_confirmation_v1 -isnot [bool] -or -not $interface.backup_retention_confirmation_v1 -or
    $manifest.build_id -notmatch '^[0-9a-f]{64}$') {
    throw 'Installer helper interface or sealed build binding is unsupported.'
}
if ($programArchive -and ($interface.PSObject.Properties.Name -notcontains 'whole_program_archive_v1' -or
    $interface.whole_program_archive_v1 -isnot [bool] -or -not $interface.whole_program_archive_v1)) {
    throw 'The v2 installer requires native whole-program archive preparation.'
}
if ($programArchive -and ($interface.PSObject.Properties.Name -notcontains 'installer_measured_progress_v1' -or
    $interface.installer_measured_progress_v1 -isnot [bool] -or -not $interface.installer_measured_progress_v1)) {
    throw 'The v2 installer requires native payload lookup and measured progress.'
}
if ($programArchive -and ($interface.PSObject.Properties.Name -notcontains 'verified_program_archive_v1' -or
    $interface.verified_program_archive_v1 -isnot [bool] -or -not $interface.verified_program_archive_v1)) {
    throw 'The v2 installer requires single-process verified archive installation and update.'
}
if ($programArchive -and ($interface.PSObject.Properties.Name -notcontains 'repair_same_build_v1' -or
    $interface.repair_same_build_v1 -isnot [bool] -or -not $interface.repair_same_build_v1)) {
    throw 'The v2 installer requires interactive exact-build program repair.'
}
$freshOnly = $PackageProfile -eq 'internal' -and $manifest.release_role -eq 'baseline'
if ($programArchive -and -not $freshOnly -and ($interface.PSObject.Properties.Name -notcontains 'installer_pending_setup_recovery_v1' -or
    $interface.installer_pending_setup_recovery_v1 -isnot [bool] -or -not $interface.installer_pending_setup_recovery_v1)) {
    throw 'The v2 installer requires interactive recovery bound to the original Setup archive.'
}
$cpuData = $null
$cpuCache = $null
$cpuDefines = @('/DPAYLOAD_CPU_DATA=0')
if ($CpuDataCompanion) {
    if ($interface.PSObject.Properties.Name -notcontains 'cpu_data_companion_v1' -or
        $interface.cpu_data_companion_v1 -isnot [bool] -or -not $interface.cpu_data_companion_v1) {
        throw 'Installer helper must support strict CPU companion assembly.'
    }
    $readiness = Read-PackagingJson (Invoke-PackagingProcess 'cpu-readiness' $helper @('check-dependencies', $candidate, 'cpu', '--json'))
    if ($readiness.PSObject.Properties.Name -notcontains 'cpu_sovits_required_files_ready' -or
        $readiness.cpu_sovits_required_files_ready -isnot [bool] -or -not $readiness.cpu_sovits_required_files_ready) {
        throw 'CPU installer candidate is missing or has changed required SoVITS files.'
    }
    if (-not $readiness.selected_profile_ready) {
        Write-Warning 'Core and required CPU files are verified; other selected dependencies or redistribution review are not ready. See dependency report.'
    }
}
$provenanceArgs = @((Join-Path $PSScriptRoot 'release_provenance.py'), 'validate-packaging', '--candidate-root', $candidate,
    '--compiler-path', $compiler, '--output-exe', $output, '--package-profile', $PackageProfile,
    '--evidence-root', $script:PackagingEvidence)
if ($CpuDataCompanion) { $provenanceArgs += '--cpu-data-companion' }
if ($SoVitsNativeAssetsLocalOnly) { $provenanceArgs += '--assets-local-only' }
if ($PackagingRecipe) { $provenanceArgs += @('--recipe', (Get-PlainAbsolutePath $PackagingRecipe)) }
if ($SourceExportReceipt) {
    $provenanceArgs += @('--source-export-receipt', (Get-PlainAbsolutePath $SourceExportReceipt), '--source-export-sha256', $SourceExportSha256)
}
$packagingProvenance = Read-PackagingJson (Invoke-PackagingProcess 'packaging-provenance-before' $python $provenanceArgs)
if ($requiresMaintenanceGate -and $packagingProvenance.candidate_manifest_sha256 -cne $maintenanceGate.candidate_manifest_sha256) {
    throw 'The candidate manifest changed after the internal v2 maintenance gate.'
}
$initialProvenance = Join-Path $script:PackagingEvidence 'packaging-provenance.initial.json'
Write-NewPackagingJson $initialProvenance $packagingProvenance
if ($CpuDataCompanion) {
    $cacheObservation = Join-Path $script:PackagingEvidence 'cpu-cache.json'
    $cpuArgs = @((Join-Path $PSScriptRoot 'installer_cpu_companion.py'), '--candidate-root', $candidate,
        '--output', ($output + '.cpu-data.zip'), '--assets-local-only', '--cache-policy', $CpuCompanionCachePolicy,
        '--cache-observation-output', $cacheObservation)
    if ($CpuCompanionCacheRoot) { $cpuArgs += @('--cache-root', (Get-PlainAbsolutePath $CpuCompanionCacheRoot)) }
    if ($CpuCompanionSourceInstaller) { $cpuArgs += @('--source-installer', (Get-PlainAbsolutePath $CpuCompanionSourceInstaller)) }
    $cpuData = Read-PackagingJson (Invoke-PackagingProcess 'cpu-companion' $python $cpuArgs)
    $cpuCache = Get-Content -LiteralPath $cacheObservation -Raw -Encoding utf8 | ConvertFrom-Json -Depth 32
    if ($cpuCache.schema_version -ne 1 -or $cpuCache.status -cne 'completed' -or
        $cpuCache.archive_sha256 -cne $cpuData.sha256 -or $cpuCache.archive_length -ne $cpuData.length) {
        throw 'CPU cache observation does not bind the created companion.'
    }
    if ($cpuData.build_id -cne $manifest.build_id -or $cpuData.sha256 -notmatch '^[0-9a-f]{64}$' -or
        $cpuData.length -le 0 -or $cpuData.file_suffix -cne '.cpu-data.zip') { throw 'CPU companion build binding is invalid.' }
    $cpuDefines = @('/DPAYLOAD_CPU_DATA=1', "/DPAYLOAD_CPU_DATA_SHA256=$($cpuData.sha256)", "/DPAYLOAD_CPU_DATA_LENGTH=$($cpuData.length)")
}
$script:PackagingStage = 'payload-size'
$sizeWatch = [Diagnostics.Stopwatch]::StartNew()
$payloadSize = Get-InstallerPayloadSize $candidate
$temporaryBytes = $payloadSize.required_bytes
$externalUpdateTemporaryBytes = $temporaryBytes
if ($programArchive) {
    if ($layout.program.expanded_size_bytes -ne $payloadSize.bytes) { throw 'Program archive and candidate sizes do not match.' }
    $assemblyBytes = if ($layout.program.format -eq '7zip_split_zip') { [long]$layout.program.size_bytes } else { 0L }
    # The full program expands only in the native target stage. Temp holds the optional assembly and preview metadata.
    $helperBytes = [long](Get-Item -LiteralPath $helper).Length
    $descriptorBytes = [long](Get-Item -LiteralPath $descriptor).Length
    $manifestBytes = [long](Get-Item -LiteralPath $manifestPath).Length
    $temporaryBytes = $assemblyBytes + $payloadSize.headroom_bytes + (2L * $helperBytes) + $descriptorBytes + $manifestBytes
    $externalUpdateTemporaryBytes = $payloadSize.required_bytes + $assemblyBytes + $helperBytes + $descriptorBytes
}
$temporaryKib = [long][Math]::Ceiling($temporaryBytes / 1024.0)
$externalUpdateTemporaryKib = [long][Math]::Ceiling($externalUpdateTemporaryBytes / 1024.0)
Write-PackagingEvent @{ stage = 'payload-size'; event = 'completed'; duration_ms = $sizeWatch.Elapsed.TotalMilliseconds;
    file_count = $payloadSize.files; uncompressed_bytes = $payloadSize.bytes; utc = [DateTime]::UtcNow.ToString('o') }
$internalFlag = if ($PackageProfile -eq 'internal') { 1 } else { 0 }
$freshFlag = if ($freshOnly) { 1 } else { 0 }
. (Join-Path $PSScriptRoot 'windows-release-policy.ps1')
$windows11Flag = if (Test-Windows11Release $manifest.version) { 1 } else { 0 }
$fileVersion = ($manifest.version -replace '[-+].*$', '') + '.0'
$compileArgs = @('/NOCONFIG', '/INPUTCHARSET', 'UTF8', '/V3') + $cpuDefines + $programDefines + @("/DPAYLOAD_INTERNAL=$internalFlag",
    "/DPAYLOAD_FRESH_ONLY=$freshFlag", "/DPAYLOAD_VERSION=$($manifest.version)", "/DPAYLOAD_FILE_VERSION=$fileVersion", "/DPAYLOAD_REQUIRES_WINDOWS_11=$windows11Flag",
    "/DPAYLOAD_ROOT=$candidate", "/DPAYLOAD_BUILD_ID=$($manifest.build_id)", "/DPAYLOAD_REQUIRED_BYTES=$($payloadSize.required_bytes)",
    "/DPAYLOAD_TEMPORARY_REQUIRED_BYTES=$temporaryBytes", "/DPAYLOAD_TEMPORARY_REQUIRED_KIB=$temporaryKib",
    "/DPAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_BYTES=$externalUpdateTemporaryBytes",
    "/DPAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_KIB=$externalUpdateTemporaryKib",
    "/DPAYLOAD_REQUIRED_KIB=$($payloadSize.required_kib)", "/DOUTPUT_EXE=$output", (Join-Path $PSScriptRoot 'windows-test-installer.nsi'))
$compiled = Invoke-PackagingProcess 'nsis-compile' $compiler $compileArgs
if ($compiled.exit_code -ne 0 -or -not (Test-Path -LiteralPath $output -PathType Leaf)) {
    throw 'NSIS test installer compilation failed. Preserve its diagnostics; do not distribute the output.'
}
$finalProvenance = Read-PackagingJson (Invoke-PackagingProcess 'packaging-provenance-after' $python ($provenanceArgs + @('--expected-provenance', $initialProvenance)))
$script:PackagingStage = 'compiled-receipt'
$receipt = [ordered]@{
    schema_version = 2
    status = 'compiled_not_runtime_accepted'
    kind = 'fresh_or_managed_program_update_test_installer'
    package_profile = $PackageProfile
    version = $manifest.version
    release_channel = if ($PackageProfile -eq 'internal') { 'internal' } else { $null }
    release_role = if ($PackageProfile -eq 'internal') { $manifest.release_role } else { $null }
    fresh_only = $freshOnly
    publisher_signature_claimed = $false
    build_id = $manifest.build_id
    source_root = $candidate
    compiler_version = "$version"
    output = $output
    length = (Get-Item -LiteralPath $output).Length
    sha256 = (Get-FileHash -LiteralPath $output -Algorithm SHA256).Hash.ToLowerInvariant()
    cpu_data_companion = $cpuData
    cpu_companion_cache = $cpuCache
    startup_protocol = $startupProtocol
    program_archive = $layout
    human_install_payload_directory = if ($programArchive) { 'payload' } else { $null }
    packaging_recipe = $finalProvenance
    packaging_evidence_root = $script:PackagingEvidence
    payload_uncompressed_bytes = $payloadSize.bytes
    payload_file_count = $payloadSize.files
    space_headroom_bytes_per_copy = $payloadSize.headroom_bytes
    target_program_required_kib = $payloadSize.required_kib
    temporary_payload_required_bytes = $temporaryBytes
    explicit_external_update_temporary_required_bytes = $externalUpdateTemporaryBytes
    # Historical field name; whole-archive recipes now budget metadata and optional archive assembly instead of a second expanded payload.
    same_volume_two_payloads_and_headroom_kib = $temporaryKib + $payloadSize.kib
    space_check_is_reservation = $false
    fresh_overwrite_existing = $false
    update_existing_managed_installation = -not $freshOnly
    update_existing_flat_default_installation = -not $freshOnly
    update_unmapped_external_data = $false
    update_scope = 'whole_release_program_only'
    installer_interface_schema_version = $interface.schema_version
    installer_diagnostic_schema_version = 1
    backup_retention_confirmation_v1 = $interface.backup_retention_confirmation_v1
    silent_update_retention_offer = 'requires_interactive_confirmation'
    verified_program_archive_v1 = $programArchive -and $interface.verified_program_archive_v1
    repair_same_build_v1 = $programArchive -and $interface.repair_same_build_v1
    installer_pending_setup_recovery_v1 = $programArchive -and -not $freshOnly -and $interface.installer_pending_setup_recovery_v1
    update_data_root_input = $false
    update_os_privilege_elevation = $false
    update_automatic_process_termination = $false
    automatic_dependency_install = $false
    automatic_application_start = @{ fresh = $false; update_after_commit = $true; repair = $false }
    exit_codes = @{
        installed_or_update_committed = 0; refused_or_blocked = 2; installed_dependency_not_ready = 3
        update_committed_warning = 10; update_rolled_back = 20; update_uncertain = 30; repair_cancelled = 3
    }
    silent_update = '/S /UPDATE /TARGET=<existing-installation> /RECEIPT=<new-preview.json> /RESULT=<new-result.json> /CONFIRMUPDATE [/BACKUP=<independent-existing-directory>]'
}
if ($requiresMaintenanceGate) { $receipt.maintenance_gate = $maintenanceGate }
Write-NewPackagingJson ($output + '.json') $receipt
Write-NewPackagingJson (Join-Path $script:PackagingEvidence 'packaging-result.json') @{
    schema_version = 1; status = 'compiled_not_runtime_accepted'; business_runtime_accepted = $false
    build_id = $manifest.build_id; output = $output; compiled_receipt = ($output + '.json')
    duration_ms = $packagingWatch.Elapsed.TotalMilliseconds
}
Write-Output "Test installer compiled: $output"
} catch {
    Write-NewPackagingJson (Join-Path $script:PackagingEvidence 'packaging-failure.json') @{
        schema_version = 1; status = 'failed_or_unknown'; stage = $script:PackagingStage
        error_code = 'release.packaging_failed'; business_runtime_accepted = $false
        output = $output; events = (Join-Path $script:PackagingEvidence 'events.jsonl')
        duration_ms = $packagingWatch.Elapsed.TotalMilliseconds
    }
    throw
} finally { $script:PackagingEventStream.Dispose() }
