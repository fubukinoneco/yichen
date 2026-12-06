#requires -Version 7.0

. (Join-Path $PSScriptRoot 'file-hash.ps1')

function Get-ApprovedNativeCpuManifestSha256 {
    return '548221441677e64d1967a9e1d1a430e754d5d7a0708412b125528f76d63a9d5f'
}

function Test-NativeCpuDependencyFilePath([string]$RelativePath) {
    return $RelativePath.StartsWith('python-runtime/Lib/site-packages/', [StringComparison]::OrdinalIgnoreCase)
}

function Test-NativeSovitsProgramPath([string]$RelativePath) {
    return $RelativePath -ceq 'runtime.json' -or $RelativePath -cmatch '^(minimal|nltk_data|licenses)/'
}

function Test-NativeCpuProtectedFilePath([string]$RelativePath) {
    return (($RelativePath -split '/') -icontains 'data') -or
        [IO.Path]::GetExtension($RelativePath) -iin @('.db', '.sqlite', '.sqlite3', '.log', '.pid')
}

function Assert-NativeCpuRuntimePersistencePath([string]$RelativePath) {
    if ([string]::IsNullOrWhiteSpace($RelativePath) -or $RelativePath -match '[\\:\x00-\x1f*?<>|"]' -or
        $RelativePath.StartsWith('/') -or @($RelativePath -split '/' | Where-Object {
            $_ -in @('', '.', '..') -or $_ -cne $_.TrimEnd([char[]]'. ') -or
            $_ -match '^(?i:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\..*)?$'
        }).Count -ne 0) { throw "Native CPU manifest path is not canonical: $RelativePath" }
    if ($RelativePath -cne 'runtime.json' -and $RelativePath -cnotmatch '^(python-runtime|minimal|nltk_data|licenses)/') {
        throw "Native CPU manifest path is outside the runtime layout: $RelativePath"
    }
    foreach ($segment in $RelativePath -split '/') {
        if ($segment -iin @('resource-data', 'runtime_state', 'postmaster.pid', 'pg_internal.init')) {
            throw "Native CPU manifest contains reserved persistent state: $RelativePath"
        }
    }
    if ((Test-NativeCpuProtectedFilePath $RelativePath) -and -not (Test-NativeCpuDependencyFilePath $RelativePath)) {
        throw "Native CPU persistent-looking file is outside the approved dependency scope: $RelativePath"
    }
}

function Assert-NativeCpuPlainPath([string]$LiteralPath, [switch]$File) {
    $cursor = [IO.Path]::GetFullPath($LiteralPath)
    $first = $true
    while (-not [string]::IsNullOrEmpty($cursor)) {
        $attributes = [IO.File]::GetAttributes($cursor)
        if (($attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "Native CPU policy path is a reparse point: $cursor" }
        if ($first -and $File -and ($attributes -band [IO.FileAttributes]::Directory) -ne 0) {
            throw "Native CPU policy input must be a file: $LiteralPath"
        }
        $first = $false
        $parent = [IO.Directory]::GetParent($cursor)
        $cursor = if ($null -eq $parent) { $null } else { $parent.FullName }
    }
}

function Assert-ApprovedNativeCpuManifest([string]$ManifestPath, [ref]$ManifestBytes) {
    Assert-NativeCpuPlainPath $ManifestPath -File
    if ([IO.FileInfo]::new($ManifestPath).Length -gt 32MB) { throw 'Native CPU manifest exceeds its finite bound.' }
    $bytes = [IO.File]::ReadAllBytes($ManifestPath)
    $digest = [Security.Cryptography.SHA256]::Create()
    try { $observed = [BitConverter]::ToString($digest.ComputeHash($bytes)).Replace('-', '').ToLowerInvariant() }
    finally { $digest.Dispose() }
    if ($observed -cne (Get-ApprovedNativeCpuManifestSha256)) { throw 'Native CPU manifest is not the approved verified source.' }
    $manifest = [Text.UTF8Encoding]::new($false, $true).GetString($bytes) | ConvertFrom-Json
    if ($manifest.schema_version -ne 2 -or $manifest.kind -cne 'runtime' -or $manifest.runtime_id -cne 'gpt-sovits-minimal' -or
        $manifest.backend -cne 'minimal_native' -or $manifest.profile -cne 'torch-2.10.0-cpu-native' -or
        $manifest.platform -cne 'windows-x86_64' -or $manifest.upstream_commit -cne '6916eb2e9c227aeb28468ce6fa86ad5b17ead532' -or
        $manifest.runner_sha256 -cne '8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14' -or
        $manifest.files -isnot [Array] -or $manifest.files.Count -lt 1 -or $manifest.files.Count -gt 100000) {
        throw 'Native CPU manifest contract is invalid.'
    }
    $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $total = 0L
    foreach ($record in $manifest.files) {
        $relative = [string]$record.path
        Assert-NativeCpuRuntimePersistencePath $relative
        if (-not $paths.Add($relative) -or [string]$record.sha256 -cnotmatch '^[a-f0-9]{64}$' -or
            ($record.length -isnot [long] -and $record.length -isnot [int]) -or $record.length -lt 0) {
            throw "Native CPU manifest record is invalid or duplicated: $relative"
        }
        $total += [long]$record.length
    }
    if (($manifest.bytes -isnot [long] -and $manifest.bytes -isnot [int]) -or $total -ne $manifest.bytes) {
        throw 'Native CPU manifest byte accounting is invalid.'
    }
    # This verifies only the pinned declaration, never the full runtime payload.
    if ($null -ne $ManifestBytes) { $ManifestBytes.Value = $bytes }
    return $manifest
}

function Get-ApprovedNativeCpuDependencyInventory([string]$CandidateRoot, [object[]]$Entries) {
    $nativeRelative = 'runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal'
    $nativeRoot = [IO.Path]::GetFullPath((Join-Path $CandidateRoot $nativeRelative))
    if (-not [IO.Directory]::Exists($nativeRoot)) { return $null }
    Assert-NativeCpuPlainPath $nativeRoot
    $nativePrefix = $nativeRoot + [IO.Path]::DirectorySeparatorChar
    $legacyName = 'sovits-runtime-manifest.json'
    $programSourceName = 'sovits-source.json'
    $programOnly = Test-Path -LiteralPath (Join-Path $nativeRoot $programSourceName)
    if ($programOnly -and (Test-Path -LiteralPath (Join-Path $nativeRoot $legacyName))) {
        throw 'Native SoVITS program source cannot coexist with the legacy CPU manifest.'
    }
    $manifestName = if ($programOnly) { $programSourceName } else { $legacyName }
    $manifestPath = Join-Path $nativeRoot $manifestName
    $manifest = Assert-ApprovedNativeCpuManifest $manifestPath
    $sidecarPath = Join-Path $CandidateRoot 'runtime/beichen-sidecar-manifest.json'
    Assert-NativeCpuPlainPath $sidecarPath -File
    if ([IO.FileInfo]::new($sidecarPath).Length -gt 32MB) { throw 'Beichen manifest exceeds its finite bound.' }
    $sidecar = [IO.File]::ReadAllText($sidecarPath) | ConvertFrom-Json
    if ($sidecar.schema_version -ne 1 -or $sidecar.runtime_id -cne 'beichen-sidecar') { throw 'Native CPU dependency binding requires the Beichen manifest.' }
    $sidecarPrefix = '_internal/runtime/gpt-sovits-minimal/'
    $bound = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($record in $sidecar.files) {
        $path = [string]$record.path
        if ($path.StartsWith($sidecarPrefix, [StringComparison]::OrdinalIgnoreCase)) {
            if (-not $bound.TryAdd($path.Substring($sidecarPrefix.Length), $record)) { throw "Native CPU sidecar binding is duplicated: $path" }
        }
    }
    $expected = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($record in $manifest.files) {
        if (-not $programOnly -or (Test-NativeSovitsProgramPath ([string]$record.path))) {
            $expected.Add([string]$record.path, $record)
        }
    }
    $expected.Add($manifestName, [pscustomobject]@{length = [IO.FileInfo]::new($manifestPath).Length; sha256 = (Get-ApprovedNativeCpuManifestSha256)})
    if ($bound.Count -ne $expected.Count) { throw 'Native CPU sidecar binding coverage differs from the approved manifest.' }
    $directories = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    [void]$directories.Add($nativeRoot)
    foreach ($relative in $expected.Keys) {
        $record = $expected[$relative]
        if (-not $bound.ContainsKey($relative) -or [long]$bound[$relative].length -ne [long]$record.length -or
            [string]$bound[$relative].sha256 -cne [string]$record.sha256) { throw "Native CPU sidecar binding differs: $relative" }
        $parent = [IO.Path]::GetDirectoryName([IO.Path]::GetFullPath((Join-Path $nativeRoot $relative)))
        while ($parent.StartsWith($nativePrefix, [StringComparison]::OrdinalIgnoreCase)) {
            [void]$directories.Add($parent)
            $parent = [IO.Path]::GetDirectoryName($parent)
        }
    }
    $dependencyFiles = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $dependencyDirectories = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $observed = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $Entries) {
        $full = [IO.Path]::GetFullPath($entry.FullName)
        if (-not $full.Equals($nativeRoot, [StringComparison]::OrdinalIgnoreCase) -and
            -not $full.StartsWith($nativePrefix, [StringComparison]::OrdinalIgnoreCase)) { continue }
        if (($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "Native CPU dependency is a reparse point: $full" }
        if ($entry.PSIsContainer) {
            if (-not $directories.Contains($full)) { throw "Native CPU contains an unlisted directory: $full" }
            $relative = [IO.Path]::GetRelativePath($nativeRoot, $full).Replace('\', '/')
            if (Test-NativeCpuDependencyFilePath ($relative + '/')) { [void]$dependencyDirectories.Add($full) }
            continue
        }
        $relative = [IO.Path]::GetRelativePath($nativeRoot, $full).Replace('\', '/')
        if (-not $expected.ContainsKey($relative) -or [long]$entry.Length -ne [long]$expected[$relative].length) {
            throw "Native CPU contains an unlisted or changed file: $relative"
        }
        [void]$observed.Add($relative)
        if (-not (Test-NativeCpuDependencyFilePath $relative)) { continue }
        if (Test-NativeCpuProtectedFilePath $relative) {
            Assert-NativeCpuPlainPath $full -File
            $before = [IO.FileInfo]::new($full)
            $beforeLength = $before.Length
            $beforeTime = $before.LastWriteTimeUtc
            if ((Get-Sha256Hex -LiteralPath $full) -cne [string]$expected[$relative].sha256) {
                throw "Native CPU protected dependency content changed: $relative"
            }
            $after = [IO.FileInfo]::new($full)
            if ($after.Length -ne $beforeLength -or $after.LastWriteTimeUtc -ne $beforeTime) { throw "Native CPU protected dependency changed during inspection: $relative" }
        }
        [void]$dependencyFiles.Add($full)
    }
    if ($observed.Count -ne $expected.Count) { throw 'Native CPU dependency files are missing from the candidate.' }
    # External environments do not grant any embedded persistent-path exemption.
    if ($programOnly) { return $null }
    return [pscustomobject]@{Files = $dependencyFiles; Directories = $dependencyDirectories}
}
