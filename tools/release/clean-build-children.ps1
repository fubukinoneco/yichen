#requires -Version 7.0
[CmdletBinding(SupportsShouldProcess)]
param(
    [string]$BuildRoot = "build",
    [switch]$Execute,
    [string]$PlanPath
)
$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$allowedRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot "build"))
$target = if ([System.IO.Path]::IsPathRooted($BuildRoot)) {
    [System.IO.Path]::GetFullPath($BuildRoot)
} else {
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot $BuildRoot))
}
if (-not $target.Equals($allowedRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Build cleanup root must be build/; select a known cache with clean-source-worktree.ps1 -Paths instead"
}
$arguments = @{
    Paths = @("build/lib", "build/bdist.win-amd64", "build/__pycache__")
    Execute = $Execute
    WhatIf = $WhatIfPreference
}
if ($PlanPath) { $arguments.PlanPath = $PlanPath }
& (Join-Path $PSScriptRoot "clean-source-worktree.ps1") @arguments
