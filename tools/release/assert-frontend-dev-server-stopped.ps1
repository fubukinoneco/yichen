#requires -Version 7.0

[CmdletBinding()]
param()

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$tauriConfigPath = Join-Path $projectRoot "apps\yichen-desktop\src-tauri\tauri.conf.json"
$tauriConfig = Get-Content -LiteralPath $tauriConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
$developmentUrl = [Uri]$tauriConfig.build.devUrl
if (
    $developmentUrl.Scheme -ne "http" -or
    $developmentUrl.Host -ne "127.0.0.1" -or
    $developmentUrl.Port -le 0
) {
    throw "Tauri devUrl must remain an explicit IPv4 loopback HTTP endpoint"
}

$listeners = @(
    Get-NetTCPConnection -LocalPort $developmentUrl.Port -State Listen -ErrorAction SilentlyContinue
)
if ($listeners.Count -gt 0) {
    $ownerSummary = @(
        $listeners |
            Select-Object -ExpandProperty OwningProcess -Unique |
            ForEach-Object {
                $process = Get-Process -Id $_ -ErrorAction SilentlyContinue
                if ($null -eq $process) {
                    "PID $_"
                } else {
                    "$($process.ProcessName) (PID $_)"
                }
            }
    ) -join ", "
    throw (
        "Release build and verification require the frontend development port " +
        "$($developmentUrl.Host):$($developmentUrl.Port) to be unused. Stop the listener " +
        "($ownerSummary) so a packaged frontend cannot be built from or verified against devUrl."
    )
}

Write-Output (
    "Frontend release isolation preflight passed: no listener on " +
    "$($developmentUrl.Host):$($developmentUrl.Port)"
)
