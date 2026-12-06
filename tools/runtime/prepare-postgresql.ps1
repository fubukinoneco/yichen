#requires -Version 7.0

param(
    [switch]$VerifyOnly,
    [int]$RetryCount = 5
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot '..\powershell\file-hash.ps1')

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$manifestPath = Join-Path $repoRoot 'third_party\postgresql\windows-x86_64.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$archiveDirectory = Join-Path $repoRoot '.tmp\vendor-downloads'
$archivePath = Join-Path $archiveDirectory $manifest.archive_file
$vendorRoot = [System.IO.Path]::GetFullPath((Join-Path $repoRoot 'var\vendor'))
$outputPath = [System.IO.Path]::GetFullPath((Join-Path $repoRoot $manifest.generated_directory))

function Test-IsChildPath {
    param(
        [Parameter(Mandatory)][string]$Candidate,
        [Parameter(Mandatory)][string]$Parent
    )

    $prefix = $Parent.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    return $Candidate.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

function Assert-GeneratedTarget {
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-IsChildPath -Candidate $Path -Parent $vendorRoot)) {
        throw "Refusing generated runtime path outside var/vendor"
    }
}

function Test-PreparedRuntime {
    param([Parameter(Mandatory)][string]$RuntimePath)

    foreach ($relativePath in $manifest.required_files) {
        $requiredPath = Join-Path $RuntimePath $relativePath
        if (-not (Test-Path -LiteralPath $requiredPath -PathType Leaf)) {
            throw "Prepared PostgreSQL runtime is missing required file: $relativePath"
        }
    }
    foreach ($excludedPattern in $manifest.excluded_paths) {
        $platformPattern = $excludedPattern.Replace('/', [System.IO.Path]::DirectorySeparatorChar)
        $excludedPath = Join-Path $RuntimePath $platformPattern
        if (Test-Path -Path $excludedPath) {
            throw "Prepared PostgreSQL runtime contains excluded management file"
        }
    }

    $probePath = Join-Path $RuntimePath $manifest.version_probe.executable
    $probeOutput = & $probePath @($manifest.version_probe.arguments) 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "Bundled PostgreSQL version probe failed with exit code $LASTEXITCODE"
    }
    $actualVersion = ($probeOutput | Out-String).Trim()
    if ($actualVersion -ne $manifest.version_probe.expected_output) {
        throw "Bundled PostgreSQL version mismatch"
    }

    $runtimeManifest = Join-Path $RuntimePath 'yichen-runtime-manifest.json'
    if (-not (Test-Path -LiteralPath $runtimeManifest -PathType Leaf)) {
        throw "Prepared PostgreSQL runtime manifest is missing"
    }
    Write-Host "PostgreSQL runtime verified: $actualVersion"
}

Assert-GeneratedTarget -Path $outputPath
if ($VerifyOnly) {
    Test-PreparedRuntime -RuntimePath $outputPath
    exit 0
}

New-Item -ItemType Directory -Force -Path $archiveDirectory | Out-Null
New-Item -ItemType Directory -Force -Path $vendorRoot | Out-Null

if (-not (Test-Path -LiteralPath $archivePath -PathType Leaf)) {
    Write-Host "Downloading PostgreSQL $($manifest.version) Windows x86-64 archive"
    $downloaderPath = Join-Path $PSScriptRoot 'download_locked_file.py'
    if (-not (Test-Path -LiteralPath $downloaderPath -PathType Leaf)) {
        throw "Locked download helper is missing: $downloaderPath"
    }
    $downloadArguments = @(
        $downloaderPath
        '--url', [string]$manifest.source_url
        '--target', $archivePath
        '--expected-size', [string]$manifest.archive_size_bytes
        '--expected-sha256', [string]$manifest.archive_sha256
        '--retries', [string]$RetryCount
    )
    & python @downloadArguments
    if ($LASTEXITCODE -ne 0) {
        throw "PostgreSQL archive download failed"
    }
}

$archiveInfo = Get-Item -LiteralPath $archivePath
if ($archiveInfo.Length -ne [int64]$manifest.archive_size_bytes) {
    throw "PostgreSQL archive size does not match the locked manifest"
}
$actualHash = Get-Sha256Hex -LiteralPath $archivePath
if ($actualHash -ne $manifest.archive_sha256) {
    throw "PostgreSQL archive SHA-256 does not match the locked manifest"
}

$stagingPath = "${outputPath}.staging-$PID"
Assert-GeneratedTarget -Path $stagingPath
if (Test-Path -LiteralPath $stagingPath) {
    Remove-Item -LiteralPath $stagingPath -Recurse -Force
}
New-Item -ItemType Directory -Path $stagingPath | Out-Null

try {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [System.IO.Compression.ZipFile]::OpenRead($archivePath)
    try {
        $archiveRoot = [string]$manifest.archive_root
        $includePrefixes = @($manifest.included_paths | ForEach-Object { "$archiveRoot$_" })
        foreach ($entry in $archive.Entries) {
            $included = $false
            foreach ($prefix in $includePrefixes) {
                if ($entry.FullName.StartsWith($prefix, [System.StringComparison]::Ordinal)) {
                    $included = $true
                    break
                }
            }
            if (-not $included) {
                continue
            }

            $relativePath = $entry.FullName.Substring($archiveRoot.Length).Replace('/', [System.IO.Path]::DirectorySeparatorChar)
            if ([string]::IsNullOrWhiteSpace($relativePath)) {
                continue
            }
            $excluded = $false
            foreach ($excludedPattern in $manifest.excluded_paths) {
                $platformPattern = $excludedPattern.Replace('/', [System.IO.Path]::DirectorySeparatorChar)
                if ($relativePath -like $platformPattern) {
                    $excluded = $true
                    break
                }
            }
            if ($excluded) {
                continue
            }
            $destination = [System.IO.Path]::GetFullPath((Join-Path $stagingPath $relativePath))
            if (-not (Test-IsChildPath -Candidate $destination -Parent $stagingPath)) {
                throw "Archive entry escapes PostgreSQL staging root"
            }
            if ($entry.FullName.EndsWith('/')) {
                New-Item -ItemType Directory -Force -Path $destination | Out-Null
                continue
            }

            $parent = Split-Path -Parent $destination
            New-Item -ItemType Directory -Force -Path $parent | Out-Null
            $inputStream = $entry.Open()
            $outputStream = [System.IO.File]::Create($destination)
            try {
                $inputStream.CopyTo($outputStream)
            }
            finally {
                $outputStream.Dispose()
                $inputStream.Dispose()
            }
        }
    }
    finally {
        $archive.Dispose()
    }

    $manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $stagingPath 'yichen-runtime-manifest.json') -Encoding UTF8
    Test-PreparedRuntime -RuntimePath $stagingPath

    if (Test-Path -LiteralPath $outputPath) {
        Remove-Item -LiteralPath $outputPath -Recurse -Force
    }
    Move-Item -LiteralPath $stagingPath -Destination $outputPath
    Test-PreparedRuntime -RuntimePath $outputPath
    Write-Host "Prepared PostgreSQL runtime at $outputPath"
}
finally {
    if (Test-Path -LiteralPath $stagingPath) {
        Remove-Item -LiteralPath $stagingPath -Recurse -Force
    }
}
