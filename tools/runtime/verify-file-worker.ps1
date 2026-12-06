#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ProgramRoot,
    [ValidateSet("debug", "release")][string]$Profile = "release",
    [ValidateSet("x86_64")][string]$Architecture = "x86_64",
    [string]$PackageVersion,
    [switch]$WriteManifest
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
if ([string]::IsNullOrWhiteSpace($PackageVersion)) {
    $PackageVersion = (Get-Content -LiteralPath (Join-Path $projectRoot 'package.json') -Raw | ConvertFrom-Json).version
}
if ($PackageVersion -notmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$') {
    throw 'File worker verification requires a valid expected package version.'
}

function Assert-FileWorkerBuildInfo {
    param([Parameter(Mandatory)]$Build, [uint32]$ProtocolVersion,
        [string]$PackageVersion, [string]$Profile, [string]$Architecture)
    if ($Build.protocol_version -ne $ProtocolVersion -or $Build.package_version -cne $PackageVersion -or $Build.operating_system -ne "windows" -or
        $Build.architecture -ne $Architecture -or $Build.pointer_width -ne 64 -or $Build.profile -ne $Profile -or
        $Build.worker_proof -isnot [bool] -or $Build.worker_proof -or
        $Build.read_diagnostics -isnot [bool] -or $Build.read_diagnostics) {
        throw "File worker build does not match the requested profile/version, or contains instrumentation."
    }
}

$root = [IO.Path]::GetFullPath($ProgramRoot)
$bundle = Join-Path $root "runtime\file-worker"
$executable = Join-Path $bundle "yichen-file-worker.exe"
$manifestPath = Join-Path $bundle "file-worker-manifest.json"
foreach ($path in @($bundle, $executable)) {
    if (-not (Test-Path -LiteralPath $path)) { throw "File worker artifact is missing: $path" }
    if (((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "File worker artifact may not be a reparse point: $path"
    }
}
$unexpected = @(Get-ChildItem -LiteralPath $bundle -Force | Where-Object {
    $_.Name -notin @("yichen-file-worker.exe", "file-worker-manifest.json")
})
if ($unexpected.Count) { throw "File worker runtime contains unexpected files." }
$stream = [IO.File]::OpenRead($executable)
try {
    $dos = [byte[]]::new(64)
    if ($stream.Read($dos, 0, 64) -ne 64 -or $dos[0] -ne 0x4d -or $dos[1] -ne 0x5a) { throw "File worker has no DOS header." }
    $offset = [BitConverter]::ToInt32($dos, 0x3c)
    if ($offset -lt 64 -or [long]$offset + 96 -gt $stream.Length) { throw "File worker has an invalid PE offset." }
    [void]$stream.Seek($offset, [IO.SeekOrigin]::Begin)
    $pe = [byte[]]::new(96)
    if ($stream.Read($pe, 0, 96) -ne 96 -or $pe[0] -ne 0x50 -or $pe[1] -ne 0x45 -or $pe[2] -ne 0 -or $pe[3] -ne 0) {
        throw "File worker has no PE header."
    }
    if ([BitConverter]::ToUInt16($pe, 4) -ne 0x8664 -or [BitConverter]::ToUInt16($pe, 24) -ne 0x20b -or
        [BitConverter]::ToUInt16($pe, 92) -ne 3) { throw "File worker must be the Windows x64 console executor." }
} finally { $stream.Dispose() }

# The build-info branch opens no file handles or native worker channel.
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = $executable
$info.ArgumentList.Add("--worker-build-info")
$info.WorkingDirectory = $bundle
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
$info.RedirectStandardOutput = $true
$info.RedirectStandardError = $true
$probe = [Diagnostics.Process]::new()
$probe.StartInfo = $info
$started = $false
try {
    [void]$probe.Start()
    $started = $true
    $stdout = $probe.StandardOutput.ReadToEndAsync()
    $stderr = $probe.StandardError.ReadToEndAsync()
    if (-not $probe.WaitForExit(5000)) { throw "File worker build-info probe did not exit." }
    if ($probe.ExitCode -ne 0 -or $stderr.Result.Length -ne 0 -or $stdout.Result.Length -gt 4096) {
        throw "File worker build-info probe failed."
    }
    $build = $stdout.Result | ConvertFrom-Json
} finally {
    if ($started -and -not $probe.HasExited) { $probe.Kill(); $probe.WaitForExit() }
    $probe.Dispose()
}
$protocolSource = Join-Path $PSScriptRoot "..\..\crates\yichen-file-worker\src\build_info.rs"
$protocolDeclaration = [regex]::Matches((Get-Content -LiteralPath $protocolSource -Raw),
    '(?m)^pub const FILE_WORKER_PROTOCOL_VERSION: u32 = ([0-9]+);$')
if ($protocolDeclaration.Count -ne 1) { throw "File worker protocol source is ambiguous." }
$protocolVersion = [uint32]$protocolDeclaration[0].Groups[1].Value
Assert-FileWorkerBuildInfo -Build $build -ProtocolVersion $protocolVersion -PackageVersion $PackageVersion -Profile $Profile -Architecture $Architecture
$expected = [ordered]@{
    schema_version = 1
    runtime_id = "yichen-file-worker"
    executable = "yichen-file-worker.exe"
    size_bytes = (Get-Item -LiteralPath $executable).Length
    sha256 = (Get-FileHash -LiteralPath $executable -Algorithm SHA256).Hash.ToLowerInvariant()
    build = $build
}
if ($WriteManifest) {
    [IO.File]::WriteAllText($manifestPath, ($expected | ConvertTo-Json -Depth 4) + [Environment]::NewLine, [Text.UTF8Encoding]::new($false))
} else {
    $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($manifest.schema_version -ne 1 -or $manifest.runtime_id -ne $expected.runtime_id -or
        $manifest.executable -ne $expected.executable -or $manifest.size_bytes -ne $expected.size_bytes -or $manifest.sha256 -cne $expected.sha256) {
        throw "File worker manifest does not match the fixed runtime executable."
    }
    foreach ($property in $build.PSObject.Properties) {
        if ($manifest.build.($property.Name) -cne $property.Value) { throw "File worker manifest build information differs." }
    }
}
Write-Output "File worker $PackageVersion $Profile/$Architecture artifact verified."
