[CmdletBinding()]
param(
    [string]$StageRoot,
    [string]$MxcArchive,
    [string]$FlatBuffersLicense,
    [string]$RustBinDirectory,
    [switch]$Test
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$revision = '6cd3d58f05d3447e67109cfb75e042803b843ca4'
$sourceHash = '7cd51b7844ce3f62449c60a6d602996992f644ab01d496e17ea5b3fd2a18fc38'
$flatBuffersRevision = '7e163021e59cca4f8e1e35a7c828b5c6b7915953'
$flatBuffersLicenseHash = 'cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30'
$protocol = 'yichen.windows-command-sandbox.v1'
$toolchain = '1.93.1'
$target = 'x86_64-pc-windows-msvc'
$executableName = 'yichen-command-sandbox.exe'
$here = [IO.Path]::GetFullPath($PSScriptRoot)
$buildRoot = Join-Path $here 'target'
$vendor = Join-Path $buildRoot 'mxc'
$patch = Join-Path $here 'mxc-psec-only.patch'

function Assert-PlainDirectory([string]$Path) {
    $directory = Get-Item -LiteralPath $Path -Force
    if (!$directory.PSIsContainer) { throw "Not a directory: $Path" }
    for ($item = $directory; $null -ne $item; $item = $item.Parent) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Refusing a redirected directory: $($item.FullName)"
        }
    }
}

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program failed with exit code $LASTEXITCODE" }
}

function Assert-Digest([string]$Path, [string]$Expected) {
    $file = Get-Item -LiteralPath $Path -Force
    if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ine $Expected) {
        throw "Input does not match its pinned SHA-256: $Path"
    }
}

function Get-VerifiedInput([string]$InputPath, [string]$Name, [string]$Url, [string]$Expected) {
    if (!$InputPath) {
        $InputPath = Join-Path $buildRoot $Name
        if (!(Test-Path -LiteralPath $InputPath)) {
            $pending = Join-Path $buildRoot ([guid]::NewGuid().ToString('N') + '.download')
            Invoke-Checked 'curl.exe' @('--fail', '--silent', '--show-error', '--location',
                '--proto', '=https', '--max-time', '180', '--output', $pending, $Url)
            Assert-Digest $pending $Expected
            Move-Item -LiteralPath $pending -Destination $InputPath
            return $InputPath
        }
    }
    Assert-Digest $InputPath $Expected
    return (Get-Item -LiteralPath $InputPath -Force).FullName
}

function Apply-MxcPatch([string]$Root) {
    $ceiling = $env:GIT_CEILING_DIRECTORIES
    Push-Location -LiteralPath $Root
    try {
        # The extracted upstream tree is not the Yichen git worktree.
        $env:GIT_CEILING_DIRECTORIES = Split-Path -Parent $Root
        Invoke-Checked 'git.exe' @('apply', '--check', '--whitespace=nowarn', $patch)
        Invoke-Checked 'git.exe' @('apply', '--whitespace=nowarn', $patch)
    } finally {
        $env:GIT_CEILING_DIRECTORIES = $ceiling
        Pop-Location
    }
}

function Write-Licenses([object]$Metadata, [string]$Destination, [string]$FlatBuffersText) {
    $licenses = Join-Path $Destination 'licenses'
    New-Item -ItemType Directory -Path $licenses | Out-Null
    Copy-Item -LiteralPath (Join-Path $vendor 'LICENSE.md') -Destination (Join-Path $licenses 'Microsoft-MXC-MIT.md')
    Copy-Item -LiteralPath (Join-Path $here 'DEPENDENCY_LICENSES.md') -Destination $licenses
    # Cargo's lock pins all transitive code. Stop staging if a dependency's
    # declared licensing is outside the reviewed set.
    $reviewed = @(
        'Apache-2.0', 'MIT', 'Apache-2.0 OR MIT', 'MIT OR Apache-2.0', 'MIT/Apache-2.0',
        'Unicode-3.0', '(MIT OR Apache-2.0) AND Unicode-3.0', 'Unlicense OR MIT', 'Unlicense/MIT'
    )
    $catalog = foreach ($package in $Metadata.packages) {
        if ($null -eq $package.source) { continue }
        if ($package.license -notin $reviewed) { throw "Unreviewed crate license: $($package.name) $($package.license)" }
        $folder = Join-Path $licenses "$($package.name)-$($package.version)"
        New-Item -ItemType Directory -Path $folder | Out-Null
        $found = @(
            Get-ChildItem -LiteralPath (Split-Path -Parent $package.manifest_path) -File |
            Where-Object Name -Match '^(LICENSE|COPYING|NOTICE|UNLICENSE|COPYRIGHT)'
        )
        if ($found.Count -gt 0) {
            foreach ($file in $found) { Copy-Item -LiteralPath $file.FullName -Destination $folder }
        } elseif ($package.name -eq 'flatbuffers' -and $package.version -eq '25.12.19') {
            Copy-Item -LiteralPath $FlatBuffersText -Destination (Join-Path $folder 'LICENSE.txt')
        } else {
            throw "License text not present for $($package.name) $($package.version)"
        }
        [ordered]@{ name = $package.name; version = $package.version; license = $package.license }
    }
    [IO.File]::WriteAllText((Join-Path $licenses 'cargo-licenses.json'), ($catalog | ConvertTo-Json -Depth 4))
}

if (![Environment]::Is64BitProcess -or $env:OS -ne 'Windows_NT') {
    throw 'Run this build from a 64-bit Windows PowerShell with x64 MSVC build tools.'
}
Assert-PlainDirectory $here
if (!(Test-Path -LiteralPath $buildRoot)) { New-Item -ItemType Directory -Path $buildRoot | Out-Null }
Assert-PlainDirectory $buildRoot

$resolvedStage = $null
if ($StageRoot) {
    Assert-PlainDirectory $StageRoot
    $resolvedStage = (Get-Item -LiteralPath $StageRoot -Force).FullName
}
$mxcUrl = "https://codeload.github.com/microsoft/mxc/tar.gz/$revision"
$archive = Get-VerifiedInput $MxcArchive "mxc-$revision.tar.gz" $mxcUrl $sourceHash
$flatBuffersText = $null
if ($resolvedStage) {
    $licenseUrl = "https://raw.githubusercontent.com/google/flatbuffers/$flatBuffersRevision/LICENSE"
    $flatBuffersText = Get-VerifiedInput $FlatBuffersLicense 'flatbuffers-LICENSE.txt' $licenseUrl $flatBuffersLicenseHash
}

$patchDigest = (Get-FileHash -LiteralPath $patch -Algorithm SHA256).Hash.ToLowerInvariant()
$cacheMarker = Join-Path $vendor '.yichen-inputs'
$cacheKey = "$sourceHash $patchDigest"
if (Test-Path -LiteralPath $vendor) {
    Assert-PlainDirectory $vendor
    if (!(Test-Path -LiteralPath $cacheMarker -PathType Leaf) -or
        (Get-Content -LiteralPath $cacheMarker -Raw).Trim() -ne $cacheKey) {
        throw 'Existing target/mxc is not the verified input. Use a clean source checkout or a new build directory.'
    }
} else {
    $temporary = Join-Path $buildRoot ('unpack-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $temporary | Out-Null
    Invoke-Checked 'tar.exe' @('-xzf', $archive, '-C', $temporary)
    $extracted = Join-Path $temporary "mxc-$revision"
    Assert-PlainDirectory $extracted
    Apply-MxcPatch $extracted
    [IO.File]::WriteAllText((Join-Path $extracted '.yichen-inputs'), $cacheKey)
    [IO.Directory]::Move($extracted, $vendor)
    Remove-Item -LiteralPath $temporary
}

$cargoHome = $env:CARGO_HOME
$rustupHome = $env:RUSTUP_HOME
$targetDir = $env:CARGO_TARGET_DIR
$previousRustc = $env:RUSTC
$env:CARGO_HOME = Join-Path $buildRoot 'cargo-home'
$env:RUSTUP_HOME = Join-Path $buildRoot 'rustup-home'
$env:CARGO_TARGET_DIR = $buildRoot
Push-Location -LiteralPath $here
try {
    # Build/download only under this workspace; the primary Rust toolchain and
    # the user's Codex installation are never used as runtime dependencies.
    $cargoCommand = 'cargo.exe'
    $cargoPrefix = @("+$toolchain")
    if ($RustBinDirectory) {
        Assert-PlainDirectory $RustBinDirectory
        $rustBin = (Get-Item -LiteralPath $RustBinDirectory).FullName
        $env:RUSTC = Join-Path $rustBin 'rustc.exe'
        $cargoCommand = Join-Path $rustBin 'cargo.exe'
        $cargoPrefix = @()
    } else {
        Invoke-Checked 'rustup.exe' @('toolchain', 'install', $toolchain, '--profile', 'minimal', '--no-self-update')
        $env:RUSTC = Join-Path $env:RUSTUP_HOME "toolchains/$toolchain-$target/bin/rustc.exe"
    }
    $rustVersion = & $env:RUSTC --version
    if ($LASTEXITCODE -ne 0 -or $rustVersion -notmatch '^rustc 1\.93\.1 \(') {
        throw 'The independent helper requires exactly Rust 1.93.1.'
    }
    if ($Test) { Invoke-Checked $cargoCommand ($cargoPrefix + @('test', '--locked', '--target', $target)) }
    Invoke-Checked $cargoCommand ($cargoPrefix + @('build', '--release', '--locked', '--target', $target))
    $binary = Join-Path $buildRoot "$target/release/$executableName"
    if (!$resolvedStage) {
        Write-Output $binary
        return
    }

    $internal = Join-Path $resolvedStage '_internal'
    if (!(Test-Path -LiteralPath $internal)) { New-Item -ItemType Directory -Path $internal | Out-Null }
    Assert-PlainDirectory $internal
    $slot = Join-Path $internal 'yichen-command-sandbox'
    if (Test-Path -LiteralPath $slot) { throw "Refusing to overwrite an existing version slot: $slot" }
    $staging = Join-Path $internal ('.yichen-command-sandbox-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging | Out-Null
    Copy-Item -LiteralPath $binary -Destination (Join-Path $staging $executableName)
    $rawMetadata = & $cargoCommand @cargoPrefix metadata --locked --filter-platform $target --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the locked dependency inventory.' }
    $metadata = $rawMetadata | ConvertFrom-Json
    Write-Licenses $metadata $staging $flatBuffersText
    $helperVersion = ($metadata.packages | Where-Object Name -EQ 'yichen-command-sandbox').version
    $manifest = [ordered]@{
        protocol = $protocol
        helper_version = $helperVersion
        executable = $executableName
        sha256 = (Get-FileHash -LiteralPath (Join-Path $staging $executableName) -Algorithm SHA256).Hash.ToLowerInvariant()
        mxcrev = $revision
    }
    [IO.File]::WriteAllText((Join-Path $staging 'manifest.json'), ($manifest | ConvertTo-Json))
    # This is intentionally unqualified. Only qualify.py can write the
    # separate receipt after exercising the installation host's boundaries.
    [IO.Directory]::Move($staging, $slot)
    Write-Output $slot
} finally {
    Pop-Location
    $env:CARGO_HOME = $cargoHome
    $env:RUSTUP_HOME = $rustupHome
    $env:CARGO_TARGET_DIR = $targetDir
    $env:RUSTC = $previousRustc
}
