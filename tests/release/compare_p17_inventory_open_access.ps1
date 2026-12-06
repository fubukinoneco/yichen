#requires -Version 7.0
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[a-f0-9]{32}$')]
    [string]$ProfileRunId
)

$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$validation = Join-Path $repo '.validation'
$source = Join-Path $validation "p17-prof-$ProfileRunId/payload"
$manifest = Join-Path $source 'yichen-release-manifest.json'

function Assert-PlainPath([string]$Path) {
    for ($item = Get-Item -LiteralPath $Path; $item; $item = Get-Item -LiteralPath $parent) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Reparse point not admitted: $($item.FullName)"
        }
        $parent = [IO.Path]::GetDirectoryName($item.FullName)
        if (-not $parent) { break }
    }
}

Assert-PlainPath $manifest
if ((Get-Item -LiteralPath $manifest).Length -gt 32MB) { throw 'Unexpected manifest size.' }
$manifestBytes = [IO.File]::ReadAllBytes($manifest)
if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($manifestBytes)) -ine
    '041af031c4d3592ae7ce6cdf58b33792d07275fc4d9a8164ce35e0d8830125cf') {
    throw 'Expected the exact previously verified p17 program manifest.'
}
$release = [Text.Encoding]::UTF8.GetString($manifestBytes) | ConvertFrom-Json
$groups = @(
    @{ name = 'postgres-pe'; count = 32; pattern = '^runtime/postgresql/.+\.(exe|dll)$' },
    @{ name = 'ocr-pe'; count = 32; pattern = '^runtime/ocr-runtime/.+\.(exe|dll|pyd)$' },
    @{ name = 'ocr-py'; count = 96; pattern = '^runtime/ocr-runtime/.+\.py$' },
    @{ name = 'postgres-text'; count = 32; pattern = '^runtime/postgresql/.+\.(sql|txt|sample)$' }
)
$sample = @(foreach ($group in $groups) {
    $pool = @($release.program_files | Where-Object {
        $_.size_bytes -gt 0 -and $_.size_bytes -le 256KB -and $_.path -match $group.pattern
    })
    if ($pool.Count -lt $group.count) { throw "Unexpected sample pool: $($group.name)" }
    for ($i = 0; $i -lt $group.count; $i++) {
        $file = $pool[[int][Math]::Floor($i * $pool.Count / $group.count)]
        [pscustomobject]@{ path = $file.path; size_bytes = $file.size_bytes; sha256 = $file.sha256; group = $group.name }
    }
})
if ($sample.Count -ne 192 -or ($sample | Measure-Object size_bytes -Sum).Sum -ne 6916046) {
    throw 'Unexpected sample footprint.'
}

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class P17OpenAccessProbe
{
    [StructLayout(LayoutKind.Sequential)]
    private struct FileInformation
    {
        public uint Attributes, BirthLow, BirthHigh, AccessLow, AccessHigh, WriteLow, WriteHigh,
            Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
    }

    [DllImport("kernel32.dll", ExactSpelling = true, CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(string path, uint access, uint share,
        IntPtr security, uint disposition, uint flags, IntPtr template);

    [DllImport("kernel32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool GetFileInformationByHandle(SafeFileHandle file, out FileInformation info);

    public sealed class Result
    {
        public double OpenUs { get; set; }
        public double InformationUs { get; set; }
        public double CloseUs { get; set; }
        public ulong Size { get; set; }
        public ulong Birth { get; set; }
        public ulong LastWrite { get; set; }
        public ulong LastAccess { get; set; }
        public uint Attributes { get; set; }
        public string Identity { get; set; }
    }

    public static Result Measure(string path, bool attributesOnly)
    {
        const uint shareAll = 7, openExisting = 3, noFollow = 0x00200000;
        const uint genericRead = 0x80000000, readAttributes = 0x80;
        const uint directoryDeviceOrReparse = 0x450;
        long started = Stopwatch.GetTimestamp(), opened, observed;
        FileInformation info;
        using (var file = CreateFileW(path, attributesOnly ? readAttributes : genericRead,
            shareAll, IntPtr.Zero, openExisting, noFollow, IntPtr.Zero))
        {
            if (file.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error(), path);
            opened = Stopwatch.GetTimestamp();
            if (!GetFileInformationByHandle(file, out info))
                throw new Win32Exception(Marshal.GetLastWin32Error(), path);
            observed = Stopwatch.GetTimestamp();
        }
        long closed = Stopwatch.GetTimestamp();
        if (info.Links != 1 || (info.Attributes & directoryDeviceOrReparse) != 0)
            throw new InvalidOperationException("Expected one ordinary non-reparse link: " + path);
        double usPerTick = 1000000.0 / Stopwatch.Frequency;
        return new Result {
            OpenUs = (opened - started) * usPerTick,
            InformationUs = (observed - opened) * usPerTick,
            CloseUs = (closed - observed) * usPerTick,
            Size = ((ulong)info.SizeHigh << 32) | info.SizeLow,
            Birth = ((ulong)info.BirthHigh << 32) | info.BirthLow,
            LastWrite = ((ulong)info.WriteHigh << 32) | info.WriteLow,
            LastAccess = ((ulong)info.AccessHigh << 32) | info.AccessLow,
            Attributes = info.Attributes,
            Identity = $"{info.Volume:x8}:{info.IndexHigh:x8}{info.IndexLow:x8}"
        };
    }
}
'@

$root = (New-Item -ItemType Directory -Path (Join-Path $validation "p17-probe-$([Guid]::NewGuid().ToString('N'))")).FullName
$sampleRoot = (New-Item -ItemType Directory -Path (Join-Path $root 'sample')).FullName
$expected = @{}
foreach ($member in $sample) {
    $original = Join-Path $source $member.path
    Assert-PlainPath $original
    if ((Get-Item -LiteralPath $original).Length -ne $member.size_bytes) {
        throw "Sample length changed: $($member.path)"
    }
    $staged = Join-Path $sampleRoot $member.path
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($staged))
    [IO.File]::Copy($original, $staged, $false)
    if ((Get-FileHash -LiteralPath $staged).Hash -ine $member.sha256) {
        throw "Sample seal changed: $($member.path)"
    }
    $expected[$member.path] = [P17OpenAccessProbe]::Measure(('\\?\' + $staged), $true)
}

function Copy-Dat([string]$Target) {
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $env:SystemRoot 'System32/robocopy.exe'))
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    foreach ($arg in @($sampleRoot, $Target, '/E', '/COPY:DAT', '/DCOPY:DAT', '/MT:4',
            '/R:0', '/W:0', '/XJ', '/NFL', '/NDL', '/NJH', '/NJS', '/NP')) {
        $start.ArgumentList.Add($arg)
    }
    $process = [Diagnostics.Process]::Start($start)
    try {
        if (-not $process.WaitForExit(30000)) {
            if (-not $process.HasExited) { $process.Kill() }
            $null = $process.WaitForExit(5000)
            throw "Owned small DAT copy timed out: $Target"
        }
        if ($process.ExitCode -notin (0..7)) { throw "Robocopy exit $($process.ExitCode): $Target" }
    } finally {
        $process.Dispose()
    }
}

$identities = [Collections.Generic.HashSet[string]]::new()
foreach ($member in $sample) { $null = $identities.Add($expected[$member.path].Identity) }
$arms = @('generic-read', 'read-attributes', 'read-attributes', 'generic-read')
$trials = @(for ($arm = 0; $arm -lt $arms.Count; $arm++) {
    $target = (New-Item -ItemType Directory -Path (Join-Path $root "target-$arm")).FullName
    Copy-Dat $target
    $attrsOnly = $arms[$arm] -eq 'read-attributes'
    $measurements = @(foreach ($member in $sample) {
        $observed = [P17OpenAccessProbe]::Measure(('\\?\' + (Join-Path $target $member.path)), $attrsOnly)
        $original = $expected[$member.path]
        if ($observed.Size -ne $member.size_bytes -or $observed.Birth -ne $original.Birth -or
            $observed.LastWrite -ne $original.LastWrite -or $observed.Attributes -ne $original.Attributes -or
            -not $identities.Add($observed.Identity)) {
            throw "Unexpected DAT metadata or aliased file identity: $($member.path)"
        }
        [pscustomobject]@{ path = $member.path; group = $member.group; result = $observed }
    })
    [pscustomobject]@{ arm = $arm; mode = $arms[$arm]; target = $target; measurements = $measurements }
})

# Verify real bytes only after all first opens are timed.
foreach ($trial in $trials) {
    foreach ($member in $sample) {
        if ((Get-FileHash -LiteralPath (Join-Path $trial.target $member.path)).Hash -ine $member.sha256) {
            throw "DAT sample readback changed: $($member.path)"
        }
    }
}
$report = @{ source = $source; files = $sample.Count; bytes = 6916046; trials = $trials; hashes_verified = $true }
$output = [IO.File]::Open((Join-Path $root 'access-probe.json'), [IO.FileMode]::CreateNew)
try {
    $data = [Text.Encoding]::UTF8.GetBytes(($report | ConvertTo-Json -Depth 8 -Compress))
    $output.Write($data, 0, $data.Length)
} finally { $output.Dispose() }
Write-Output "p17 access probe evidence: $root"
