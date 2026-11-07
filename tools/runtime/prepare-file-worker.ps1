#requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet("debug", "release")][string]$Profile = "debug",
    [string]$ProgramRoot,
    [string]$PackageVersion,
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..\..")).Path
$targetRoot = Join-Path $projectRoot "target"
if (-not $ProgramRoot) { $ProgramRoot = Join-Path $targetRoot $Profile }
$destinationRoot = [IO.Path]::GetFullPath($ProgramRoot)
$allowed = @("target", "build", "dist", ".validation") | ForEach-Object {
    [IO.Path]::GetFullPath((Join-Path $projectRoot $_)).TrimEnd('\') + '\'
}
if (-not @($allowed | Where-Object { $destinationRoot.StartsWith($_, [StringComparison]::OrdinalIgnoreCase) }).Count) {
    throw "File worker staging must remain in this workspace's target/build/dist/.validation child."
}
if (-not $SkipBuild) {
    $arguments = @("build", "--manifest-path", (Join-Path $projectRoot "Cargo.toml"), "--target-dir", $targetRoot,
        "-p", "yichen-file-worker", "--bin", "yichen-file-worker", "--no-default-features", "--locked", "--offline")
    if ($Profile -eq "release") { $arguments += "--release" }
    & cargo @arguments
    if ($LASTEXITCODE -ne 0) { throw "File worker build failed." }
}
$source = Join-Path $targetRoot "$Profile\yichen-file-worker.exe"
if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "File worker build is unavailable: $source" }
$bundle = Join-Path $destinationRoot "runtime\file-worker"
# Reject redirected staging directories before writing the fixed runtime leaf.
$ancestor = $bundle
while ($ancestor -and $ancestor.Length -ge $projectRoot.Length) {
    if (Test-Path -LiteralPath $ancestor) {
        if (((Get-Item -LiteralPath $ancestor -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "File worker staging may not traverse a reparse directory: $ancestor"
        }
    }
    $ancestor = Split-Path -Parent $ancestor
}
New-Item -ItemType Directory -Path $bundle -Force | Out-Null
Copy-Item -LiteralPath $source -Destination (Join-Path $bundle "yichen-file-worker.exe") -Force
& (Join-Path $PSScriptRoot "verify-file-worker.ps1") -ProgramRoot $destinationRoot -Profile $Profile -PackageVersion $PackageVersion -WriteManifest
Write-Output "File worker staged at $bundle"
