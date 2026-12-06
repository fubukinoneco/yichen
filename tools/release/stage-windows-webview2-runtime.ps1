#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ArchivePath,
    [Parameter(Mandatory)][string]$CandidateRoot,
    [string]$SourcePinPath = 'third_party/webview2/windows-x86_64.json',
    [string]$SourceDirectory
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot '..\powershell\file-hash.ps1')
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))

function Assert-AbsolutePath([string]$Path) {
    if (-not [IO.Path]::IsPathFullyQualified($Path) -or $Path -match '[\x00-\x1f<>"|?*]' -or
        $Path.StartsWith('\\?\') -or $Path.StartsWith('\\.\')) {
        throw 'WebView2 staging paths must be ordinary absolute paths.'
    }
    $tail = $Path.Substring([IO.Path]::GetPathRoot($Path).Length).Replace('\', '/').TrimEnd('/')
    foreach ($part in $tail.Split('/')) {
        if ($part -in @('', '.', '..') -or $part.Contains(':') -or $part.EndsWith('.') -or $part.EndsWith(' ') -or
            $part -match '^(?i:con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)') {
            throw 'WebView2 staging paths must not contain traversal or Windows aliases.'
        }
    }
}

function Assert-PlainPath([string]$Path, [bool]$MustExist = $true) {
    Assert-AbsolutePath $Path
    $cursor = $Path
    while (-not [string]::IsNullOrEmpty($cursor)) {
        if (Test-Path -LiteralPath $cursor) {
            $item = Get-Item -LiteralPath $cursor -Force
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw 'WebView2 staging does not permit links/reparse points.'
            }
            if ($cursor -ne $Path -and -not $item.PSIsContainer) {
                throw 'WebView2 staging parents must be ordinary directories.'
            }
        }
        $parent = [IO.Directory]::GetParent($cursor)
        $cursor = if ($null -eq $parent) { $null } else { $parent.FullName }
    }
    if ($MustExist -and -not (Test-Path -LiteralPath $Path)) {
        throw "Required WebView2 staging path is missing: $Path"
    }
}

function Assert-Relative([string]$Relative) {
    if ([string]::IsNullOrWhiteSpace($Relative) -or $Relative -match '(^/|\\|:|(^|/)\.\.?(/|$)|//|/$|[\x00-\x1f<>"|?*])') {
        throw 'WebView2 manifest relative path is invalid.'
    }
    foreach ($part in $Relative.Split('/')) {
        if ($part.EndsWith('.') -or $part.EndsWith(' ') -or $part -match '^(?i:con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)') {
            throw 'WebView2 manifest path contains a Windows alias.'
        }
    }
}

function Assert-Amd64Pe([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $dos = [byte[]]::new(64)
        if ($stream.Read($dos, 0, $dos.Length) -ne $dos.Length -or [BitConverter]::ToUInt16($dos, 0) -ne 0x5a4d) {
            throw "WebView2 runtime binary has no DOS header: $Path"
        }
        $offset = [BitConverter]::ToInt32($dos, 0x3c)
        $pe = [byte[]]::new(26)
        if ($offset -lt $dos.Length -or [long]$offset + $pe.Length -gt $stream.Length) {
            throw "WebView2 runtime binary has an invalid PE offset: $Path"
        }
        $stream.Position = $offset
        if ($stream.Read($pe, 0, $pe.Length) -ne $pe.Length -or [BitConverter]::ToUInt32($pe, 0) -ne 0x4550 -or
            [BitConverter]::ToUInt16($pe, 4) -ne 0x8664 -or [BitConverter]::ToUInt16($pe, 24) -ne 0x20b) {
            throw "WebView2 runtime binary must be Windows x64: $Path"
        }
    } finally { $stream.Dispose() }
}

function Get-RuntimeInventory([string]$Root) {
    Assert-PlainPath $Root
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) { throw 'WebView2 source must be an ordinary directory.' }
    $files = [Collections.Generic.List[IO.FileInfo]]::new()
    $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $directories = [Collections.Generic.List[string]]::new()
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($Root)
    $total = 0L
    while ($pending.Count -gt 0) {
        foreach ($entry in Get-ChildItem -LiteralPath ($pending.Pop()) -Force) {
            if (($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'WebView2 tree contains a link/reparse point.' }
            $relative = [IO.Path]::GetRelativePath($Root, $entry.FullName).Replace('\', '/')
            Assert-Relative $relative
            if (-not $paths.Add($relative)) { throw 'WebView2 tree contains duplicate Windows paths.' }
            if ($entry.Name -match '^(?i:User Data|Default|Profile [0-9]+|Local State|Preferences|Secure Preferences|Cookies|History|runtime_state|resource-data)$') {
                throw 'WebView2 software staging must not include a user profile or personal data.'
            }
            if ($entry.PSIsContainer) {
                $directories.Add($relative)
                $pending.Push($entry.FullName)
            } else {
                $files.Add($entry)
                $total += $entry.Length
            }
            if ($files.Count -gt 100000 -or $directories.Count -gt 100000 -or $total -gt 8GB) {
                throw 'WebView2 inventory exceeds its finite bound.'
            }
        }
    }
    return @{ Files = $files; Directories = $directories; Total = $total }
}

function Copy-InventoriedFile([IO.FileInfo]$Source, [string]$Target) {
    Assert-PlainPath $Source.FullName
    Assert-PlainPath $Target $false
    $before = Get-Item -LiteralPath $Source.FullName -Force
    if ($before.Length -ne $Source.Length -or $before.LastWriteTimeUtc -ne $Source.LastWriteTimeUtc) {
        throw 'WebView2 source changed before staging.'
    }
    $inputFile = [IO.File]::Open($Source.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    $outputFile = $null
    $sha = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
    $length = 0L
    try {
        $outputFile = [IO.File]::Open($Target, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        $buffer = [byte[]]::new(1MB)
        while (($read = $inputFile.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $sha.AppendData($buffer, 0, $read)
            $outputFile.Write($buffer, 0, $read)
            $length += $read
        }
        $after = Get-Item -LiteralPath $Source.FullName -Force
        if ($length -ne $before.Length -or $before.Length -ne $after.Length -or $before.LastWriteTimeUtc -ne $after.LastWriteTimeUtc) {
            throw 'WebView2 source changed during staging.'
        }
        return [ordered]@{
            length = $length
            sha256 = [BitConverter]::ToString($sha.GetHashAndReset()).Replace('-', '').ToLowerInvariant()
        }
    } finally {
        if ($null -ne $outputFile) { $outputFile.Dispose() }
        $inputFile.Dispose()
        $sha.Dispose()
    }
}

if (-not $IsWindows) { throw 'WebView2 runtime staging requires Windows.' }
if (($CandidateRoot -split '[\\/]') -contains '..') { throw 'WebView2 candidate root must not contain traversal.' }
Assert-AbsolutePath $CandidateRoot
$candidate = [IO.Path]::GetFullPath($CandidateRoot)
$allowed = @('build', 'dist', '.validation') | Where-Object {
    $prefix = [IO.Path]::GetFullPath((Join-Path $projectRoot $_)) + [IO.Path]::DirectorySeparatorChar
    $candidate.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
}
if (-not $allowed) { throw 'WebView2 staging root must stay inside an owned build/dist/validation projection.' }
Assert-PlainPath $candidate $false
$runtime = Join-Path $candidate 'runtime'
$target = Join-Path $runtime 'webview2'
$receiptPath = Join-Path $runtime 'webview2-runtime-manifest.json'
$sourcePinRelative = 'dependency-sources/webview2-windows-x86_64.json'
$sourcePinTarget = Join-Path $candidate $sourcePinRelative
foreach ($path in @($target, $receiptPath, $sourcePinTarget)) {
    Assert-PlainPath $path $false
    if (Test-Path -LiteralPath $path) { throw "WebView2 output already exists; refusing merge or overwrite: $path" }
}

$pinPath = if ([IO.Path]::IsPathRooted($SourcePinPath)) { [IO.Path]::GetFullPath($SourcePinPath) }
    else { [IO.Path]::GetFullPath((Join-Path $projectRoot $SourcePinPath)) }
Assert-PlainPath $pinPath
if ((Get-Item -LiteralPath $pinPath).Length -gt 1MB) { throw 'WebView2 source pin exceeds its finite bound.' }
$pinBytes = [IO.File]::ReadAllBytes($pinPath)
$pin = [Text.Encoding]::UTF8.GetString($pinBytes).TrimStart([char]0xfeff) | ConvertFrom-Json
if ($pin.schema_version -ne 1 -or
    $pin.platform -ne 'windows-x86_64' -or $pin.distribution_provider -ne 'Microsoft' -or
    $pin.distribution_mode -notin @('fixed_version', 'bundled_preview') -or $pin.release_directory -ne 'runtime/webview2' -or
    [string]$pin.version -notmatch '^\d+\.\d+\.\d+\.\d+$' -or
    [string]$pin.archive_sha256 -notmatch '^[0-9a-f]{64}$' -or
    [long]$pin.archive_size_bytes -le 0 -or [long]$pin.archive_size_bytes -gt 2GB) {
    throw 'Unsupported WebView2 source pin.'
}
$preview = $pin.distribution_mode -eq 'bundled_preview'
$noticeTarget = $null
$noticeBytes = $null
if ($preview) {
    if ($pin.product -cne 'Microsoft Edge Beta' -or $pin.version -cne '157.0.4341.24' -or
        $pin.channel -cne 'beta' -or $pin.acceptance -cne 'internal_testing' -or
        $pin.archive_format -cne 'msi' -or $pin.archive_file -cne 'MicrosoftEdgeBetaEnterpriseX64.msi' -or
        $pin.source_kind -cne 'installed_version_directory' -or 'archive_root' -in $pin.PSObject.Properties.Name) {
        throw 'Unsupported bundled preview WebView2 source pin.'
    }
    Assert-Relative ([string]$pin.source_directory)
} elseif ($pin.product -ne 'Microsoft Edge WebView2 Runtime' -or
    $pin.archive_file -cne "Microsoft.WebView2.FixedVersionRuntime.$($pin.version).x64.cab" -or
    $pin.archive_root -ne "Microsoft.WebView2.FixedVersionRuntime.$($pin.version).x64/" -or
    -not [string]::IsNullOrWhiteSpace($SourceDirectory)) {
    throw 'Unsupported Fixed WebView2 source pin or directory override.'
}
if (-not $preview -and $pin.PSObject.Properties['release_notice']) {
    if ($pin.release_notice -cne 'docs/third-party/webview2/NOTICE.txt') { throw 'Invalid Fixed WebView2 notice projection.' }
    $noticeSource = Join-Path $projectRoot 'third_party/webview2/notices/NOTICE.txt'
    Assert-PlainPath $noticeSource
    if ((Get-Item -LiteralPath $noticeSource).Length -gt 64KB) { throw 'Fixed WebView2 notice exceeds its finite bound.' }
    $noticeBytes = [IO.File]::ReadAllBytes($noticeSource)
    if ($noticeBytes.Length -eq 0) { throw 'Fixed WebView2 notice is empty.' }
    $noticeTarget = Join-Path $candidate ([string]$pin.release_notice)
    Assert-PlainPath $noticeTarget $false
    if (Test-Path -LiteralPath $noticeTarget) { throw 'Fixed WebView2 notice already exists; refusing overwrite.' }
}
Assert-Relative ([string]$pin.archive_file)
if ([string]$pin.archive_file -match '/') { throw 'WebView2 source archive must have a single filename.' }
$required = @($pin.required_files)
if ($required.Count -lt 1 -or $required.Count -gt 1024) { throw 'WebView2 required-file inventory exceeds its finite bound.' }
$requiredPaths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($relative in $required) {
    Assert-Relative ([string]$relative)
    if (-not $requiredPaths.Add([string]$relative)) { throw 'WebView2 required-file inventory contains duplicate Windows paths.' }
}
$archive = if ([IO.Path]::IsPathRooted($ArchivePath)) {
    [IO.Path]::GetFullPath($ArchivePath)
} else {
    [IO.Path]::GetFullPath((Join-Path $projectRoot $ArchivePath))
}
Assert-PlainPath $archive
if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) { throw 'WebView2 archive must be a regular file.' }
$source = $null
$sourceInventory = $null
if ($preview) {
    $pinnedSource = [IO.Path]::GetFullPath((Join-Path $projectRoot ([string]$pin.source_directory)))
    if ([string]::IsNullOrWhiteSpace($SourceDirectory)) { $SourceDirectory = $pinnedSource }
    $source = if ([IO.Path]::IsPathRooted($SourceDirectory)) { $SourceDirectory } else { Join-Path $projectRoot $SourceDirectory }
    Assert-PlainPath $source
    $source = [IO.Path]::GetFullPath($source)
    $projectPrefix = $projectRoot + [IO.Path]::DirectorySeparatorChar
    if (-not $source.StartsWith($projectPrefix, [StringComparison]::OrdinalIgnoreCase) -or
        -not $source.Equals($pinnedSource, [StringComparison]::OrdinalIgnoreCase) -or
        $source.StartsWith($candidate + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        $candidate.StartsWith($source + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        $source.Equals($candidate, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Bundled preview WebView2 source must match its separate project-owned pinned directory.'
    }
    $sourceInventory = Get-RuntimeInventory $source
} else {
    $expand = Join-Path $env:SystemRoot 'System32/expand.exe'
    if (-not (Test-Path -LiteralPath $expand -PathType Leaf)) { throw 'The Windows CAB expansion utility is unavailable.' }
}

$staging = $null
# The original CAB/MSI stays immutable; preview MSI bytes are provenance, never executed.
$archiveLock = [IO.File]::Open($archive, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
try {
    if ($archiveLock.Length -ne [long]$pin.archive_size_bytes -or (Get-Sha256Hex -LiteralPath $archive) -ne $pin.archive_sha256) {
        throw 'WebView2 archive does not match its pinned size/SHA-256.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $archive
    if ($signature.Status -ne 'Valid' -or $null -eq $signature.SignerCertificate -or
        $signature.SignerCertificate.Subject -notmatch '(?:^|,\s*)O=Microsoft Corporation(?:,|$)') {
        throw 'WebView2 source archive Microsoft signature validation failed.'
    }
    Assert-PlainPath $runtime $false
    [void][IO.Directory]::CreateDirectory($runtime)
    $staging = Join-Path $runtime ('.webview2-staging-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging -ErrorAction Stop | Out-Null
    if ($preview) {
        $extracted = Join-Path $staging 'payload'
        [void][IO.Directory]::CreateDirectory($extracted)
        foreach ($relative in $sourceInventory.Directories) {
            [void][IO.Directory]::CreateDirectory((Join-Path $extracted $relative))
        }
        $records = @(foreach ($file in $sourceInventory.Files) {
            $relative = [IO.Path]::GetRelativePath($source, $file.FullName).Replace('\', '/')
            $copied = Copy-InventoriedFile $file (Join-Path $extracted $relative)
            [ordered]@{ path = $relative; length = $copied.length; sha256 = $copied.sha256 }
        })
        $after = Get-RuntimeInventory $source
        $beforePaths = @($sourceInventory.Files | ForEach-Object {
            '{0}|{1}|{2}' -f [IO.Path]::GetRelativePath($source, $_.FullName), $_.Length, $_.LastWriteTimeUtc.Ticks
        } | Sort-Object)
        $afterPaths = @($after.Files | ForEach-Object {
            '{0}|{1}|{2}' -f [IO.Path]::GetRelativePath($source, $_.FullName), $_.Length, $_.LastWriteTimeUtc.Ticks
        } | Sort-Object)
        if (($beforePaths -join "`n") -cne ($afterPaths -join "`n") -or
            (@($sourceInventory.Directories | Sort-Object) -join "`n") -cne (@($after.Directories | Sort-Object) -join "`n")) {
            throw 'WebView2 source tree changed during staging.'
        }
    } else {
        $expanded = & $expand '-F:*' $archive $staging 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) { throw "Fixed WebView2 CAB expansion failed: $expanded" }
        $top = @(Get-ChildItem -LiteralPath $staging -Force)
        $archiveRoot = ([string]$pin.archive_root).TrimEnd('/')
        if ($top.Count -ne 1 -or $top[0].Name -cne $archiveRoot -or -not $top[0].PSIsContainer) {
            throw 'Fixed WebView2 CAB does not have the pinned archive root.'
        }
        $extracted = $top[0].FullName
    }
    $inventory = Get-RuntimeInventory $extracted
    $files = $inventory.Files
    $total = $inventory.Total
    $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($file in $files) { [void]$paths.Add([IO.Path]::GetRelativePath($extracted, $file.FullName).Replace('\', '/')) }
    foreach ($relative in $required) {
        if (-not $paths.Contains([string]$relative)) { throw "WebView2 payload is missing required file: $relative" }
    }
    foreach ($relative in @('msedgewebview2.exe', 'msedge.dll')) {
        $binary = Join-Path $extracted $relative
        Assert-Amd64Pe $binary
        $signature = Get-AuthenticodeSignature -LiteralPath $binary
        if ($signature.Status -ne 'Valid' -or $null -eq $signature.SignerCertificate -or
            $signature.SignerCertificate.Subject -notmatch '(?:^|,\s*)O=Microsoft Corporation(?:,|$)' -or
            [Diagnostics.FileVersionInfo]::GetVersionInfo($binary).FileVersion.Trim() -ne $pin.version) {
            throw "WebView2 Microsoft signature/version validation failed: $relative"
        }
    }
    if (-not $preview) { $records = @(foreach ($file in $files) {
        $before = Get-Item -LiteralPath $file.FullName -Force
        $digest = Get-Sha256Hex -LiteralPath $file.FullName
        $after = Get-Item -LiteralPath $file.FullName -Force
        if ($before.Length -ne $after.Length -or $before.LastWriteTimeUtc -ne $after.LastWriteTimeUtc) {
            throw 'Extracted WebView2 file changed during inventory hashing.'
        }
        [ordered]@{
            path = [IO.Path]::GetRelativePath($extracted, $file.FullName).Replace('\', '/')
            length = [long]$before.Length
            sha256 = $digest
        }
    }) }
    $receipt = [ordered]@{
        schema_version = 1
        runtime_id = 'webview2'
        runtime_version = [string]$pin.version
        platform = 'windows-x86_64'
        distribution_mode = [string]$pin.distribution_mode
        source_pin = $sourcePinRelative
        archive_file = [string]$pin.archive_file
        archive_size_bytes = [long]$pin.archive_size_bytes
        archive_sha256 = [string]$pin.archive_sha256
        file_count = $files.Count
        total_bytes = $total
        runtime_acceptance = 'not_yet_verified'
        files = @($records | Sort-Object path)
    }
    if ($preview) {
        $receipt.archive_format = [string]$pin.archive_format
        $receipt.channel = [string]$pin.channel
        $receipt.source_kind = [string]$pin.source_kind
    }
    $temporaryReceipt = Join-Path $staging 'webview2-runtime-manifest.json'
    $temporaryPin = Join-Path $staging 'webview2-windows-x86_64.json'
    [IO.File]::WriteAllText($temporaryReceipt, ($receipt | ConvertTo-Json -Depth 5) + [Environment]::NewLine, [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllBytes($temporaryPin, $pinBytes)
    if ($null -ne $noticeTarget) {
        $temporaryNotice = Join-Path $staging 'NOTICE.txt'
        [IO.File]::WriteAllBytes($temporaryNotice, $noticeBytes)
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($noticeTarget))
    }
    Assert-PlainPath $runtime
    Assert-PlainPath ([IO.Path]::GetDirectoryName($sourcePinTarget)) $false
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($sourcePinTarget))
    [IO.Directory]::Move($extracted, $target)
    [IO.File]::Move($temporaryPin, $sourcePinTarget)
    [IO.File]::Move($temporaryReceipt, $receiptPath)
    if ($null -ne $noticeTarget) { [IO.File]::Move($temporaryNotice, $noticeTarget) }
    [IO.Directory]::Delete($staging)
    Write-Output "WebView2 staged ($($pin.distribution_mode)): $($pin.version), $($files.Count) files, $total bytes. Runtime execution/clean Windows acceptance is not yet verified."
} catch {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
        Write-Warning "Incomplete WebView2 staging was retained for diagnosis: $staging"
    }
    throw
} finally {
    $archiveLock.Dispose()
}
