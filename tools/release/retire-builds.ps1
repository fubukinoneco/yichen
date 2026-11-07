#requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Plan', 'Apply')][string]$Mode = 'Plan',
    [Parameter(Mandatory)][string]$PlanPath,
    [string]$ExpectedPlanSha256,
    [string]$FormalDescriptorPath = 'A:\YiChen\active-release.json'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$buildRoot = Join-Path $projectRoot 'build'
$validationRoot = Join-Path $projectRoot '.validation'
$policy = 'manifest-owned-program-files-v1'
$fixedProtectedIds = @(
    'c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730',
    'd5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73',
    '87ecb3497974d5aa982c404beecd73e117fcd1f201b19ff3730b5066786d7715',
    'f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8'
)
$locks = [Collections.Generic.List[IDisposable]]::new()
$ordinal = [StringComparison]::OrdinalIgnoreCase

function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Get-OrdinaryAbsolutePath([string]$Path) {
    Assert-True (-not [string]::IsNullOrWhiteSpace($Path)) 'An ordinary absolute path is required.'
    Assert-True ($Path -match '^[A-Za-z]:[\\/]') "Not an ordinary local absolute path: $Path"
    Assert-True ($Path -notmatch '[:]' -or $Path.Substring(2) -notmatch ':') "Alternate data stream path rejected: $Path"
    Assert-True ($Path -notmatch '[\x00-\x1f<>"|?*]') "Invalid ordinary path: $Path"
    foreach ($part in ($Path.Substring(3) -split '[\\/]')) {
        Assert-True ($part -ne '.' -and $part -ne '..' -and $part.TrimEnd(' ', '.') -ceq $part) "Noncanonical path segment: $Path"
    }
    return [IO.Path]::GetFullPath($Path).TrimEnd([IO.Path]::DirectorySeparatorChar)
}

function Test-Child([string]$Path, [string]$Parent) {
    return $Path.StartsWith($Parent.TrimEnd('\') + '\', $ordinal)
}

function Assert-OrdinaryAncestors([string]$Path, [switch]$AllowMissingLeaf) {
    $canonical = Get-OrdinaryAbsolutePath $Path
    $drive = [IO.Path]::GetPathRoot($canonical)
    $current = $drive
    $parts = @($canonical.Substring($drive.Length) -split '\\' | Where-Object { $_ -ne '' })
    for ($index = -1; $index -lt $parts.Count; $index++) {
        if ($index -ge 0) { $current = [IO.Path]::Combine($current, $parts[$index]) }
        try { $attributes = [IO.File]::GetAttributes($current) } catch [IO.FileNotFoundException] {
            # Windows can report an absent parent directory as FileNotFound as well.
            if ($AllowMissingLeaf) { return $false }
            throw
        } catch [IO.DirectoryNotFoundException] {
            if ($AllowMissingLeaf) { return $false }
            throw
        }
        Assert-True (($attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) "Reparse point rejected: $current"
        if ($index -lt $parts.Count - 1) {
            Assert-True (($attributes -band [IO.FileAttributes]::Directory) -ne 0) "Non-directory ancestor: $current"
        }
    }
    return $true
}

function Assert-DirectBuildRoot([string]$Root) {
    $canonical = Get-OrdinaryAbsolutePath $Root
    Assert-True ([IO.Path]::GetDirectoryName($canonical).Equals($buildRoot, $ordinal)) "Retirement root must be a direct child of build/: $Root"
    Assert-True ([IO.Path]::GetFileName($canonical) -notmatch '^(?i:data|resource-data|runtime_state|identity|runtime|model-assets|ocr-runtime-source|ocr-cuda-runtime-source|dist|cache|caches|evidence|\.validation)$') "Protected build root: $Root"
    Assert-True (Assert-OrdinaryAncestors $canonical) "Absent build root: $Root"
    Assert-True ([IO.Directory]::Exists($canonical)) "Build root is not a directory: $Root"
    return $canonical
}

function Read-Metadata([string]$Path, [switch]$KeepOpen) {
    $canonical = Get-OrdinaryAbsolutePath $Path
    $null = Assert-OrdinaryAncestors $canonical
    Assert-True (-not [IO.Directory]::Exists($canonical)) "Metadata is not an ordinary file: $Path"
    $stream = [IO.File]::Open($canonical, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        $before = [IO.FileInfo]::new($canonical)
        $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant()
        $stream.Position = 0
        $reader = [IO.StreamReader]::new($stream, [Text.UTF8Encoding]::new($false, $true), $true, 65536, $true)
        try { $value = ConvertFrom-Json -InputObject $reader.ReadToEnd() -AsHashtable -Depth 64 } finally { $reader.Dispose() }
        $after = [IO.FileInfo]::new($canonical)
        Assert-True ($before.Length -eq $after.Length -and $before.LastWriteTimeUtc.Ticks -eq $after.LastWriteTimeUtc.Ticks) "Metadata changed while reading: $Path"
        $reference = [ordered]@{ path = $canonical; sha256 = $hash; length = $after.Length; mtime_utc_ticks = $after.LastWriteTimeUtc.Ticks }
        if ($KeepOpen) { $locks.Add($stream) }
        return @{ reference = $reference; value = $value; stream = $(if ($KeepOpen) { $stream } else { $null }) }
    } finally {
        if (-not $KeepOpen) { $stream.Dispose() }
    }
}

function Assert-Reference($Actual, $Expected) {
    Assert-True ($Actual.path.Equals([string]$Expected.path, $ordinal) -and $Actual.sha256 -ceq $Expected.sha256 -and
        $Actual.length -eq $Expected.length -and $Actual.mtime_utc_ticks -eq $Expected.mtime_utc_ticks) "Metadata binding changed: $($Expected.path)"
}

function Get-DescriptorRoot([string]$Path) {
    if ($Path.StartsWith('\\?\')) { $Path = $Path.Substring(4) }
    return Get-OrdinaryAbsolutePath $Path
}

function Get-Bindings([string]$DescriptorPath, [switch]$KeepOpen) {
    $formal = Read-Metadata $DescriptorPath -KeepOpen:$KeepOpen
    $descriptor = $formal.value
    Assert-True ($descriptor.schema_version -eq 1) 'Unknown formal descriptor schema.'
    $installation = Get-DescriptorRoot $descriptor.installation_root
    $data = Get-DescriptorRoot $descriptor.data_root
    Assert-True ($installation.Equals([IO.Path]::GetDirectoryName($formal.reference.path), $ordinal) -and
        $data.Equals((Join-Path $installation 'data'), $ordinal)) 'Formal descriptor installation/data roots disagree.'
    $ids = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($id in $fixedProtectedIds) { $null = $ids.Add($id) }
    foreach ($key in @('base_build_id', 'active_build_id', 'previous_build_id')) {
        Assert-True ($descriptor.Contains($key)) "Missing formal descriptor field: $key"
        if ($null -eq $descriptor[$key] -and $key -eq 'previous_build_id') { continue }
        Assert-True ($descriptor[$key] -is [string] -and $descriptor[$key] -cmatch '^[0-9a-f]{64}$') "Invalid formal build ID: $key"
        $null = $ids.Add($descriptor[$key])
    }
    $current = Read-Metadata (Join-Path $validationRoot 't11\plan.json') -KeepOpen:$KeepOpen
    $candidate = Get-OrdinaryAbsolutePath $current.value.config.candidate_root
    $sourceReceipt = Get-OrdinaryAbsolutePath $current.value.config.source_fresh_receipt
    Assert-True ($current.value.schema_version -eq 1 -and $current.value.kind -ceq 'seven_stage_internal_update_cpu_plan' -and
        $candidate.Equals((Join-Path $buildRoot 'test11'), $ordinal) -and
        $current.value.source_build_id -ceq $fixedProtectedIds[3] -and
        $sourceReceipt.Equals((Join-Path $validationRoot 'base7\receipt.json'), $ordinal) -and
        $sourceReceipt.Equals([string]$current.value.source_fresh.path, $ordinal)) 'Current t11 plan/source binding changed.'
    $source = Read-Metadata $sourceReceipt -KeepOpen:$KeepOpen
    Assert-True ($source.reference.sha256 -ceq $current.value.source_fresh.sha256 -and
        $source.reference.length -eq $current.value.source_fresh.size_bytes) 'Current t11 source receipt seal changed.'
    return [ordered]@{
        formal_descriptor = $formal.reference
        formal_installation_root = $installation
        formal_data_root = $data
        current_plan = $current.reference
        current_candidate_root = $candidate
        current_source_receipt = $source.reference
        protected_build_ids = @($ids | Sort-Object)
    }
}

function Assert-ProgramPath([string]$Relative) {
    Assert-True (-not [string]::IsNullOrWhiteSpace($Relative) -and $Relative -notmatch '[\\:\x00-\x1f<>"|?*]' -and
        -not $Relative.StartsWith('/') -and -not $Relative.EndsWith('/')) "Unsafe manifest path: $Relative"
    foreach ($part in $Relative.Split('/')) {
        Assert-True ($part -ne '' -and $part -ne '.' -and $part -ne '..' -and $part.TrimEnd(' ', '.') -ceq $part -and
            $part -notmatch '^(?i:CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])(?:\.|$)') "Unsafe manifest path segment: $Relative"
    }
}

function Test-ProtectedProgramPath([string]$Relative) {
    $parts = $Relative.Split('/')
    if ($parts[0] -match '^(?i:data|resource-data|runtime_state|identity|\.validation|dist|cache|caches|logs|var|evidence|artifacts)$') { return $true }
    if ($parts.Count -eq 1 -and ($Relative -match '(?i)\.json$|^README(?:[.-]|$)|^SHA256SUMS\.txt$')) { return $true }
    return $parts[-1] -ieq 'release-source-inputs.json'
}

function Get-ManifestSummary($Manifest) {
    Assert-True ($Manifest.schema_version -eq 2 -and $Manifest.package_profile -cin @('test', 'internal') -and
        $Manifest.build_id -is [string] -and $Manifest.build_id -cmatch '^[0-9a-f]{64}$' -and
        $Manifest.program_files -is [array] -and $Manifest.program_files.Count -gt 0) 'Unsupported release manifest.'
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $summary = [ordered]@{ manifest_file_count = 0L; selected_file_count = 0L; declared_selected_bytes = 0L; protected_file_count = 0L; declared_protected_bytes = 0L }
    foreach ($row in $Manifest.program_files) {
        Assert-True ($row -is [Collections.IDictionary] -and $row.path -is [string] -and
            ($row.size_bytes -is [long] -or $row.size_bytes -is [int]) -and $row.size_bytes -ge 0 -and
            $row.sha256 -is [string] -and $row.sha256 -cmatch '^[0-9a-f]{64}$') 'Invalid program_files row.'
        Assert-ProgramPath $row.path
        Assert-True ($seen.Add($row.path)) "Duplicate manifest path: $($row.path)"
        $summary.manifest_file_count++
        if (Test-ProtectedProgramPath $row.path) {
            $summary.protected_file_count++
            $summary.declared_protected_bytes += $row.size_bytes
        } else {
            $summary.selected_file_count++
            $summary.declared_selected_bytes += $row.size_bytes
        }
    }
    return $summary
}

function Get-InstallerBinding($Metadata, $RootByPath) {
    $value = $Metadata.value
    Assert-True ($value.schema_version -eq 2 -and $value.kind -ceq 'fresh_or_managed_program_update_test_installer') 'Unknown installer metadata.'
    $source = Get-OrdinaryAbsolutePath $value.source_root
    Assert-True ($RootByPath.ContainsKey($source)) 'Installer source is protected or not an eligible retired root.'
    $owner = $RootByPath[$source]
    Assert-True ($value.build_id -ceq $owner.build_id -and $value.package_profile -ceq $owner.package_profile) 'Installer build/source identity mismatch.'
    $output = Get-OrdinaryAbsolutePath $value.output
    Assert-True ([IO.Path]::GetDirectoryName($output).Equals($buildRoot, $ordinal) -and
        $output.EndsWith('.exe', $ordinal) -and ($output + '.json').Equals($Metadata.reference.path, $ordinal)) 'Installer output/receipt sibling mismatch.'
    Assert-True (($value.length -is [long] -or $value.length -is [int]) -and $value.length -gt 0 -and
        $value.sha256 -cmatch '^[0-9a-f]{64}$') 'Invalid installer length/hash metadata.'
    $files = [Collections.Generic.List[object]]::new()
    $files.Add([ordered]@{ path = $output; length = [long]$value.length; role = 'installer' })
    if ($null -ne $value.cpu_data_companion) {
        $cpu = $value.cpu_data_companion
        Assert-True ($cpu.build_id -ceq $owner.build_id -and $cpu.file_suffix -ceq '.cpu-data.zip' -and
            ($cpu.length -is [long] -or $cpu.length -is [int]) -and $cpu.length -gt 0 -and
            $cpu.sha256 -cmatch '^[0-9a-f]{64}$') 'Invalid CPU companion binding.'
        $files.Add([ordered]@{ path = ($output + '.cpu-data.zip'); length = [long]$cpu.length; role = 'cpu_companion' })
    }
    return [ordered]@{ source_root = $source; build_id = $owner.build_id; metadata = $Metadata.reference; files = @($files.ToArray()) }
}

function Write-NewJson([string]$Path, $Value) {
    $parent = [IO.Path]::GetDirectoryName($Path)
    $null = Assert-OrdinaryAncestors $parent
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes(($Value | ConvertTo-Json -Depth 32) + "`n")
    $stream = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $stream.Write($bytes); $stream.Flush($true) } finally { $stream.Dispose() }
}

function Write-Checkpoint([string]$Path, $Value) {
    $null = Assert-OrdinaryAncestors $Path -AllowMissingLeaf
    $temporary = $Path + '.tmp-' + [Guid]::NewGuid().ToString('N')
    Write-NewJson $temporary $Value
    [IO.File]::Move($temporary, $Path, $true)
}

function Assert-ColdScope($RootRecords, $InstallerRecords, $ManifestLocks) {
    $probes = [Collections.Generic.List[string]]::new()
    $relatedNames = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($root in $RootRecords) {
        $manifest = Read-LockedJson $ManifestLocks[$root.root]
        foreach ($row in $manifest.program_files) {
            if ($row.path.EndsWith('.exe', $ordinal) -and -not (Test-ProtectedProgramPath $row.path)) {
                $path = [IO.Path]::Combine($root.root, $row.path.Replace('/', '\'))
                $probes.Add($path)
                $null = $relatedNames.Add([IO.Path]::GetFileNameWithoutExtension($path))
            }
        }
    }
    foreach ($installer in $InstallerRecords) {
        foreach ($file in $installer.files) {
            $probes.Add($file.path)
            if ($file.path.EndsWith('.exe', $ordinal)) {
                $null = $relatedNames.Add([IO.Path]::GetFileNameWithoutExtension($file.path))
            }
        }
    }
    foreach ($process in @(Get-Process -ErrorAction Stop)) {
        try { $image = [string]$process.Path } catch { $image = $null }
        if ([string]::IsNullOrWhiteSpace($image)) {
            $name = [string]$process.ProcessName
            Assert-True (-not [string]::IsNullOrWhiteSpace($name)) 'Cannot classify a process without a readable image path or name.'
            if ($name.EndsWith('.exe', $ordinal)) { $name = $name.Substring(0, $name.Length - 4) }
            Assert-True (-not $relatedNames.Contains($name)) "Related retirement process has an unreadable or empty image path: $name"
            continue
        }
        foreach ($root in $RootRecords) {
            Assert-True (-not (Test-Child $image $root.root)) "Running process in retirement scope: $image"
        }
        foreach ($installer in $InstallerRecords) {
            foreach ($file in $installer.files) {
                Assert-True (-not $image.Equals([string]$file.path, $ordinal)) "Running retirement installer: $image"
            }
        }
    }
    foreach ($path in $probes) {
        if (-not (Assert-OrdinaryAncestors $path -AllowMissingLeaf)) { continue }
        Assert-True (-not [IO.Directory]::Exists($path)) "Executable/installer is not a file: $path"
        $stream = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
        $stream.Dispose()
    }
}

function Read-LockedJson([IO.Stream]$Stream) {
    $Stream.Position = 0
    $reader = [IO.StreamReader]::new($Stream, [Text.UTF8Encoding]::new($false, $true), $true, 65536, $true)
    try { return ConvertFrom-Json -InputObject $reader.ReadToEnd() -AsHashtable -Depth 64 } finally { $reader.Dispose() }
}

function Remove-OwnedFile([string]$Path, [long]$Length, [long]$SealTicks, $Result) {
    $Result.last_attempted_path = $Path
    if (-not (Assert-OrdinaryAncestors $Path -AllowMissingLeaf)) { $Result.missing_files++; return }
    Assert-True (-not [IO.Directory]::Exists($Path)) "Manifest-owned file became a directory: $Path"
    $info = [IO.FileInfo]::new($Path)
    if ($info.LastWriteTimeUtc.Ticks -gt $SealTicks) {
        $Result.preserved_newer_files++
        if ($Result.preserved_newer_samples.Count -lt 20) { $Result.preserved_newer_samples.Add($Path) }
        return
    }
    Assert-True ($info.Length -eq $Length) "Manifest-owned file size changed; preserved: $Path"
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
    try {
        Assert-True ($stream.Length -eq $Length -and [IO.File]::GetLastWriteTimeUtc($Path).Ticks -eq $info.LastWriteTimeUtc.Ticks) "Manifest-owned file changed; preserved: $Path"
    } finally { $stream.Dispose() }
    [IO.File]::Delete($Path)
    Assert-True (-not [IO.File]::Exists($Path) -and -not [IO.Directory]::Exists($Path)) "Removal not confirmed: $Path"
    $Result.deleted_files++
    $Result.deleted_logical_bytes += $Length
}

function New-RootResult([string]$Root, [string]$Kind) {
    return [ordered]@{ root = $Root; kind = $Kind; status = 'running'; deleted_files = 0L; deleted_logical_bytes = 0L;
        missing_files = 0L; preserved_newer_files = 0L; protected_files = 0L;
        preserved_newer_samples = [Collections.Generic.List[string]]::new(); last_attempted_path = $null }
}

try {
    $null = Assert-OrdinaryAncestors $projectRoot
    $null = Assert-OrdinaryAncestors $buildRoot
    $null = Assert-OrdinaryAncestors $validationRoot
    $planAbsolute = if ([IO.Path]::IsPathRooted($PlanPath)) { Get-OrdinaryAbsolutePath $PlanPath } else { Get-OrdinaryAbsolutePath (Join-Path $projectRoot $PlanPath) }
    $evidenceRoot = [IO.Path]::GetDirectoryName($planAbsolute)
    Assert-True ([IO.Path]::GetDirectoryName($evidenceRoot).Equals($validationRoot, $ordinal) -and
        [IO.Path]::GetFileName($planAbsolute) -ceq 'plan.json') 'Plan must be .validation/<new-evidence-directory>/plan.json.'
    $scriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Mode -eq 'Plan') {
        Assert-True (-not [IO.Directory]::Exists($evidenceRoot) -and -not [IO.File]::Exists($evidenceRoot)) "Evidence directory must be unused: $evidenceRoot"
        $bindings = Get-Bindings (Get-OrdinaryAbsolutePath $FormalDescriptorPath)
        $roots = [Collections.Generic.List[object]]::new()
        $preserved = [Collections.Generic.List[object]]::new()
        $rootByPath = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($child in @(Get-ChildItem -LiteralPath $buildRoot -Directory -Force | Sort-Object Name)) {
            Assert-True (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) "Direct build child is a reparse point: $($child.FullName)"
            $manifestPath = Join-Path $child.FullName 'yichen-release-manifest.json'
            if (-not [IO.File]::Exists($manifestPath)) {
                $preserved.Add([ordered]@{ root = $child.FullName; reason = 'no direct release manifest; untouched' })
                continue
            }
            $root = Assert-DirectBuildRoot $child.FullName
            $metadata = Read-Metadata $manifestPath
            $summary = Get-ManifestSummary $metadata.value
            if ($metadata.value.build_id -cin $bindings.protected_build_ids -or $root.Equals($bindings.current_candidate_root, $ordinal)) {
                $preserved.Add([ordered]@{ root = $root; build_id = $metadata.value.build_id; reason = 'formal/current/source build; untouched' })
                continue
            }
            $record = [ordered]@{ root = $root; build_id = $metadata.value.build_id; package_profile = $metadata.value.package_profile;
                manifest = $metadata.reference; program = $summary }
            $roots.Add($record)
            $rootByPath.Add($root, $record)
        }
        $installers = [Collections.Generic.List[object]]::new()
        $preservedInstallers = [Collections.Generic.List[object]]::new()
        foreach ($file in @(Get-ChildItem -LiteralPath $buildRoot -File -Filter '*.exe.json' -Force | Sort-Object Name)) {
            try {
                $metadata = Read-Metadata $file.FullName
                $installers.Add((Get-InstallerBinding $metadata $rootByPath))
            } catch {
                $preservedInstallers.Add([ordered]@{ metadata = $file.FullName; reason = $_.Exception.Message })
            }
        }
        Assert-True (@($preserved | Where-Object { $_.Contains('build_id') -and $_.build_id -ceq $fixedProtectedIds[2] }).Count -ge 1) 'Current test11 build ID is not present/protected.'
        Assert-True (@($preserved | Where-Object { $_.Contains('build_id') -and $_.build_id -ceq $fixedProtectedIds[3] }).Count -ge 1) 'Current A08 source build ID is not present/protected.'
        $plan = [ordered]@{ schema_version = 1; kind = 'manifest_owned_build_retirement_plan'; policy = $policy;
            created_at_utc = [DateTime]::UtcNow.ToString('o'); project_root = $projectRoot; build_root = $buildRoot; script_sha256 = $scriptHash;
            bindings = $bindings; roots = @($roots.ToArray()); preserved_roots = @($preserved.ToArray());
            installers = @($installers.ToArray()); preserved_installer_metadata = @($preservedInstallers.ToArray());
            ownership = 'Original manifest paths and file metadata only; no payload-content hash or recursive deletion.';
            unknown_files = 'All unmanifested files and all directories remain untouched; no unknown-file inventory.';
            bytes_semantics = 'Manifest/receipt-declared logical bytes, not measured or promised free disk space.' }
        $null = [IO.Directory]::CreateDirectory($evidenceRoot)
        Write-NewJson $planAbsolute $plan
        [ordered]@{ mode = 'Plan'; plan_path = $planAbsolute; plan_sha256 = (Get-FileHash -LiteralPath $planAbsolute -Algorithm SHA256).Hash.ToLowerInvariant();
            retirement_root_count = $roots.Count; installer_receipt_count = $installers.Count;
            declared_program_files = ($roots | Measure-Object -Property { $_.program.selected_file_count } -Sum).Sum;
            declared_program_logical_bytes = ($roots | Measure-Object -Property { $_.program.declared_selected_bytes } -Sum).Sum } | ConvertTo-Json -Depth 4
        return
    }

    Assert-True ($ExpectedPlanSha256 -cmatch '^[0-9a-f]{64}$') 'Apply requires the exact reviewed -ExpectedPlanSha256.'
    $planMetadata = Read-Metadata $planAbsolute -KeepOpen
    Assert-True ($planMetadata.reference.sha256 -ceq $ExpectedPlanSha256) 'Reviewed plan SHA256 mismatch.'
    $plan = $planMetadata.value
    Assert-True ($plan.schema_version -eq 1 -and $plan.kind -ceq 'manifest_owned_build_retirement_plan' -and
        $plan.policy -ceq $policy -and $plan.script_sha256 -ceq $scriptHash -and
        $plan.project_root.Equals($projectRoot, $ordinal) -and $plan.build_root.Equals($buildRoot, $ordinal)) 'Plan policy/script/workspace binding mismatch.'
    $claimPath = Join-Path $evidenceRoot 'apply-claim.json'
    $resultPath = Join-Path $evidenceRoot 'apply-result.json'
    Assert-True (-not [IO.File]::Exists($resultPath)) 'Apply result already exists; no automatic resume.'
    Write-NewJson $claimPath ([ordered]@{ schema_version = 1; kind = 'one_build_retirement_attempt_not_result';
        plan_sha256 = $ExpectedPlanSha256; created_at_utc = [DateTime]::UtcNow.ToString('o'); process_id = $PID })
    $state = [ordered]@{ schema_version = 1; kind = 'manifest_owned_build_retirement_result'; plan_sha256 = $ExpectedPlanSha256;
        status = 'preflight'; started_at_utc = [DateTime]::UtcNow.ToString('o'); roots = [Collections.Generic.List[object]]::new();
        counts_are_complete = $false; unknown_files_untouched = $true; no_automatic_resume = $true; failure = $null }
    try {
        Write-Checkpoint $resultPath $state
        $bindings = Get-Bindings $plan.bindings.formal_descriptor.path -KeepOpen
        Assert-Reference $bindings.formal_descriptor $plan.bindings.formal_descriptor
        Assert-Reference $bindings.current_plan $plan.bindings.current_plan
        Assert-Reference $bindings.current_source_receipt $plan.bindings.current_source_receipt
        Assert-True (($bindings.protected_build_ids -join ',') -ceq ($plan.bindings.protected_build_ids -join ',')) 'Protected build IDs changed.'
        $rootByPath = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::OrdinalIgnoreCase)
        $manifestLocks = [Collections.Generic.Dictionary[string, IO.Stream]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($root in $plan.roots) {
            $canonical = Assert-DirectBuildRoot $root.root
            Assert-True (-not $rootByPath.ContainsKey($canonical) -and $root.build_id -cnotin $bindings.protected_build_ids -and
                -not $canonical.Equals($bindings.current_candidate_root, $ordinal)) "Protected/duplicate retirement root: $canonical"
            Assert-True ($root.manifest.path.Equals((Join-Path $canonical 'yichen-release-manifest.json'), $ordinal)) 'Manifest/root binding mismatch.'
            $metadata = Read-Metadata $root.manifest.path -KeepOpen
            Assert-Reference $metadata.reference $root.manifest
            $summary = Get-ManifestSummary $metadata.value
            Assert-True ($metadata.value.build_id -ceq $root.build_id -and $metadata.value.package_profile -ceq $root.package_profile -and
                ($summary | ConvertTo-Json -Compress) -ceq ($root.program | ConvertTo-Json -Compress)) "Manifest identity/counts changed: $canonical"
            $rootByPath.Add($canonical, $root)
            $manifestLocks.Add($canonical, $metadata.stream)
        }
        foreach ($installer in $plan.installers) {
            $metadata = Read-Metadata $installer.metadata.path -KeepOpen
            Assert-Reference $metadata.reference $installer.metadata
            $current = Get-InstallerBinding $metadata $rootByPath
            Assert-True (($current | ConvertTo-Json -Depth 8 -Compress) -ceq ($installer | ConvertTo-Json -Depth 8 -Compress)) 'Installer association changed.'
        }
        Assert-ColdScope $plan.roots $plan.installers $manifestLocks
        $state.status = 'running'
        foreach ($root in $plan.roots) {
            $result = New-RootResult $root.root 'program'
            $state.roots.Add($result)
            Write-Checkpoint $resultPath $state
            $manifest = Read-LockedJson $manifestLocks[$root.root]
            foreach ($row in $manifest.program_files) {
                if (Test-ProtectedProgramPath $row.path) { $result.protected_files++; continue }
                $path = [IO.Path]::Combine($root.root, $row.path.Replace('/', '\'))
                Assert-True (Test-Child $path $root.root) "Manifest path escaped its owner: $path"
                Remove-OwnedFile $path $row.size_bytes $root.manifest.mtime_utc_ticks $result
            }
            $result.status = 'completed'
            Write-Checkpoint $resultPath $state
        }
        foreach ($installer in $plan.installers) {
            $result = New-RootResult $installer.metadata.path 'associated_installer'
            $state.roots.Add($result)
            Write-Checkpoint $resultPath $state
            foreach ($file in $installer.files) { Remove-OwnedFile $file.path $file.length $installer.metadata.mtime_utc_ticks $result }
            $result.status = 'completed'
            Write-Checkpoint $resultPath $state
        }
        $state.status = 'completed'
        $state.counts_are_complete = $true
        $state.completed_at_utc = [DateTime]::UtcNow.ToString('o')
        Write-Checkpoint $resultPath $state
        $state | ConvertTo-Json -Depth 12
    } catch {
        $state.status = 'failed_stopped_no_resume'
        $state.failure = $_.Exception.Message
        $state.counts_are_complete = $true
        if ($state.roots.Count -gt 0 -and $state.roots[-1].status -eq 'running') { $state.roots[-1].status = 'failed_stopped' }
        Write-Checkpoint $resultPath $state
        throw
    }
} finally {
    foreach ($lock in $locks) { $lock.Dispose() }
}
