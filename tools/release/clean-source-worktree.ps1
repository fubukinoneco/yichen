#requires -Version 7.0
[CmdletBinding(SupportsShouldProcess)]
param(
    [string[]]$Paths = @(),
    [switch]$Execute,
    [string]$PlanPath
)
if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "PowerShell 7 or newer is required. Re-run this release entry with pwsh."
}
$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
if ($Execute -and $Paths.Count -eq 0) {
    throw "Explicit -Paths are required after confirming the selected outputs are obsolete; reusable caches must be preserved"
}
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$comparison = [System.StringComparison]::OrdinalIgnoreCase
$separator = [System.IO.Path]::DirectorySeparatorChar

# Known tool outputs only, never deployment trees or test-name heuristics.
$generatedRoots = [ordered]@{
    "target/debug/incremental" = "Cargo debug incremental compiler cache"
    ".pytest_cache" = "pytest cache"
    ".mypy_cache" = "mypy analysis cache"
    ".ruff_cache" = "ruff analysis cache"
    "__pycache__" = "Python bytecode cache"
    "build/__pycache__" = "Python build bytecode cache"
    "build/lib" = "Python setuptools build output"
    "build/bdist.win-amd64" = "Python setuptools wheel staging output"
    ".tmp/yichen-desktop-ui-tests" = "Desktop UI test bundles from clean-test-output"
    ".tmp/capability-registry-gate" = "Capability registry targeted test bundles"
}
$protectedRoots = @(
    "build/model-assets", "build/ocr-runtime-source", "build/ocr-cuda-runtime-source",
    "build/yichen-local-test", "build/runtime", "node_modules", "data", "resource-data", "runtime_state",
    "runtime_traces", "logs", "var", "artifacts", "dist", ".tmp", ".g1temp"
)
$persistentNames = @("data", "resource-data", "runtime_state", "identity", "identities", "user-data", "webview", "model-assets", "ocr-runtime-source")

function Resolve-WorkspaceChild {
    param([Parameter(Mandatory)][string]$RelativePath)
    $target = if ([System.IO.Path]::IsPathRooted($RelativePath)) {
        [System.IO.Path]::GetFullPath($RelativePath)
    } else {
        [System.IO.Path]::GetFullPath((Join-Path $projectRoot $RelativePath))
    }
    $prefix = $projectRoot.TrimEnd($separator) + $separator
    if (-not $target.StartsWith($prefix, $comparison)) {
        throw "Cleanup target escaped the project root: $target"
    }
    if (@(([System.IO.Path]::GetRelativePath($projectRoot, $target) -split '[\\/]') | Where-Object {
        $_.TrimEnd([char[]]'. ').Equals("resource-data", [System.StringComparison]::OrdinalIgnoreCase)
    }).Count -gt 0) {
        throw "Cleanup target or output is inside persistent user resources: $target"
    }
    return $target
}

function Assert-OrdinaryAncestors {
    param([Parameter(Mandatory)][string]$Target)
    $current = $Target
    while ($true) {
        if (Test-Path -LiteralPath $current) {
            $item = Get-Item -LiteralPath $current -Force
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Cleanup target crosses a reparse point: $current"
            }
            if (-not $item.PSIsContainer) { throw "Cleanup target crosses a non-directory: $current" }
            $resourceMarkers = @(Get-ChildItem -LiteralPath $current -Force -ErrorAction Stop | Where-Object {
                $_.Name.TrimEnd([char[]]'. ').Equals("resource-data", $comparison)
            } | Select-Object -First 1)
            if ($resourceMarkers.Count -gt 0) {
                throw "Cleanup target crosses a deployment containing persistent user resources: $current"
            }
        }
        if ($current.Equals($projectRoot, $comparison)) { break }
        $current = [System.IO.Path]::GetDirectoryName($current)
        if ([string]::IsNullOrWhiteSpace($current)) { throw "Cleanup ancestor escaped the project root" }
    }
}

function Get-CleanupProvenance {
    param([Parameter(Mandatory)][string]$RelativePath)
    if ($generatedRoots.Contains($RelativePath)) { return $generatedRoots[$RelativePath] }
    if ($RelativePath -match '^(apps|core|crates|tests|tools)/.+/__pycache__$') {
        if ($RelativePath -match '(^|/)(node_modules|data|resource-data|runtime_state|identity|identities|\.git|\.agents|\.codex)(/|$)') {
            throw "Protected path is not a cache cleanup target: $RelativePath"
        }
        return "Python source bytecode cache"
    }
    throw "Unclassified cleanup target is preserved: $RelativePath"
}

function Get-CleanupTarget {
    param([Parameter(Mandatory)][string]$Path)
    $target = Resolve-WorkspaceChild -RelativePath $Path
    $relative = [System.IO.Path]::GetRelativePath($projectRoot, $target).Replace('\', '/')
    Assert-OrdinaryAncestors -Target $target
    $provenance = Get-CleanupProvenance -RelativePath $relative
    $record = [ordered]@{
        relative_path = $relative; absolute_path = $target; provenance = $provenance
        exists = (Test-Path -LiteralPath $target); eligible = $true
        file_count = 0; bytes = [long]0; blocked_reason = $null
    }
    if (-not $record.exists) { return [pscustomobject]$record }
    try {
        # Enumerate one ordinary directory at a time; never follow directory links.
        $pending = [System.Collections.Generic.Queue[string]]::new()
        $pending.Enqueue($target)
        $executables = [System.Collections.Generic.List[string]]::new()
        while ($pending.Count -gt 0) {
            $directory = $pending.Dequeue()
            foreach ($item in Get-ChildItem -LiteralPath $directory -Force -ErrorAction Stop) {
                if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                    throw "Cleanup target contains a reparse point: $($item.FullName)"
                }
                if ($item.Name.TrimEnd([char[]]'. ').Equals("resource-data", $comparison)) {
                    throw "Cleanup target contains persistent user resources: $($item.FullName)"
                }
                if ($item.PSIsContainer) {
                    if ($persistentNames -contains $item.Name) {
                        throw "Cleanup target contains persistent data or asset sources: $($item.FullName)"
                    }
                    $pending.Enqueue($item.FullName)
                    continue
                }
                if ($item.Name -in @("postmaster.pid", "yichen-release-manifest.json", "yichen.exe", "identity.json")) {
                    throw "Cleanup target contains deployment or identity markers: $($item.FullName)"
                }
                if ($relative.EndsWith("__pycache__", $comparison) -and $item.Extension -ne ".pyc") {
                    throw "Python cache contains an unclassified file: $($item.FullName)"
                }
                $record.file_count++
                $record.bytes += $item.Length
                if ($item.Extension -in @(".exe", ".dll", ".pyd")) { $executables.Add($item.FullName) }
            }
        }
        foreach ($process in Get-Process -ErrorAction Stop) {
            if ($relative.StartsWith("target/", $comparison) -and $process.ProcessName -in @("cargo", "rustc", "rust-lld", "link")) {
                throw "Compiler process is active; compiler cache is preserved: $($process.ProcessName)($($process.Id))"
            }
            try { $image = [string]$process.Path } catch { continue }
            if (-not [string]::IsNullOrWhiteSpace($image) -and
                ([System.IO.Path]::GetFullPath($image)).StartsWith($target.TrimEnd($separator) + $separator, $comparison)) {
                throw "Cleanup target contains running processes: $image"
            }
        }
        if ($IsWindows -and ($relative.StartsWith(".tmp/", $comparison) -or $relative.StartsWith("build/", $comparison))) {
            # Interpreters execute bundles outside their own image directory.
            foreach ($process in Get-CimInstance Win32_Process -ErrorAction Stop) {
                if ($process.Name -notmatch '^(node|python(?:w|[0-9.]*)?|esbuild)\.exe$') { continue }
                $commandLine = ([string]$process.CommandLine).Replace('\', '/')
                if ([string]::IsNullOrWhiteSpace($commandLine)) {
                    throw "Cannot inspect interpreter command line; generated output is preserved: $($process.ProcessId)"
                }
                if ($commandLine.Contains($target.Replace('\', '/'), $comparison) -or
                    $commandLine.Contains($relative, $comparison) -or
                    ($relative.StartsWith("build/", $comparison) -and $commandLine -match '(setup\.py|\s-m\s+(build|PyInstaller)(\s|$))')) {
                    throw "Cleanup target is referenced by an active build or test process: $($process.ProcessId)"
                }
            }
        }
        foreach ($image in $executables) {
            $stream = $null
            try {
                $stream = [System.IO.File]::Open($image, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::None)
            } catch { throw "Cleanup target contains a busy executable: $image" }
            finally { if ($null -ne $stream) { $stream.Dispose() } }
        }
    } catch {
        $record.eligible = $false
        $record.blocked_reason = $_.Exception.Message
    }
    return [pscustomobject]$record
}

$selected = if ($Paths.Count -gt 0) { @($Paths | Select-Object -Unique) } else { @($generatedRoots.Keys) }
$targets = @($selected | ForEach-Object { Get-CleanupTarget -Path $_ })
$plan = [ordered]@{
    schema_version = 1; project_root = $projectRoot; mode = "dry_run"
    protected_roots = $protectedRoots; targets = $targets
}
if ($PlanPath) {
    $planFile = Resolve-WorkspaceChild -RelativePath $PlanPath
    Assert-OrdinaryAncestors -Target ([System.IO.Path]::GetDirectoryName($planFile))
    if (Test-Path -LiteralPath $planFile) { throw "Plan output must not overwrite an existing file: $planFile" }
    foreach ($target in $targets) {
        if ($planFile.StartsWith($target.absolute_path.TrimEnd($separator) + $separator, $comparison)) {
            throw "Plan output cannot be inside a cleanup target"
        }
    }
    [System.IO.File]::WriteAllText($planFile, ($plan | ConvertTo-Json -Depth 8), [System.Text.UTF8Encoding]::new($false))
}
if ($Execute) {
    # Complete every preflight before the first removal; a blocked sibling stops the batch.
    $blocked = @($targets | Where-Object { -not $_.eligible })
    if ($blocked.Count -gt 0) { throw "Cleanup preflight failed: $($blocked.blocked_reason -join '; ')" }
    foreach ($target in $targets) {
        if (-not $target.exists) { continue }
        $checked = Get-CleanupTarget -Path $target.relative_path
        if (-not $checked.eligible) { throw "Cleanup target changed: $($checked.blocked_reason)" }
        if ($PSCmdlet.ShouldProcess($checked.absolute_path, "Remove reviewed generated cache")) {
            Remove-Item -LiteralPath $checked.absolute_path -Recurse -Force -ErrorAction Stop
        }
    }
    $plan.mode = if ($WhatIfPreference) { "what_if" } else { "executed" }
}
$plan | ConvertTo-Json -Depth 8
