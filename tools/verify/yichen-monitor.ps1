#requires -Version 7.0
<#
.SYNOPSIS
    On-demand monitor for the running YiChen desktop build via the native Beichen Hub
    Agent Bridge (易辰控制接口). Pull-based: every invocation discovers the bridge
    endpoint fresh (port/token rotate per app start) and reads exactly what you asked.

.DESCRIPTION
    This is a thin friendly wrapper around the first-party native control client
    core/beichen_hub/tools/agent_control/build_monitor.py (and bridge_client.py).
    It never polls, never sleeps, and keeps no running state.

    Build root is the deployment directory that contains data/system/agent-bridge/endpoint.json.
    Defaults to the currently running v0.2 Windows build.

.EXAMPLE
    .\tools\verify\yichen-monitor.ps1
    .\tools\verify\yichen-monitor.ps1 snapshot
    .\tools\verify\yichen-monitor.ps1 diag --severity error
    .\tools\verify\yichen-monitor.ps1 run --run-id stage1_run_XXXX
    .\tools\verify\yichen-monitor.ps1 raw stage3-ocr-capabilities
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [string[]]$Arguments = @(),

    [string]$BuildRoot = "I:\yichen\dist\yichen-v0.2-windows-x64\yichen-v0.2-windows-x64",

    [switch]$Json
)

$ErrorActionPreference = "Stop"

# Resolve project root: this script lives at tools\verify, so the repo root is two
# levels above the script's own directory.
if (-not $PSScriptRoot) { $PSScriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path }
$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$agentControl = Join-Path $repoRoot "core\beichen_hub\tools\agent_control"
$monitor = Join-Path $agentControl "build_monitor.py"
$endpoint = Join-Path $BuildRoot "data\system\agent-bridge\endpoint.json"

if (-not (Test-Path -LiteralPath $endpoint -PathType Leaf)) {
    Write-Host "monitor error: endpoint missing at $endpoint (desktop not running or wrong --BuildRoot)" -ForegroundColor Red
    exit 2
}
if (-not (Test-Path -LiteralPath $monitor -PathType Leaf)) {
    Write-Host "monitor error: build_monitor.py not found at $monitor" -ForegroundColor Red
    exit 2
}

$command = $Arguments[0]
if (-not $command) { $command = "snapshot" }

Push-Location $agentControl
try {
    $argsList = @($Arguments)
    if ($command -eq "snapshot" -and @("status","workbench","activity","ready","control","diag","runs") -notcontains $command) {
        # no-op; build_monitor handles default
    }
    if ($Json) { $argsList += "--json" }
    & python $monitor --build-root $BuildRoot @argsList
    exit $LASTEXITCODE
}
finally {
    Pop-Location
}
