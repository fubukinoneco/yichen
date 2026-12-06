#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CandidateRoot,
    [Parameter(Mandatory)][ValidateSet('test', 'internal')][string]$PackageProfile,
    [string]$ReleaseVersion
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
. (Join-Path $PSScriptRoot 'windows-release-policy.ps1')

function Assert-AbsolutePath([string]$Path) {
    if (-not [IO.Path]::IsPathFullyQualified($Path) -or $Path -match '[\x00-\x1f<>"|?*]' -or
        $Path.StartsWith('\\?\') -or $Path.StartsWith('\\.\')) {
        throw 'Media staging paths must be ordinary absolute paths.'
    }
    $tail = $Path.Substring([IO.Path]::GetPathRoot($Path).Length).Replace('\', '/').TrimEnd('/')
    foreach ($part in $tail.Split('/')) {
        if ($part -in @('', '.', '..') -or $part.Contains(':') -or $part.EndsWith('.') -or $part.EndsWith(' ') -or
            $part -match '^(?i:con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)') {
            throw 'Media staging paths must not contain traversal or Windows aliases.'
        }
    }
}

function Assert-PlainPath([string]$Path, [bool]$MustExist = $true) {
    Assert-AbsolutePath $Path
    $cursor = $Path
    $leaf = $null
    while (-not [string]::IsNullOrEmpty($cursor)) {
        $item = $null
        try { $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop }
        catch [Management.Automation.ItemNotFoundException] { }
        if ($null -ne $item) {
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw 'Media staging does not permit links/reparse points.'
            }
            if ($cursor -ne $Path -and -not $item.PSIsContainer) {
                throw 'Media staging parents must be ordinary directories.'
            }
            if ($cursor -eq $Path) { $leaf = $item }
        }
        $parent = [IO.Directory]::GetParent($cursor)
        $cursor = if ($null -eq $parent) { $null } else { $parent.FullName }
    }
    if ($MustExist -and $null -eq $leaf) { throw "Required media staging path is missing: $Path" }
}

function Read-BoundedBytes([string]$Path) {
    Assert-PlainPath $Path
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw 'Media staging input must be an ordinary file.' }
    $inputFile = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        if ($inputFile.Length -gt 1MB) { throw 'Media manifest exceeds its finite bound.' }
        $buffer = [IO.MemoryStream]::new()
        try { $inputFile.CopyTo($buffer); return ,$buffer.ToArray() }
        finally { $buffer.Dispose() }
    } finally { $inputFile.Dispose() }
}

function Get-BytesDigest([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

function Write-NewBytes([string]$Path, [byte[]]$Bytes) {
    Assert-PlainPath $Path $false
    $outputFile = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $outputFile.Write($Bytes, 0, $Bytes.Length) }
    finally { $outputFile.Dispose() }
}

function Copy-InventoriedFile([string]$Source, [string]$Target, [long]$Length, [string]$Expected) {
    Assert-PlainPath $Source
    Assert-PlainPath $Target $false
    $before = Get-Item -LiteralPath $Source -Force
    if ($before.Length -ne $Length) { throw 'Media runtime source size changed before staging.' }
    $inputFile = [IO.File]::Open($Source, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    $outputFile = $null
    $sha = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
    $bytes = 0L
    try {
        $outputFile = [IO.File]::Open($Target, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        $buffer = [byte[]]::new(1MB)
        while (($read = $inputFile.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $sha.AppendData($buffer, 0, $read)
            $outputFile.Write($buffer, 0, $read)
            $bytes += $read
        }
        $digest = [BitConverter]::ToString($sha.GetHashAndReset()).Replace('-', '').ToLowerInvariant()
        if ($bytes -ne $Length -or $digest -cne $Expected) {
            throw "Media runtime source does not match its pinned size/SHA-256: $Source"
        }
        $after = Get-Item -LiteralPath $Source -Force
        if ($before.Length -ne $after.Length -or $before.LastWriteTimeUtc -ne $after.LastWriteTimeUtc) {
            throw 'Media runtime source changed during staging.'
        }
        return [ordered]@{ length = $bytes; sha256 = $digest }
    } finally {
        if ($null -ne $outputFile) { $outputFile.Dispose() }
        $inputFile.Dispose()
        $sha.Dispose()
    }
}

if (-not $IsWindows) { throw 'The Windows media runtime stager requires Windows.' }
Assert-AbsolutePath $CandidateRoot
$candidate = [IO.Path]::GetFullPath($CandidateRoot)
$allowed = @('build', 'dist', '.validation') | Where-Object {
    $prefix = [IO.Path]::GetFullPath((Join-Path $projectRoot $_)) + [IO.Path]::DirectorySeparatorChar
    $candidate.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
}
if (-not $allowed) { throw 'Media staging root must stay inside an owned build/dist/validation projection.' }
Assert-PlainPath $candidate $false
$runtime = Join-Path $candidate 'runtime'
$target = Join-Path $runtime 'media'
$receiptPath = Join-Path $runtime 'media-runtime-manifest.json'
foreach ($path in @($target, $receiptPath)) {
    Assert-PlainPath $path $false
    if (Test-Path -LiteralPath $path) { throw "Media output already exists; refusing merge or overwrite: $path" }
}

$source = Join-Path $projectRoot 'runtime/media'
$manifestBytes = Read-BoundedBytes (Join-Path $source 'manifest.json')
$manifest = [Text.UTF8Encoding]::new($false, $true).GetString($manifestBytes).TrimStart([char]0xfeff) | ConvertFrom-Json -AsHashtable
$bundledRelease = Test-BundledWindowsRelease $ReleaseVersion
$review = 'Internal development runtime only; review exact binaries and included licenses before release.'
$expectedPaths = @('avcodec-63.dll', 'avdevice-63.dll', 'avfilter-12.dll', 'avformat-63.dll', 'avutil-61.dll',
    'ffmpeg.exe', 'ffprobe.exe', 'notices/LICENSE.txt', 'notices/yt-dlp-LICENSE',
    'notices/yt-dlp-THIRD_PARTY_LICENSES.txt', 'swresample-7.dll', 'swscale-10.dll', 'yt-dlp.exe')
if ($manifest.schema_version -ne 1 -or
    $manifest.files -isnot [Collections.IDictionary] -or $manifest.files.Count -ne $expectedPaths.Count -or
    $manifest.tools -isnot [Collections.IDictionary] -or $manifest.tools.Count -ne 3) {
    throw 'Unsupported media inventory.'
}
if (-not $bundledRelease -and ($manifest.redistribution_review -cne $review -or @($manifest.sources).Count -ne 2)) {
    throw 'The legacy media inventory must retain its original provenance.'
}
$lengths = @{}
foreach ($relative in $expectedPaths) {
    if (-not $manifest.files.Contains($relative) -or [string]$manifest.files[$relative] -cnotmatch '^[0-9a-f]{64}$') {
        throw 'The complete pinned media executable, shared DLL and notice inventory is required.'
    }
    $path = Join-Path $source $relative
    Assert-PlainPath $path
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw 'Media runtime inputs must be ordinary files.' }
    $length = (Get-Item -LiteralPath $path -Force).Length
    $limit = if ($relative.StartsWith('notices/')) { 2MB } else { 256MB }
    if ($length -le 0 -or $length -gt $limit) { throw 'Media runtime input exceeds its finite bound.' }
    $lengths[$relative] = $length
}
foreach ($name in @('ffmpeg', 'ffprobe', 'yt_dlp')) {
    $tool = $manifest.tools[$name]
    $relative = if ($name -eq 'yt_dlp') { 'yt-dlp.exe' } else { "$name.exe" }
    if ($tool -isnot [Collections.IDictionary] -or $tool.path -cne $relative -or
        $tool.sha256 -cne $manifest.files[$relative] -or $tool.version -isnot [string] -or
        [string]::IsNullOrWhiteSpace($tool.version) -or $tool.version.Length -gt 512) {
        throw 'Media tool records must match the complete pinned file inventory.'
    }
}
if (-not $bundledRelease) {
    $sourceNames = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($asset in $manifest.sources) {
        $url = $null
        if ($asset.Name -cnotin @('ffmpeg.zip', 'yt-dlp.exe') -or -not $sourceNames.Add([string]$asset.Name) -or
            [string]$asset.Hash -cnotmatch '^[0-9a-f]{64}$' -or
            -not [Uri]::TryCreate([string]$asset.Url, [UriKind]::Absolute, [ref]$url) -or
            $url.Scheme -cne 'https' -or $url.Host -cne 'github.com' -or -not [string]::IsNullOrEmpty($url.UserInfo)) {
            throw 'Media source provenance must retain the pinned GitHub archive identities.'
        }
    }
}

$staging = $null
try {
    Assert-PlainPath $runtime
    $staging = Join-Path $runtime ('.media-staging-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging -ErrorAction Stop | Out-Null
    $payload = Join-Path $staging 'payload'
    [void][IO.Directory]::CreateDirectory((Join-Path $payload 'notices'))
    $records = @(foreach ($relative in $expectedPaths) {
        $copied = Copy-InventoriedFile (Join-Path $source $relative) (Join-Path $payload $relative) $lengths[$relative] $manifest.files[$relative]
        [ordered]@{ path = $relative; length = $copied.length; sha256 = $copied.sha256 }
    })
    Write-NewBytes (Join-Path $payload 'manifest.json') $manifestBytes
    $records += [ordered]@{ path = 'manifest.json'; length = $manifestBytes.Length; sha256 = (Get-BytesDigest $manifestBytes) }
    $totalBytes = 0L
    foreach ($record in $records) { $totalBytes += [long]$record['length'] }
    $receipt = [ordered]@{
        schema_version = 1
        runtime_id = 'media'
        platform = 'windows-x86_64'
        package_profile = $PackageProfile
        distribution_scope = if ($bundledRelease) { 'bundled_package' } else { 'internal_testing_only' }
        source_manifest = 'runtime/media/manifest.json'
        redistribution_review = if ($bundledRelease) { $null } else { $review }
        runtime_acceptance = 'not_yet_verified'
        file_count = $records.Count
        total_bytes = $totalBytes
        files = @($records | Sort-Object path)
    }
    $temporaryReceipt = Join-Path $staging 'media-runtime-manifest.json'
    Write-NewBytes $temporaryReceipt ([Text.UTF8Encoding]::new($false).GetBytes(($receipt | ConvertTo-Json -Depth 5) + [Environment]::NewLine))
    foreach ($path in @($runtime, $target, $receiptPath)) { Assert-PlainPath $path $false }
    [IO.Directory]::Move($payload, $target)
    [IO.File]::Move($temporaryReceipt, $receiptPath)
    [IO.Directory]::Delete($staging)
    Write-Output 'Media runtime staged from local inputs without execution: pinned tools, shared DLLs, original notices and unchanged inventory.'
} catch {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
        Write-Warning "Incomplete media staging was retained for diagnosis: $staging"
    }
    throw
}
