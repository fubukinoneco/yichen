param(
    [Parameter(Mandatory)][int]$ProcessId,
    [Parameter(Mandatory)][string]$ExpectedExecutable,
    [Parameter(Mandatory)][string]$ExpectedStartTicks,
    [Parameter(Mandatory)][string]$ReadyFile,
    [Parameter(Mandatory)][string]$ResultFile
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
function Write-NewJson($Path, $Value) {
    $bytes = [Text.Encoding]::UTF8.GetBytes(($Value | ConvertTo-Json -Depth 5 -Compress))
    $stream = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    try { $stream.Write($bytes, 0, $bytes.Length); $stream.Flush() } finally { $stream.Dispose() }
}
function Path-Key([string]$Path) {
    if ($Path.StartsWith('\\?\')) { $Path = $Path.Substring(4) }
    return [IO.Path]::GetFullPath($Path).TrimEnd('\')
}
$process = $null
$result = [ordered]@{ status='unknown'; pid=$ProcessId; natural_exit_code=$null; timed_out=$false }
try {
    $process = Get-Process -Id $ProcessId -ErrorAction Stop
    $null = $process.Handle
    if ((Path-Key $process.MainModule.FileName) -ine (Path-Key $ExpectedExecutable) -or
        $process.StartTime.ToUniversalTime().Ticks.ToString() -cne $ExpectedStartTicks -or $process.HasExited) {
        throw 'Owned process binding changed or exited before observation.'
    }
    Write-NewJson $ReadyFile ([ordered]@{ status='pinned'; pid=$ProcessId; executable=$process.MainModule.FileName;
        creation_ticks_utc=$ExpectedStartTicks })
    if (-not $process.WaitForExit(90000)) {
        $result.status='unknown'; $result.timed_out=$true
    } else {
        $result.status='exited'; $result.natural_exit_code=$process.ExitCode
    }
} catch { $result.status='observation_failed'; $result.error='test.owned_process_observation_failed' }
finally {
    Write-NewJson $ResultFile $result
    if ($null -ne $process) { $process.Dispose() }
}
if ($result.status -ne 'exited') { exit 1 }
