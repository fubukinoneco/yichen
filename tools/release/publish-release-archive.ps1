[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CandidateRoot,
    [Parameter(Mandatory)][string]$ArchivePath
)

if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "PowerShell 7 or newer is required. Re-run this release entry with pwsh."
}

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$distRoot = [System.IO.Path]::GetFullPath((Join-Path $projectRoot "dist"))

function Resolve-ProjectPath {
    param([Parameter(Mandatory)][string]$Path)

    if ([System.IO.Path]::IsPathRooted($Path)) {
        return [System.IO.Path]::GetFullPath($Path)
    }
    return [System.IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}

function Test-IsChildPath {
    param(
        [Parameter(Mandatory)][string]$Candidate,
        [Parameter(Mandatory)][string]$Parent
    )

    $prefix = $Parent.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    return $Candidate.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

$candidateRoot = Resolve-ProjectPath -Path $CandidateRoot
$archivePath = Resolve-ProjectPath -Path $ArchivePath
if (-not (Test-IsChildPath -Candidate $archivePath -Parent $distRoot)) {
    throw "Windows release archive must remain inside dist/: $archivePath"
}
$archiveDirectory = [System.IO.Path]::GetDirectoryName($archivePath)
if (-not $archiveDirectory.Equals($distRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Windows release archive must be a direct child of dist/: $archivePath"
}
if (-not [System.IO.Path]::GetExtension($archivePath).Equals(".zip", [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Windows release archive must use the .zip extension: $archivePath"
}
if (Test-IsChildPath -Candidate $archivePath -Parent $candidateRoot) {
    throw "Windows release archive cannot be written inside its candidate directory"
}
if (-not (Test-Path -LiteralPath $candidateRoot -PathType Container)) {
    throw "Windows release candidate is unavailable: $candidateRoot"
}

New-Item -ItemType Directory -Path $distRoot -Force | Out-Null
$distItem = Get-Item -LiteralPath $distRoot -Force
if (-not $distItem.PSIsContainer) {
    throw "Windows release dist root is not a directory: $distRoot"
}
if (($distItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "Windows release dist root is a reparse point: $distRoot"
}
if (Test-Path -LiteralPath $archivePath) {
    if (-not (Test-Path -LiteralPath $archivePath -PathType Leaf)) {
        throw "Windows release archive path is not a file: $archivePath"
    }
    $archiveItem = Get-Item -LiteralPath $archivePath -Force
    if (($archiveItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Windows release archive path is a reparse point: $archivePath"
    }
}

& (Join-Path $PSScriptRoot "release-target-safety.ps1") `
    -TargetRoot $candidateRoot `
    -AllowEmbeddedDependencyData

foreach ($requiredPath in @("yichen.exe", "yichen-release-manifest.json", "SHA256SUMS.txt")) {
    if (-not (Test-Path -LiteralPath (Join-Path $candidateRoot $requiredPath) -PathType Leaf)) {
        throw "Windows release candidate is missing an archive requirement: $requiredPath"
    }
}

$archiveBaseName = [System.IO.Path]::GetFileNameWithoutExtension($archivePath)
$temporaryArchive = Join-Path $archiveDirectory (".{0}.{1}.tmp.zip" -f $archiveBaseName, [guid]::NewGuid().ToString("N"))
$backupArchive = $null
$published = $false
$archiveHash = $null
try {
    $global:LASTEXITCODE = 0
    & python (Join-Path $PSScriptRoot "create_verified_release_archive.py") `
        --candidate-root $candidateRoot `
        --archive-path $temporaryArchive
    $archiveCreationExitCode = $global:LASTEXITCODE
    if ($archiveCreationExitCode -ne 0) {
        throw "Verified Zip64 release archive creation failed with exit code $archiveCreationExitCode"
    }
    if (-not (Test-Path -LiteralPath $temporaryArchive -PathType Leaf)) {
        throw "Temporary Windows release archive was not created"
    }
    $archiveHash = Get-Sha256Hex -LiteralPath $temporaryArchive

    if (Test-Path -LiteralPath $archivePath) {
        $backupArchive = Join-Path $archiveDirectory (".{0}.{1}.backup.zip" -f $archiveBaseName, [guid]::NewGuid().ToString("N"))
        [System.IO.File]::Replace($temporaryArchive, $archivePath, $backupArchive, $true)
    } else {
        [System.IO.File]::Move($temporaryArchive, $archivePath)
    }
    $temporaryArchive = $null
    $published = $true
} finally {
    if ($null -ne $temporaryArchive -and (Test-Path -LiteralPath $temporaryArchive -PathType Leaf)) {
        Remove-Item -LiteralPath $temporaryArchive -Force
    }
    if ($null -ne $backupArchive -and (Test-Path -LiteralPath $backupArchive -PathType Leaf)) {
        if ($published) {
            Remove-Item -LiteralPath $backupArchive -Force -ErrorAction SilentlyContinue
        } else {
            Write-Warning "Previous release archive backup retained after publication failure: $backupArchive"
        }
    }
}

Write-Output "Windows release archive: $archivePath"
Write-Output "SHA256: $archiveHash"
