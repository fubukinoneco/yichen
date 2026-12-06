#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('runtime', 'assets')][string]$Kind,
    [Parameter(Mandatory)][string]$SourceRoot,
    [string]$ResourceRoot,
    [switch]$VerifyOnly,
    [switch]$ManifestOnly,
    [switch]$LocalOnly,
    [switch]$ProgramOnly,
    [string]$ReleaseVersion
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($ManifestOnly -and ($VerifyOnly -or -not [string]::IsNullOrWhiteSpace($ResourceRoot))) {
    throw 'ManifestOnly is a read-only contract preflight, not payload verification or staging.'
}
if ($ProgramOnly -and $Kind -ne 'runtime') { throw 'ProgramOnly is only valid for native SoVITS runtime staging.' }
$deadline = [Diagnostics.Stopwatch]::StartNew()
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
. (Join-Path $PSScriptRoot 'windows-release-policy.ps1')
$commit = '6916eb2e9c227aeb28468ce6fa86ad5b17ead532'
$runnerHash = '8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14'
if ($Kind -eq 'runtime') {
    . (Join-Path $projectRoot 'tools/powershell/native-cpu-dependency-policy.ps1')
}

function Assert-StageBudget {
    if ($deadline.Elapsed.TotalSeconds -ge 1500) { throw 'Native stage exceeded its finite 25-minute deadline.' }
}

function Get-OptionalPathAttributes([string]$Path) {
    Assert-StageBudget
    $attributes = $null
    try {
        $attributes = [IO.File]::GetAttributes($Path)
    } catch {
        $cause = $_.Exception
        while ($cause -is [System.Management.Automation.MethodInvocationException] -and $null -ne $cause.InnerException) {
            $cause = $cause.InnerException
        }
        if ($cause -isnot [IO.FileNotFoundException] -and $cause -isnot [IO.DirectoryNotFoundException]) { throw }
    }
    Assert-StageBudget
    return $attributes
}

function Assert-PlainPath([string]$Path, [bool]$MustExist = $true) {
    Assert-StageBudget
    if (-not [IO.Path]::IsPathFullyQualified($Path)) { throw 'Paths must be absolute.' }
    $cursor = $Path
    while (-not [string]::IsNullOrEmpty($cursor)) {
        $attributes = Get-OptionalPathAttributes $cursor
        if ($null -ne $attributes) {
            if (($attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'Links/reparse points are not permitted.' }
        }
        $parent = [IO.Directory]::GetParent($cursor)
        $cursor = if ($null -eq $parent) { $null } else { $parent.FullName }
    }
    if ($MustExist -and $null -eq (Get-OptionalPathAttributes $Path)) { throw 'Required plain path is missing.' }
}

function Read-BoundedJson([string]$Path) {
    Assert-PlainPath $Path
    if ([IO.FileInfo]::new($Path).Length -gt 32MB) { throw 'JSON input exceeds its finite bound.' }
    $document = [IO.File]::ReadAllText($Path) | ConvertFrom-Json
    Assert-StageBudget
    return $document
}

function Assert-Relative([string]$Relative) {
    if ([string]::IsNullOrWhiteSpace($Relative) -or $Relative -match '(^/|\\|:|(^|/)\.\.?(/|$)|//|/$)') {
        throw 'Manifest relative path is invalid.'
    }
}

function Stream-OwnedFile([string]$Source, [string]$Target, [string]$Expected, [long]$Length) {
    Assert-PlainPath $Source
    $before = [IO.FileInfo]::new($Source)
    if ($before.Length -ne $Length) { throw 'Source size changed after manifest inspection.' }
    $beforeWriteTime = $before.LastWriteTimeUtc
    if ($Target) {
        Assert-PlainPath $Target $false
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Target))
    }
    $incoming = $null
    $outgoing = $null
    $digest = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
    $bytes = 0L
    try {
        Assert-StageBudget
        $incoming = [IO.File]::Open($Source, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        if ($Target) { $outgoing = [IO.File]::Open($Target, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None) }
        $buffer = [byte[]]::new(2MB)
        while ($true) {
            Assert-StageBudget
            $read = $incoming.Read($buffer, 0, $buffer.Length)
            Assert-StageBudget
            if ($read -eq 0) { break }
            $digest.AppendData($buffer, 0, $read)
            if ($null -ne $outgoing) { $outgoing.Write($buffer, 0, $read) }
            $bytes += $read
        }
        $observed = [BitConverter]::ToString($digest.GetHashAndReset()).Replace('-', '').ToLowerInvariant()
        if ($bytes -ne $Length -or $observed -ne $Expected) { throw "Manifest file digest mismatch: $Source" }
    } finally {
        if ($null -ne $incoming) { $incoming.Dispose() }
        if ($null -ne $outgoing) { $outgoing.Dispose() }
        $digest.Dispose()
    }
    $after = [IO.FileInfo]::new($Source)
    if ($after.Length -ne $before.Length -or $after.LastWriteTimeUtc -ne $beforeWriteTime) { throw 'Source identity changed during stage.' }
    Assert-StageBudget
}

$source = [IO.Path]::GetFullPath($SourceRoot)
Assert-PlainPath $source
if (((Get-OptionalPathAttributes $source) -band [IO.FileAttributes]::Directory) -eq 0) { throw 'Native source root must be a directory.' }
$manifestName = if ($Kind -eq 'runtime') { 'sovits-runtime-manifest.json' } else { 'sovits-native-assets-manifest.json' }
$manifestPath = Join-Path $source $manifestName
$sourceManifestBytes = $null
$manifest = if ($ProgramOnly) {
    Assert-ApprovedNativeCpuManifest -ManifestPath $manifestPath -ManifestBytes ([ref]$sourceManifestBytes)
} else {
    Read-BoundedJson $manifestPath
}
if ($manifest.schema_version -ne 2 -or $manifest.kind -ne $Kind -or $manifest.backend -ne 'minimal_native' -or
    $manifest.runtime_id -ne 'gpt-sovits-minimal' -or $manifest.platform -ne 'windows-x86_64' -or
    $manifest.profile -ne 'torch-2.10.0-cpu-native' -or $manifest.upstream_commit -ne $commit -or $manifest.runner_sha256 -ne $runnerHash) {
    throw 'Unsupported native SoVITS manifest.'
}
# The pinned source declaration covers a legacy full runtime. The bundled
# projection includes only the program paths and original notices below.
$bundledProgram = $ProgramOnly -and (Test-BundledWindowsRelease $ReleaseVersion)
if (-not $bundledProgram -and -not $LocalOnly -and ($manifest.redistribution_review.status -ne 'approved' -or
    @($manifest.redistribution_review.evidence).Count -lt 1 -or
    @($manifest.redistribution_review.evidence | Where-Object { [string]::IsNullOrWhiteSpace([string]$_) }).Count -gt 0)) {
    throw 'Redistribution review is incomplete; local test use is not public-release permission.'
}
$paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
$records = @{}
$total = 0L
$stagedFiles = @(if ($ProgramOnly) {
    $manifest.files | Where-Object { Test-NativeSovitsProgramPath ([string]$_.path) }
} else { $manifest.files })
foreach ($record in $stagedFiles) {
    Assert-StageBudget
    $relative = [string]$record.path
    Assert-Relative $relative
    if (-not $paths.Add($relative) -or $relative -eq $manifestName -or
        [string]$record.sha256 -notmatch '^[0-9a-f]{64}$' -or [long]$record.length -lt 0) { throw 'Manifest contains invalid or duplicate metadata.' }
    if ($Kind -eq 'runtime') {
        if ($relative -ne 'runtime.json' -and $relative -notmatch '^(python-runtime|minimal|nltk_data|licenses)/') { throw "Runtime manifest path is outside native runtime layout: $relative" }
        # These pinned dependency source modules are not user reference audio or data.
        $approvedReferenceSource = (
            ($relative -ceq 'python-runtime/Lib/site-packages/fsspec/implementations/reference.py' -and
                [string]$record.sha256 -ceq 'd29eae2633d4d383c47a4b94909588fb214a2154d023c90b59ef7c85e9afc446') -or
            ($relative -ceq 'python-runtime/Lib/site-packages/torch/utils/_sympy/reference.py' -and
                [string]$record.sha256 -ceq '3658c05d73c8bc5cf3708db11b09789e0b138923304be8658945a0bd598f88c3')
        )
        if ($relative -match '(?i)(^|/)(voice\.json|reference\.[^/]+|pyvenv\.cfg|_virtualenv\.py|run_onnx_inference\.py)$|\.(ckpt|pth)$' -and -not $approvedReferenceSource) {
            throw "Runtime contains a redirector, old runner, voice or model weight: $relative"
        }
    } elseif ($relative -notmatch '^(common|official-base|licenses)/') { throw 'Asset manifest path is outside native asset layout.' }
    if ($Kind -eq 'runtime') { Assert-NativeCpuRuntimePersistencePath -RelativePath $relative }
    if (-not $ManifestOnly) {
        $file = Join-Path $source $relative
        Assert-PlainPath $file
        $attributes = Get-OptionalPathAttributes $file
        if ($null -eq $attributes -or ($attributes -band [IO.FileAttributes]::Directory) -ne 0 -or
            [IO.FileInfo]::new($file).Length -ne [long]$record.length) { throw "Manifest file metadata mismatch: $relative" }
    }
    $total += [long]$record.length
    $records[$relative] = $record
}
if ($paths.Count -gt 100000 -or (-not $ProgramOnly -and $total -ne [long]$manifest.bytes)) { throw 'Native manifest count/byte accounting is inconsistent.' }
$observedCount = 0
$pending = [Collections.Generic.Stack[string]]::new()
if (-not $ManifestOnly) { $pending.Push($source) }
$enumerationOptions = [IO.EnumerationOptions]::new()
$enumerationOptions.AttributesToSkip = 0
$enumerationOptions.IgnoreInaccessible = $false
$enumerationOptions.RecurseSubdirectories = $false
while ($pending.Count -gt 0) {
    Assert-StageBudget
    $directory = $pending.Pop()
    Assert-PlainPath $directory
    foreach ($entry in [IO.Directory]::EnumerateFileSystemEntries($directory, '*', $enumerationOptions)) {
        Assert-StageBudget
        $attributes = Get-OptionalPathAttributes $entry
        if ($null -eq $attributes) { throw "Native source entry disappeared during inspection: $entry" }
        if (($attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "Native source tree contains a link: $entry" }
        if (($attributes -band [IO.FileAttributes]::Directory) -ne 0) {
            if ($ProgramOnly -and $entry -ceq (Join-Path $source 'python-runtime')) { continue }
            $pending.Push($entry)
        }
        else {
            $relative = [IO.Path]::GetRelativePath($source, $entry).Replace('\', '/')
            if ($relative -ne $manifestName -and -not $paths.Contains($relative)) { throw "Native source contains an unlisted file: $relative" }
            $observedCount++
            if ($observedCount -gt 100001) { throw 'Native source file count exceeds its bound.' }
        }
    }
}
if (-not $ManifestOnly) {
    if ($observedCount -ne $paths.Count + 1) { throw 'Manifest must cover exactly every native source file.' }
    Write-Output "Native SoVITS $Kind metadata/tree checked: $($paths.Count) files; $([int]$deadline.Elapsed.TotalSeconds)s. Payload hashing follows."
}
if ($Kind -eq 'runtime') {
    $required = @('runtime.json', 'python-runtime/python.exe', 'python-runtime/python310.dll', 'python-runtime/LICENSE.txt',
        'minimal/run_inference.py', 'minimal/LICENSE', 'minimal/GPT_SoVITS/AR/models/t2s_lightning_module.py',
        'python-runtime/Lib/site-packages/torch-2.10.0+cpu.dist-info/METADATA',
        'python-runtime/Lib/site-packages/torchaudio-2.10.0+cpu.dist-info/METADATA',
        'python-runtime/Lib/site-packages/numpy-1.26.4.dist-info/METADATA',
        'python-runtime/Lib/site-packages/sympy-1.13.3.dist-info/METADATA')
    if ($ProgramOnly) {
        $required = @($required | Where-Object { Test-NativeSovitsProgramPath $_ }) + @(
            'licenses/NOTICE.txt', 'nltk_data/corpora/cmudict.zip',
            'nltk_data/taggers/averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng.classes.json',
            'nltk_data/taggers/averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng.tagdict.json',
            'nltk_data/taggers/averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng.weights.json')
    }
    if ([string]$records['minimal/run_inference.py'].sha256 -ne $runnerHash) { throw 'Frozen native runner identity changed.' }
    if (@($paths | Where-Object { $_ -match '(?i)(/torch-2\.5\.1|/torchaudio-2\.5\.1|/sympy-1\.13\.1|/onnxruntime_gpu-|/minimal/pretrained_models/|/minimal/GPT_SoVITS/text/G2PWModel/)' }).Count -gt 0) {
        throw 'Native runtime contains a legacy binary or shared asset.'
    }
    $runtime = Read-BoundedJson (Join-Path $source 'runtime.json')
    if ($runtime.schema_version -ne 2 -or $runtime.backend -ne 'minimal_native' -or $runtime.profile -ne 'torch-2.10.0-cpu-native' -or
        $runtime.python_version -ne '3.10.16' -or $runtime.torch_version -ne '2.10.0+cpu' -or $runtime.torchaudio_version -ne '2.10.0+cpu' -or
        $runtime.source_commit -ne $commit -or $runtime.runner_sha256 -ne $runnerHash) { throw 'Native runtime declaration differs from the frozen contract.' }
} else {
    $required = @('common/hubert/config.json', 'common/hubert/preprocessor_config.json', 'common/hubert/pytorch_model.bin',
        'common/bert/config.json', 'common/bert/tokenizer.json', 'common/bert/pytorch_model.bin',
        'common/sv/pretrained_eres2netv2w24s4ep4.ckpt', 'common/g2pw/g2pW.onnx', 'common/g2pw/config.py',
        'common/g2pw/bopomofo_to_pinyin_wo_tune_dict.json', 'common/g2pw/char_bopomofo_dict.json',
        'common/g2pw/MONOPHONIC_CHARS.txt', 'common/g2pw/POLYPHONIC_CHARS.txt', 'common/language/lid.176.bin',
        'official-base/GPT.ckpt', 'official-base/SoVITS.pth', 'official-base/voice.json')
    foreach ($relative in $paths) {
        if ($relative -notlike 'licenses/*' -and $relative -notin $required) { throw 'Native asset source contains an unapproved model/reference/private voice file.' }
    }
    if ([long]$records['official-base/GPT.ckpt'].length -ne 155315150 -or [long]$records['official-base/SoVITS.pth'].length -ne 200125741) { throw 'Official native base weight size changed.' }
    $voice = Read-BoundedJson (Join-Path $source 'official-base/voice.json')
    if ($voice.schema_version -ne 2 -or $voice.backend -ne 'minimal_native' -or $voice.voice_id -ne 'official-base' -or
        $voice.model_version -ne 'v2ProPlus' -or $voice.weights.gpt -ne 'GPT.ckpt' -or $voice.weights.sovits -ne 'SoVITS.pth' -or
        $null -ne $voice.PSObject.Properties['reference']) { throw 'Official native voice declaration is not the approved reference-free base.' }
}
foreach ($relative in $required) { if (-not $paths.Contains($relative)) { throw "Native source is missing required file: $relative" } }

if ($ManifestOnly) {
    Write-Output "Native SoVITS $Kind manifest contract checked: $($paths.Count) declared files. Payload bytes and complete source tree are NOT verified."
    return
}

$target = $null
if (-not $VerifyOnly) {
    if ([string]::IsNullOrWhiteSpace($ResourceRoot)) { throw 'ResourceRoot is required for staging.' }
    if (($ResourceRoot -split '[\\/]') -contains '..') { throw 'Resource destination must not contain traversal.' }
    $resource = [IO.Path]::GetFullPath($ResourceRoot)
    $allowed = @('build', 'dist', '.validation') | Where-Object {
        $prefix = [IO.Path]::GetFullPath((Join-Path $projectRoot $_)) + [IO.Path]::DirectorySeparatorChar
        $resource.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
    }
    if (-not $allowed) { throw 'Native stage destination must stay inside an owned build/dist/validation projection.' }
    Assert-PlainPath $resource $false
    $target = Join-Path $resource $(if ($Kind -eq 'runtime') { 'runtime/gpt-sovits-minimal' } else { 'core/llm_core/local_deploy/models/sovits-native' })
    Assert-PlainPath $target $false
    if ($null -ne (Get-OptionalPathAttributes $target)) { throw 'Native target already exists; refusing merge or overwrite.' }
    $reserve = [Math]::Max(512MB, [Math]::Ceiling($total / 5.0))
    if ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($resource)).AvailableFreeSpace -lt ($total + $reserve)) { throw 'Insufficient space for the exact native manifest plus reserve.' }
    [void][IO.Directory]::CreateDirectory($target)
}
$processedCount = 0
foreach ($record in $stagedFiles) {
    Assert-StageBudget
    $destination = if ($null -eq $target) { $null } else { Join-Path $target ([string]$record.path) }
    Stream-OwnedFile (Join-Path $source ([string]$record.path)) $destination ([string]$record.sha256) ([long]$record.length)
    $processedCount++
    if ($processedCount % 4096 -eq 0) {
        Write-Output "Native SoVITS $Kind payload processed: $processedCount/$($paths.Count); $([int]$deadline.Elapsed.TotalSeconds)s."
    }
}
if ($null -ne $target) {
    Assert-StageBudget
    if ($ProgramOnly) {
        # Retain the original declaration as provenance, not as the deployed inventory.
        $sourceReceipt = Join-Path $target 'sovits-source.json'
        Assert-PlainPath $sourceReceipt $false
        $stream = [IO.File]::Open($sourceReceipt, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try { $stream.Write($sourceManifestBytes, 0, $sourceManifestBytes.Length) }
        finally { $stream.Dispose() }
    } else {
        [IO.File]::Copy($manifestPath, (Join-Path $target $manifestName), $false)
    }
}
Assert-StageBudget
$scope = if ($LocalOnly) { 'LOCAL ONLY; no public redistribution approval' }
    elseif ($bundledProgram) { 'exact bundled program projection with original notices' }
    else { 'reviewed redistribution source' }
if ($ProgramOnly) { $scope += '; program resources only, no Python environment' }
Write-Output "Native SoVITS $Kind $(if ($VerifyOnly) { 'verified' } else { 'staged' }): $scope. No model loading or inference."
