#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CandidateRoot
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))

function Assert-AbsolutePath([string]$Path) {
    if (-not [IO.Path]::IsPathFullyQualified($Path) -or $Path -match '[\x00-\x1f<>"|?*]' -or
        $Path.StartsWith('\\?\') -or $Path.StartsWith('\\.\')) {
        throw 'Chart staging paths must be ordinary absolute paths.'
    }
    $tail = $Path.Substring([IO.Path]::GetPathRoot($Path).Length).Replace('\', '/').TrimEnd('/')
    foreach ($part in $tail.Split('/')) {
        if ($part -in @('', '.', '..') -or $part.Contains(':') -or $part.EndsWith('.') -or $part.EndsWith(' ') -or
            $part -match '^(?i:con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)') {
            throw 'Chart staging paths must not contain traversal or Windows aliases.'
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
                throw 'Chart staging does not permit links/reparse points.'
            }
            if ($cursor -ne $Path -and -not $item.PSIsContainer) {
                throw 'Chart staging parents must be ordinary directories.'
            }
            if ($cursor -eq $Path) { $leaf = $item }
        }
        $parent = [IO.Directory]::GetParent($cursor)
        $cursor = if ($null -eq $parent) { $null } else { $parent.FullName }
    }
    if ($MustExist -and $null -eq $leaf) { throw "Required chart staging path is missing: $Path" }
}

function Read-BoundedBytes([string]$Path, [long]$Limit = 1MB) {
    Assert-PlainPath $Path
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw 'Chart staging input must be an ordinary file.' }
    $inputFile = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        if ($inputFile.Length -gt $Limit) { throw 'Chart staging input exceeds its finite bound.' }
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

function Copy-InventoriedFile([string]$Source, [string]$Target, [long]$Length, [string]$Expected = '') {
    Assert-PlainPath $Source
    Assert-PlainPath $Target $false
    $before = Get-Item -LiteralPath $Source -Force
    if ($before.Length -ne $Length) { throw 'Chart runtime source size changed before staging.' }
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
        if ($bytes -ne $Length -or ($Expected -and $digest -cne $Expected)) {
            throw "Chart runtime source does not match its pinned size/SHA-256: $Source"
        }
        $after = Get-Item -LiteralPath $Source -Force
        if ($before.Length -ne $after.Length -or $before.LastWriteTimeUtc -ne $after.LastWriteTimeUtc) {
            throw 'Chart runtime source changed during staging.'
        }
        return [ordered]@{ length = $bytes; sha256 = $digest }
    } finally {
        if ($null -ne $outputFile) { $outputFile.Dispose() }
        $inputFile.Dispose()
        $sha.Dispose()
    }
}

if (-not $IsWindows) { throw 'The Windows chart runtime stager requires Windows.' }
Assert-AbsolutePath $CandidateRoot
$candidate = [IO.Path]::GetFullPath($CandidateRoot)
$allowed = @('build', 'dist', '.validation') | Where-Object {
    $prefix = [IO.Path]::GetFullPath((Join-Path $projectRoot $_)) + [IO.Path]::DirectorySeparatorChar
    $candidate.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
}
if (-not $allowed) { throw 'Chart staging root must stay inside an owned build/dist/validation projection.' }
Assert-PlainPath $candidate $false
$runtime = Join-Path $candidate 'runtime'
$target = Join-Path $runtime 'data-chart'
$receiptPath = Join-Path $runtime 'data-chart-runtime-manifest.json'
$sourcePinRelative = 'dependency-sources/node-windows-x86_64.json'
$sourcePinTarget = Join-Path $candidate $sourcePinRelative
foreach ($path in @($target, $receiptPath, $sourcePinTarget)) {
    Assert-PlainPath $path $false
    if (Test-Path -LiteralPath $path) { throw "Chart output already exists; refusing merge or overwrite: $path" }
}

$pinBytes = Read-BoundedBytes (Join-Path $projectRoot 'third_party/node/windows-x86_64.json')
$pin = [Text.Encoding]::UTF8.GetString($pinBytes).TrimStart([char]0xfeff) | ConvertFrom-Json
if ($pin.schema_version -ne 1 -or $pin.product -ne 'Node.js' -or $pin.platform -ne 'windows-x86_64' -or
    $pin.distribution_provider -ne 'Node.js project' -or [string]$pin.version -notmatch '^\d+\.\d+\.\d+$' -or
    $pin.source_directory -cne "var/build-tools/node-v$($pin.version)-win-x64" -or
    $pin.release_directory -cne 'runtime/data-chart/node' -or @($pin.files).Count -ne 2) {
    throw 'Unsupported chart Node.js source pin.'
}
$nodeSources = @{}
foreach ($record in $pin.files) {
    if ($record.path -cnotin @('node.exe', 'LICENSE') -or $nodeSources.ContainsKey([string]$record.path) -or
        [long]$record.size_bytes -le 0 -or [long]$record.size_bytes -gt 256MB -or
        [string]$record.sha256 -cnotmatch '^[0-9a-f]{64}$') { throw 'Unsupported chart Node.js file inventory.' }
    $nodeSources[[string]$record.path] = $record
}
if (-not $nodeSources.ContainsKey('node.exe') -or -not $nodeSources.ContainsKey('LICENSE') -or
    [long]$nodeSources['LICENSE'].size_bytes -gt 1MB) { throw 'The complete pinned Node.js LICENSE is required.' }
$nodeHome = Join-Path $projectRoot ([string]$pin.source_directory)
$helper = Join-Path $projectRoot 'target/release/yichen-data-chart-renderer.exe'
foreach ($path in @((Join-Path $nodeHome 'node.exe'), (Join-Path $nodeHome 'LICENSE'), $helper)) {
    Assert-PlainPath $path
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Required chart runtime file is missing: $path" }
}
$helperLength = (Get-Item -LiteralPath $helper -Force).Length
if ($helperLength -le 0 -or $helperLength -gt 256MB) { throw 'Chart renderer exceeds its finite executable bound.' }
$selectionBytes = Read-BoundedBytes (Join-Path $projectRoot 'third_party/webview2/runtime-selection.json') 64KB
$selection = [Text.Encoding]::UTF8.GetString($selectionBytes).TrimStart([char]0xfeff) | ConvertFrom-Json
if ($selection.schema_version -ne 1 -or $selection.platform -ne 'windows-x86_64' -or
    $selection.distribution_mode -notin @('system_registered', 'fixed_version', 'bundled_preview') -or
    [string]$selection.required_version -notmatch '^\d+\.\d+\.\d+\.\d+$') {
    throw 'The shared WebView2 runtime-selection policy is invalid.'
}
if ($selection.distribution_mode -eq 'bundled_preview' -and
    ($selection.required_version -cne '157.0.4341.24' -or $selection.channel -cne 'beta' -or
        $selection.acceptance -cne 'internal_testing')) {
    throw 'The chart runtime requires the exact approved internal-testing bundled Beta preview selection.'
}
$sharedSelection = Read-BoundedBytes (Join-Path $runtime 'webview2-selection.json') 64KB
if ([Convert]::ToBase64String($selectionBytes) -cne [Convert]::ToBase64String($sharedSelection)) {
    throw 'Chart runtime selection must exactly match the shared WebView2 selection source.'
}

$staging = $null
try {
    Assert-PlainPath $runtime
    $staging = Join-Path $runtime ('.data-chart-staging-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging -ErrorAction Stop | Out-Null
    $payload = Join-Path $staging 'payload'
    [void][IO.Directory]::CreateDirectory((Join-Path $payload 'node'))
    $records = @(foreach ($name in @('node.exe', 'LICENSE')) {
        $record = $nodeSources[$name]
        $copied = Copy-InventoriedFile (Join-Path $nodeHome $name) (Join-Path $payload "node/$name") ([long]$record.size_bytes) ([string]$record.sha256)
        [ordered]@{ path = "node/$name"; length = $copied.length; sha256 = $copied.sha256 }
    })
    $copied = Copy-InventoriedFile $helper (Join-Path $payload 'yichen-data-chart-renderer.exe') $helperLength
    $records += [ordered]@{ path = 'yichen-data-chart-renderer.exe'; length = $copied.length; sha256 = $copied.sha256 }
    Write-NewBytes (Join-Path $payload 'runtime-selection.json') $selectionBytes
    $records += [ordered]@{ path = 'runtime-selection.json'; length = $selectionBytes.Length; sha256 = (Get-BytesDigest $selectionBytes) }
    $totalBytes = 0L
    foreach ($record in $records) { $totalBytes += [long]$record['length'] }
    $receipt = [ordered]@{
        schema_version = 1
        runtime_id = 'data-chart'
        platform = 'windows-x86_64'
        node_version = [string]$pin.version
        source_pin = $sourcePinRelative
        shared_webview2_selection = 'runtime/webview2-selection.json'
        runtime_acceptance = 'not_yet_verified'
        file_count = $records.Count
        total_bytes = $totalBytes
        files = @($records | Sort-Object path)
    }
    $temporaryPin = Join-Path $staging 'node-windows-x86_64.json'
    $temporaryReceipt = Join-Path $staging 'data-chart-runtime-manifest.json'
    Write-NewBytes $temporaryPin $pinBytes
    Write-NewBytes $temporaryReceipt ([Text.UTF8Encoding]::new($false).GetBytes(($receipt | ConvertTo-Json -Depth 5) + [Environment]::NewLine))
    Assert-PlainPath $runtime
    Assert-PlainPath ([IO.Path]::GetDirectoryName($sourcePinTarget)) $false
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($sourcePinTarget))
    foreach ($path in @($target, $receiptPath, $sourcePinTarget)) { Assert-PlainPath $path $false }
    [IO.Directory]::Move($payload, $target)
    [IO.File]::Move($temporaryPin, $sourcePinTarget)
    [IO.File]::Move($temporaryReceipt, $receiptPath)
    [IO.Directory]::Delete($staging)
    Write-Output 'Chart runtime staged without execution: pinned Node.js, complete LICENSE, first-party renderer and the shared WebView2 selection. Runtime acceptance is not yet verified.'
} catch {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
        Write-Warning "Incomplete chart staging was retained for diagnosis: $staging"
    }
    throw
}
