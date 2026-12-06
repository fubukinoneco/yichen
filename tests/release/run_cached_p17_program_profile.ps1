#requires -Version 7.0
param(
    [Parameter(Mandatory = $true)]
    [string]$Executable
)

$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$releaseTests = [IO.Path]::GetFullPath((Join-Path $repo 'target/release/deps'))
$binary = Get-Item -LiteralPath $Executable
if ($binary -isnot [IO.FileInfo] -or $binary.LinkType -or $binary.DirectoryName -ine $releaseTests -or
    $binary.Name -cnotmatch '^yichen_maintenance-[a-f0-9]+\.exe$') {
    throw 'Use the optimized library test executable reported by cargo test --release --lib --no-run.'
}

$busy = Get-Process -Name 'cargo','rustc','robocopy','yichen_maintenance-*' -ErrorAction SilentlyContinue
if ($busy) {
    throw 'Wait for the other Cargo, maintenance test, and Robocopy processes to finish; none were stopped.'
}

$runId = [Guid]::NewGuid().ToString('N')
$fixture = Join-Path $repo ".validation/p17-prof-$runId"
$start = [Diagnostics.ProcessStartInfo]::new($binary.FullName)
$start.WorkingDirectory = $repo
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.Environment['YICHEN_P17_PROFILE_RUN_ID'] = $runId
foreach ($argument in @('installer_program::profile::cached_p17_program_stage_profile',
        '--exact', '--ignored', '--nocapture', '--test-threads=1')) {
    $start.ArgumentList.Add($argument)
}

Write-Output "p17 profile (45 minute maximum): $fixture"
$process = [Diagnostics.Process]::Start($start)
try {
    if (-not $process.WaitForExit(2700000)) {
        # This Process is the test we created, not a looked-up or reused PID.
        # Its only subprocess is the fixture's system DAT copier.
        try {
            $process.Kill($true)
        } catch [InvalidOperationException] {
            if (-not $process.HasExited) { throw }
        }
        $null = $process.WaitForExit(10000)
        throw "p17 profile exceeded 45 minutes; partial evidence retained in $fixture"
    }
    if ($process.ExitCode -ne 0) {
        throw "p17 profile failed (exit $($process.ExitCode)); evidence location: $fixture"
    }
    $outcome = Get-Content -LiteralPath (Join-Path $fixture 'profile.jsonl') -Tail 1 | ConvertFrom-Json
    if ($outcome.event -ne 'outcome' -or $outcome.ok -ne $true) {
        throw "p17 profile has no verified success record: $fixture"
    }
    Write-Output "p17 profile completed: $fixture"
} finally {
    $process.Dispose()
}
