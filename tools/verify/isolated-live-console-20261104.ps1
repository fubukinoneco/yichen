[CmdletBinding()]
param(
    [ValidateSet('Probe', 'Driver')][string]$Mode = 'Probe',
    [string]$Executable,
    [string]$RunRoot,
    [string]$Python,
    [string]$Playwright
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$guardEntered = $false

try {
    if (-not $IsWindows) { throw 'isolated_console.windows_required' }
    $workspace = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
    $node = (Get-Command node.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    $childArguments = [Collections.Generic.List[string]]::new()
    if ($Mode -eq 'Probe') {
        if ($Executable -or $RunRoot -or $Python -or $Playwright) { throw 'isolated_console.probe_arguments_invalid' }
        $childArguments.Add((Join-Path $PSScriptRoot 'isolated-console-probe-20261104.mjs'))
    } else {
        if (-not $Executable -or -not $RunRoot -or -not $Python) { throw 'isolated_console.driver_arguments_required' }
        $childArguments.Add((Join-Path $PSScriptRoot 'isolated-live-acceptance-20261104.mjs'))
        foreach ($argument in @('--execute-live', '--executable', $Executable, '--run-root', $RunRoot, '--python', $Python)) {
            $childArguments.Add($argument)
        }
        if ($Playwright) { $childArguments.Add('--playwright'); $childArguments.Add($Playwright) }
    }
    Add-Type -Path (Join-Path $PSScriptRoot 'isolated-live-console-20261104.cs')
    $guardEntered = $true
    $result = [YichenIsolatedConsole20261104]::Run($node, $childArguments.ToArray(), $workspace, $Mode -eq 'Probe')
    exit $result
} catch {
    $started = if ($guardEntered) { 'null' } else { 'false' }
    [Console]::Error.WriteLine('{"event":"console_guard_rejected","code":"isolated_console.setup_failed","child_started":' + $started + '}')
    exit 2
}
