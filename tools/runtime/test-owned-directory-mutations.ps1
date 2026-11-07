#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CompilerArtifactLog,
    [Parameter(Mandatory)][string]$PostgresRuntime,
    [Parameter(Mandatory)][string]$FileWorker,
    [Parameter(Mandatory)][string]$ReceiptRoot,
    [Parameter(Mandatory)][ValidateSet('Y:\')][string]$OwnedDrive
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$workspace = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$stages = [System.Collections.Generic.List[object]]::new()
$failure = $null
$receiptOwned = $false
$gates = @(
    @{ name = 'move'; target = 'directory_move_windows'; base = 'directory-move-20261010';
        setup = 'prepare_directory_move_owned_ready_fixture';
        business = 'owner_directory_moves_over_256_registered_locations_invalidate_old_rules_and_keep_original_receipts';
        marker = 'directory-move-owned-bootstrap.json'; prefix = 'YICHEN_DIRECTORY_MOVE' },
    @{ name = 'recycle'; target = 'directory_recycle_windows'; base = 'directory-recycle-20261010';
        setup = 'prepare_directory_recycle_owned_ready_fixture';
        business = 'owner_directory_recycle_restore_keep_original_entities_rules_and_unknown_receipts';
        marker = 'directory-recycle-owned-bootstrap.json'; prefix = 'YICHEN_DIRECTORY_RECYCLE' },
    @{ name = 'purge'; target = 'directory_purge_windows'; base = 'directory-purge-20261011';
        setup = 'scenarios::prepare_directory_purge_owned_ready_fixture';
        business = 'scenarios::owner_directory_purge_bounds_native_steps_preserves_receipts_and_releases_fifo';
        marker = 'directory-purge-owned-bootstrap.json'; prefix = 'YICHEN_DIRECTORY_PURGE' }
)

function Comparable-Path([string]$Path) {
    if ($Path.StartsWith('\\?\UNC\', [System.StringComparison]::OrdinalIgnoreCase)) {
        $Path = '\\' + $Path.Substring(8)
    } elseif ($Path.StartsWith('\\?\', [System.StringComparison]::OrdinalIgnoreCase)) {
        $Path = $Path.Substring(4)
    }
    return [System.IO.Path]::GetFullPath($Path).TrimEnd('\')
}

function Assert-WorkspaceChild([string]$Path, [string]$Parent) {
    $resolved = Comparable-Path $Path
    $parentResolved = (Comparable-Path $Parent) + '\'
    if (-not $resolved.StartsWith($parentResolved, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Path escaped its owned parent: $resolved"
    }
    $ancestor = $resolved
    while ($ancestor -and $ancestor.StartsWith($workspace, [System.StringComparison]::OrdinalIgnoreCase)) {
        if (Test-Path -LiteralPath $ancestor) {
            if (((Get-Item -LiteralPath $ancestor -Force).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Owned path has a reparse-point ancestor: $ancestor"
            }
        }
        $ancestor = Split-Path -Parent $ancestor
    }
    return $resolved
}

function Write-Receipt {
    if ($receiptOwned) {
        [ordered]@{
            packet = 'owned-directory-mutations'; runtime = $PostgresRuntime; worker = $FileWorker; owned_drive = $OwnedDrive
            failure = $failure; observed_at_utc = [DateTime]::UtcNow.ToString('o'); stages = $stages.ToArray()
            boundaries = 'Only fresh owned fixtures. Setup is not business. No retry, kill, process scan, App or existing database.'
        } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $ReceiptRoot 'receipt.json') -Encoding utf8
    }
}

function Find-Harness([object[]]$Artifacts, [string]$Target) {
    $paths = @($Artifacts | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.target.name -eq $Target -and $_.executable
    } | Select-Object -ExpandProperty executable -Unique)
    if ($paths.Count -ne 1 -or -not (Test-Path -LiteralPath $paths[0] -PathType Leaf)) {
        throw "Fresh compiler JSON must identify one harness for $Target."
    }
    return Comparable-Path $paths[0]
}

function Invoke-OwnedHarness([string]$Name, [string]$Harness, [string]$Exact, [hashtable]$Environment) {
    $stage = [ordered]@{
        name = $Name; exact = $Exact; harness = $Harness; pid = $null; actual_harness_exit = $false
        exit_code = $null; elapsed_seconds = $null; diagnostic_boundary_crossed = $false
        stdout = Join-Path $ReceiptRoot "$Name.stdout.log"; stderr = Join-Path $ReceiptRoot "$Name.stderr.log"
        stream_failure = $null; phase = 'not_started';
        kind = $(if ($Name.EndsWith('-setup')) { 'setup_only' } else { 'original_business' })
    }
    $stages.Add($stage)
    $process = [System.Diagnostics.Process]::new()
    $process.StartInfo = [System.Diagnostics.ProcessStartInfo]::new($Harness)
    $process.StartInfo.WorkingDirectory = $workspace
    $process.StartInfo.UseShellExecute = $false
    $process.StartInfo.CreateNoWindow = $true
    $process.StartInfo.RedirectStandardOutput = $true
    $process.StartInfo.RedirectStandardError = $true
    foreach ($arg in @($Exact, '--ignored', '--exact', '--nocapture', '--test-threads=1')) {
        $process.StartInfo.ArgumentList.Add($arg)
    }
    foreach ($gate in $gates) { [void]$process.StartInfo.Environment.Remove($gate.prefix + '_READY_ROOT') }
    foreach ($key in $Environment.Keys) { $process.StartInfo.Environment[$key] = $Environment[$key] }
    $stdout = $null; $stderr = $null; $stdoutCopy = $null; $stderrCopy = $null
    $started = $false
    $watch = [System.Diagnostics.Stopwatch]::new()
    try {
        # Create the exact live setup log before the harness canonicalizes it.
        $stdout = [System.IO.FileStream]::new($stage.stdout, 'CreateNew', 'Write', 'Read', 1, 'Asynchronous')
        $stderr = [System.IO.FileStream]::new($stage.stderr, 'CreateNew', 'Write', 'Read', 1, 'Asynchronous')
        $watch.Start()
        if (-not $process.Start()) { throw "Failed to start $Name." }
        $started = $true; $stage.pid = $process.Id; $stage.phase = 'running'
        $stdoutCopy = $process.StandardOutput.BaseStream.CopyToAsync($stdout)
        $stderrCopy = $process.StandardError.BaseStream.CopyToAsync($stderr)
        if (-not $process.WaitForExit(45000)) {
            Write-Host "$Name diagnosis45 pid=$($stage.pid) stdout=$($stage.stdout) stderr=$($stage.stderr)"
            if (-not $process.WaitForExit(75000)) {
                $stage.diagnostic_boundary_crossed = $true; $stage.phase = 'pending_owned_exit'
                Write-Receipt
                if ($stage.kind -eq 'setup_only') {
                    Write-Host "$Name pending_owned_exit120 pid=$($stage.pid); setup eligibility closed, no seal or business. Notify root now; original process ownership retained."
                } else {
                    Write-Host "$Name business_diagnosis120 pid=$($stage.pid) stdout=$($stage.stdout) stderr=$($stage.stderr); notify root now for chain diagnosis, not a performance failure. Original process ownership retained."
                }
                # Retain the original process without retry or kill. Late setup cannot regain eligibility.
                $process.WaitForExit()
            }
        }
        $watch.Stop()
        $stage.elapsed_seconds = $watch.Elapsed.TotalSeconds
        $stage.actual_harness_exit = $true; $stage.exit_code = $process.ExitCode; $stage.phase = 'natural_exit'
    } finally {
        if ($started -and -not $stage.actual_harness_exit) {
            $stage.phase = 'pending_owned_exit_after_error'
            Write-Host "$Name pending_owned_exit_after_error pid=$($stage.pid); retaining the original process, no kill."
            $process.WaitForExit()
            $watch.Stop(); $stage.elapsed_seconds = $watch.Elapsed.TotalSeconds
            $stage.actual_harness_exit = $true; $stage.exit_code = $process.ExitCode; $stage.phase = 'natural_exit_after_error'
        }
        try {
            if ($stdoutCopy) { [void]($stdoutCopy.GetAwaiter().GetResult()) }
            if ($stderrCopy) { [void]($stderrCopy.GetAwaiter().GetResult()) }
        } catch { $stage.stream_failure = $_.Exception.Message }
        if ($stdout) { $stdout.Dispose() }
        if ($stderr) { $stderr.Dispose() }
        $process.Dispose()
        Write-Receipt
    }
    if ($stage.kind -eq 'setup_only' -and ($stage.diagnostic_boundary_crossed -or $stage.elapsed_seconds -ge 120)) {
        throw "$Name crossed the 120s setup eligibility boundary; natural exit retained, no seal or next gate."
    }
    if (-not $stage.actual_harness_exit -or $stage.exit_code -ne 0 -or $stage.stream_failure) {
        throw "$Name failed; no retry or next gate."
    }
    $summary = [regex]::Match((Get-Content -LiteralPath $stage.stdout -Raw -Encoding utf8),
        'test result: ok\.\s+1 passed;\s+0 failed;\s+0 ignored;')
    if (-not $summary.Success) { throw "$Name did not execute exactly one original passing test." }
    Write-Host "$Name natural_exit pid=$($stage.pid) exit=0 exact_tests=1"
    return $stage
}

function Seal-OwnedSetup([hashtable]$Gate, [object]$Setup) {
    $exitPath = [System.IO.Path]::ChangeExtension($Setup.stdout, 'initdb-exit.json')
    $exit = Get-Content -LiteralPath $exitPath -Raw -Encoding utf8 | ConvertFrom-Json
    $root = Assert-WorkspaceChild $exit.root (Join-Path $workspace ".validation\$($Gate.base)")
    $base = Comparable-Path (Join-Path $workspace ".validation\$($Gate.base)")
    if ((Split-Path -Parent $root) -ne $base -or (Split-Path -Leaf $root) -cnotmatch '^domain-[0-9a-f]{32}$') {
        throw 'Setup receipt is not this gate''s direct fresh domain nonce.'
    }
    $nonce = (Split-Path -Leaf $root).Substring(7)
    $lockPath = Join-Path $root "$($Gate.base)-running.lock"
    $held = [System.IO.File]::Open($lockPath, 'CreateNew', 'Write', 'None')
    try {
        $markerPath = Join-Path $root $Gate.marker
        $marker = Get-Content -LiteralPath $markerPath -Raw -Encoding utf8 | ConvertFrom-Json
        if ($exit.version -ne 1 -or $exit.phase -cne 'initdb_exited' -or
            $exit.gate -cne $Gate.business -or $exit.nonce -cne $nonce -or
            $marker.version -ne 1 -or $marker.gate -cne $Gate.business -or $marker.nonce -cne $nonce -or
            (Comparable-Path $marker.root) -ne $root -or
            (Comparable-Path $exit.runtime_root) -ne $PostgresRuntime -or
            (Comparable-Path $marker.runtime_root) -ne $PostgresRuntime -or
            (Comparable-Path $exit.initialization_log) -ne (Comparable-Path $Setup.stdout) -or
            (Comparable-Path $marker.initialization_log) -ne (Comparable-Path $Setup.stdout)) {
            throw 'Current nonce/root/runtime/raw setup bindings do not match.'
        }
        if ($marker.phase -cne 'initialized_business_not_started' -or $marker.initialization_failure -ne $null -or
            $marker.runtime_version -cne 'postgres (PostgreSQL) 17.10' -or $marker.cluster_major -cne '17' -or
            $marker.initialization_elapsed_ms -ge 120000 -or $marker.original_processes_exited -ne $false -or
            -not $Setup.actual_harness_exit -or $Setup.exit_code -ne 0 -or
            $marker.original_test_pid -ne $Setup.pid -or $exit.original_test_pid -ne $Setup.pid -or
            $exit.original_initdb_pid -le 0 -or $exit.original_initdb_pid -eq $Setup.pid -or
            $marker.original_initdb_pid -ne $exit.original_initdb_pid -or
            $exit.initdb_success -ne $true -or $exit.initdb_exit_code -ne 0) {
            throw 'Both actual original process exits and untouched timely setup are required to seal.'
        }
        if ((Test-Path -LiteralPath (Join-Path $root 'files')) -or
            (Test-Path -LiteralPath (Join-Path $root 'cluster\postmaster.pid'))) {
            throw 'The setup root already has business files or a postmaster marker.'
        }
        $marker.original_processes_exited = $true
        $marker | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $markerPath -Encoding utf8NoBOM
        $Setup['ready_root'] = $root; $Setup['original_initdb_pid'] = $exit.original_initdb_pid
        $Setup['original_processes_exited_sealed'] = $true; $Setup['initdb_exit_receipt'] = $exitPath
        Write-Receipt
    } finally {
        $held.Dispose()
        [System.IO.File]::Delete($lockPath)
    }
    return $root
}

try {
    $ReceiptRoot = Assert-WorkspaceChild $ReceiptRoot (Join-Path $workspace '.validation')
    if (Test-Path -LiteralPath $ReceiptRoot) { throw 'Refusing an existing receipt root.' }
    $PostgresRuntime = Comparable-Path (Resolve-Path -LiteralPath $PostgresRuntime).Path
    $FileWorker = Comparable-Path (Resolve-Path -LiteralPath $FileWorker).Path
    if (-not (Test-Path -LiteralPath $FileWorker -PathType Leaf) -or
        -not (Test-Path -LiteralPath (Join-Path $PostgresRuntime 'bin\initdb.exe') -PathType Leaf)) {
        throw 'The existing normal worker file and prepared runtime directory are required.'
    }
    $manifest = Get-Content -LiteralPath (Join-Path (Split-Path -Parent $FileWorker) 'file-worker-manifest.json') -Raw | ConvertFrom-Json
    $protocolSource = Get-Content -LiteralPath (Join-Path $workspace 'crates\yichen-file-worker\src\build_info.rs') -Raw
    $versionMatch = [regex]::Match($protocolSource, '(?m)^pub const FILE_WORKER_PROTOCOL_VERSION: u32 = ([0-9]+);$')
    if (-not $versionMatch.Success) { throw 'The frozen source ABI must be explicit.' }
    $protocolVersion = [int]$versionMatch.Groups[1].Value
    if ($manifest.build.protocol_version -ne $protocolVersion -or $manifest.build.profile -cne 'release' -or
        $manifest.build.worker_proof -ne $false -or $manifest.build.read_diagnostics -ne $false) {
        throw 'Only a matching frozen-source normal production worker is admitted.'
    }
    $artifacts = @(Get-Content -LiteralPath $CompilerArtifactLog | ForEach-Object { $_ | ConvertFrom-Json })
    foreach ($gate in $gates) { $gate.harness = Find-Harness $artifacts $gate.target }
    [void][System.IO.Directory]::CreateDirectory($ReceiptRoot)
    $receiptOwned = $true
    foreach ($gate in $gates) {
        $environment = @{ YICHEN_POSTGRES_RUNTIME = $PostgresRuntime; YICHEN_FILE_WORKER_EXE = $FileWorker; YICHEN_TEST_LOCAL_FILE_DRIVE = $OwnedDrive }
        $environment[$gate.prefix + '_SETUP_LOG'] = Join-Path $ReceiptRoot "$($gate.name)-setup.stdout.log"
        $setup = Invoke-OwnedHarness "$($gate.name)-setup" $gate.harness $gate.setup $environment
        $ready = Seal-OwnedSetup $gate $setup
        $environment[$gate.prefix + '_READY_ROOT'] = $ready
        [void](Invoke-OwnedHarness "$($gate.name)-business" $gate.harness $gate.business $environment)
    }
} catch {
    $failure = $_.Exception.Message
    Write-Output "owned_directory_packet_failed=$failure"
} finally { Write-Receipt }
if ($failure) { throw $failure }
