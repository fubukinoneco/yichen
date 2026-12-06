[CmdletBinding(DefaultParameterSetName = 'Inspect')]
param(
    [Parameter(Mandatory)]
    [string]$TargetRoot,
    [Parameter(ParameterSetName = 'Replace')][switch]$Remove,
    [Parameter(ParameterSetName = 'Create')][switch]$CreateOnly,
    [switch]$AllowEmbeddedDependencyData
)

if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "PowerShell 7 or newer is required. Re-run this release entry with pwsh."
}

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot '..\powershell\native-cpu-dependency-policy.ps1')

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$allowedRoots = @(
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "build")),
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot "dist"))
)

function Test-IsChildPath {
    param(
        [Parameter(Mandatory)][string]$Candidate,
        [Parameter(Mandatory)][string]$Parent
    )

    $prefix = $Parent.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    return $Candidate.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

function Test-IsSameOrChildPath {
    param(
        [Parameter(Mandatory)][string]$Candidate,
        [Parameter(Mandatory)][string]$Parent
    )

    return (
        $Candidate.Equals($Parent, [System.StringComparison]::OrdinalIgnoreCase) -or
        (Test-IsChildPath -Candidate $Candidate -Parent $Parent)
    )
}

$target = if ([System.IO.Path]::IsPathRooted($TargetRoot)) {
    [System.IO.Path]::GetFullPath($TargetRoot)
} else {
    [System.IO.Path]::GetFullPath((Join-Path $projectRoot $TargetRoot))
}

$allowedRoot = $allowedRoots | Where-Object {
    Test-IsChildPath -Candidate $target -Parent $_
} | Select-Object -First 1
if ($null -eq $allowedRoot) {
    throw "Replaceable release target must be a child of build/ or dist/: $target"
}
if (Test-Path -LiteralPath $allowedRoot) {
    $allowedRootItem = Get-Item -LiteralPath $allowedRoot -Force
    if (($allowedRootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Replaceable release root is a reparse point: $allowedRoot"
    }
}

$targetLeaf = [System.IO.Path]::GetFileName($target.TrimEnd([System.IO.Path]::DirectorySeparatorChar))
if ($targetLeaf.Equals("data", [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Replaceable release target cannot itself be a persistent data directory: $target"
}
if (@(([System.IO.Path]::GetRelativePath($allowedRoot, $target) -split '[\\/]') | Where-Object {
    $_.TrimEnd([char[]]'. ').Equals("resource-data", [System.StringComparison]::OrdinalIgnoreCase)
}).Count -gt 0) {
    throw "Replaceable release target cannot be inside persistent user resources: $target"
}

$current = $target
$isTarget = $true
while (-not $current.Equals($allowedRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
    if (Test-Path -LiteralPath $current) {
        $item = Get-Item -LiteralPath $current -Force
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Replaceable release target crosses a reparse point: $current"
        }
        if (-not $item.PSIsContainer) {
            throw "Replaceable release target crosses a non-directory ancestor: $current"
        }
        if (-not $isTarget) {
            $ancestorMarkers = @(Get-ChildItem -LiteralPath $current -Force -ErrorAction Stop | Where-Object {
                $_.Name.TrimEnd([char[]]'. ').Equals("resource-data", [System.StringComparison]::OrdinalIgnoreCase) -or
                ($_.PSIsContainer -and $_.Name.Equals("data", [System.StringComparison]::OrdinalIgnoreCase)) -or
                (-not $_.PSIsContainer -and (
                    $_.Name.Equals("yichen.exe", [System.StringComparison]::OrdinalIgnoreCase) -or
                    $_.Name.Equals("yichen-release-manifest.json", [System.StringComparison]::OrdinalIgnoreCase) -or
                    $_.Name.Equals("postmaster.pid", [System.StringComparison]::OrdinalIgnoreCase)
                ))
            })
            if ($ancestorMarkers.Count -gt 0) {
                $summary = @($ancestorMarkers | Select-Object -First 5 -ExpandProperty FullName) -join ", "
                throw "Replaceable release target is nested inside a deployment or persistent data root: $summary"
            }
        }
    }
    $parent = [System.IO.Path]::GetDirectoryName($current)
    if ([string]::IsNullOrWhiteSpace($parent)) {
        throw "Replaceable release target escaped its allowed root: $target"
    }
    $current = $parent
    $isTarget = $false
}

if (Test-Path -LiteralPath $allowedRoot -PathType Container) {
    $allowedRootMarkers = @(Get-ChildItem -LiteralPath $allowedRoot -Force -ErrorAction Stop | Where-Object {
        $_.Name.TrimEnd([char[]]'. ').Equals("resource-data", [System.StringComparison]::OrdinalIgnoreCase) -or
        ($_.PSIsContainer -and $_.Name.Equals("data", [System.StringComparison]::OrdinalIgnoreCase)) -or
        (-not $_.PSIsContainer -and (
            $_.Name.Equals("yichen.exe", [System.StringComparison]::OrdinalIgnoreCase) -or
            $_.Name.Equals("yichen-release-manifest.json", [System.StringComparison]::OrdinalIgnoreCase) -or
            $_.Name.Equals("postmaster.pid", [System.StringComparison]::OrdinalIgnoreCase)
        ))
    })
    if ($allowedRootMarkers.Count -gt 0) {
        $summary = @($allowedRootMarkers | Select-Object -First 5 -ExpandProperty FullName) -join ", "
        throw "Replaceable release target is inside a build/dist root that is itself being used as a deployment: $summary"
    }
}

if ($CreateOnly) {
    # os.mkdir, unlike CreateDirectory / New-Item -Force, rejects a concurrent creator.
    & python -I -B -c 'import os,sys; os.mkdir(sys.argv[1])' $target
    if ($LASTEXITCODE -ne 0) { throw 'Internal release candidates are create-only; no existing output was replaced.' }
    Write-Output "Created new release target: $target"
    return
}
if (-not (Test-Path -LiteralPath $target)) {
    Write-Output "Replaceable release target is absent: $target"
    return
}
if (-not (Test-Path -LiteralPath $target -PathType Container)) {
    throw "Replaceable release target is not a directory: $target"
}

$contents = @(Get-ChildItem -LiteralPath $target -Recurse -Force -ErrorAction Stop)
$reparsePoints = @($contents | Where-Object {
    ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
})
if ($reparsePoints.Count -gt 0) {
    $summary = @($reparsePoints | Select-Object -First 5 -ExpandProperty FullName) -join ", "
    throw "Replaceable release target contains a reparse point: $summary"
}

$persistentData = @()
if ($AllowEmbeddedDependencyData) {
    $nativeCpuDependencies = Get-ApprovedNativeCpuDependencyInventory -CandidateRoot $target -Entries $contents
    $verifiedPythonRuntime = [System.IO.Path]::GetFullPath(
        (Join-Path $target "runtime\ocr-runtime\python-runtime")
    )
    $verifiedPythonRuntimePrefix = $verifiedPythonRuntime.TrimEnd(
        [System.IO.Path]::DirectorySeparatorChar
    ) + [System.IO.Path]::DirectorySeparatorChar
    $persistentData = @($contents | Where-Object {
        if ($_.Name.TrimEnd([char[]]'. ').Equals("resource-data", [System.StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
        if (-not $_.PSIsContainer) {
            return $false
        }
        $fullName = [System.IO.Path]::GetFullPath($_.FullName)
        if ($_.Name.Equals("runtime_state", [System.StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
        if (-not $_.Name.Equals("data", [System.StringComparison]::OrdinalIgnoreCase)) {
            return $false
        }
        return -not (($null -ne $nativeCpuDependencies -and $nativeCpuDependencies.Directories.Contains($fullName)) -or $fullName.StartsWith(
            $verifiedPythonRuntimePrefix,
            [System.StringComparison]::OrdinalIgnoreCase
        ))
    })
} else {
    $persistentData = @($contents | Where-Object {
        $_.Name.TrimEnd([char[]]'. ').Equals("resource-data", [System.StringComparison]::OrdinalIgnoreCase) -or
        ($_.PSIsContainer -and (
            $_.Name.Equals("data", [System.StringComparison]::OrdinalIgnoreCase) -or
            $_.Name.Equals("runtime_state", [System.StringComparison]::OrdinalIgnoreCase)
        ))
    })
}
if ($persistentData.Count -gt 0) {
    $summary = @($persistentData | Select-Object -First 5 -ExpandProperty FullName) -join ", "
    throw "Replaceable release target contains persistent data and will not be removed: $summary"
}

$activePostgresMarkers = @($contents | Where-Object {
    -not $_.PSIsContainer -and $_.Name -iin @('postmaster.pid', 'pg_internal.init')
})
if ($activePostgresMarkers.Count -gt 0) {
    $summary = @($activePostgresMarkers | Select-Object -First 5 -ExpandProperty FullName) -join ", "
    throw "Replaceable release target contains PostgreSQL activity markers and will not be removed: $summary"
}

$runningProcesses = [System.Collections.Generic.List[string]]::new()
foreach ($process in Get-Process -ErrorAction Stop) {
    try {
        $executablePath = [string]$process.Path
    } catch {
        continue
    }
    if ([string]::IsNullOrWhiteSpace($executablePath)) {
        continue
    }
    try {
        $executablePath = [System.IO.Path]::GetFullPath($executablePath)
    } catch {
        continue
    }
    if (Test-IsSameOrChildPath -Candidate $executablePath -Parent $target) {
        $runningProcesses.Add("$($process.ProcessName)($($process.Id)): $executablePath")
    }
}
if ($runningProcesses.Count -gt 0) {
    throw "Replaceable release target contains running processes and will not be removed: $($runningProcesses -join '; ')"
}

$busyExecutables = [System.Collections.Generic.List[string]]::new()
foreach ($executable in @($contents | Where-Object {
    -not $_.PSIsContainer -and $_.Extension.Equals(".exe", [System.StringComparison]::OrdinalIgnoreCase)
})) {
    $stream = $null
    try {
        $stream = [System.IO.File]::Open(
            $executable.FullName,
            [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read,
            [System.IO.FileShare]::None
        )
    } catch {
        $busyExecutables.Add("$($executable.FullName): $($_.Exception.Message)")
    } finally {
        if ($null -ne $stream) {
            $stream.Dispose()
        }
    }
}
if ($busyExecutables.Count -gt 0) {
    throw "Replaceable release target contains executable files that cannot be opened exclusively and will not be removed: $($busyExecutables -join '; ')"
}

if ($Remove) {
    Remove-Item -LiteralPath $target -Recurse -Force
    if (Test-Path -LiteralPath $target) {
        throw "Replaceable release target still exists after removal: $target"
    }
    Write-Output "Removed replaceable release target: $target"
} else {
    Write-Output "Replaceable release target passed safety checks: $target"
}
