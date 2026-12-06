[CmdletBinding()]
param(
    [string]$CandidateRoot,
    [string]$RustBinDirectory,
    [string]$DumpbinPath,
    [switch]$Test,
    [switch]$Offline,
    [switch]$MachineCandidate,
    [switch]$SyntheticRecoveryCandidate
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$commit = '092d3acd6bec3e3a14bdc7e7a2810ab628ab759d'
$protocol = 'yichen.windows-command-sandbox.elevated.v1'
$toolchain = '1.93.1'
$target = 'x86_64-pc-windows-msvc'
$name = 'yichen-command-sandbox-elevated.exe'
$root = [IO.Path]::GetFullPath($PSScriptRoot)
$workspace = Join-Path $root 'elevated'
$targetRoot = Join-Path $root 'target/elevated'

function Assert-PlainDirectory([string]$Path) {
    $directory = Get-Item -LiteralPath $Path -Force
    if (!$directory.PSIsContainer) { throw 'Expected a directory.' }
    for ($item = $directory; $null -ne $item; $item = $item.Parent) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Redirected directory: $($item.FullName)" }
    }
}

function Invoke-Checked([string]$Command, [string[]]$Arguments) {
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Command exited $LASTEXITCODE" }
}

if (![Environment]::Is64BitProcess -or $env:OS -ne 'Windows_NT') { throw 'Use 64-bit Windows PowerShell with x64 MSVC build tools.' }
if ($SyntheticRecoveryCandidate -and ($MachineCandidate -or !$CandidateRoot)) {
    throw 'Use a separate diagnostic staging root for the one-off recovery candidate.'
}
Assert-PlainDirectory $root
if (!(Test-Path -LiteralPath (Join-Path $root 'target'))) { New-Item -ItemType Directory -Path (Join-Path $root 'target') | Out-Null }
Assert-PlainDirectory (Join-Path $root 'target')
if (!(Test-Path -LiteralPath $targetRoot)) { New-Item -ItemType Directory -Path $targetRoot | Out-Null }
Assert-PlainDirectory $targetRoot
if ($CandidateRoot) { Assert-PlainDirectory $CandidateRoot; $CandidateRoot = (Get-Item -LiteralPath $CandidateRoot).FullName }
if ($RustBinDirectory) { Assert-PlainDirectory $RustBinDirectory; $RustBinDirectory = (Get-Item -LiteralPath $RustBinDirectory).FullName }
if ($DumpbinPath) { $DumpbinPath = (Get-Item -LiteralPath $DumpbinPath -Force).FullName }

$saved = @($env:CARGO_HOME, $env:RUSTUP_HOME, $env:CARGO_TARGET_DIR, $env:RUSTC)
$env:CARGO_HOME = Join-Path $root 'target/cargo-home'
$env:RUSTUP_HOME = Join-Path $root 'target/rustup-home'
$env:CARGO_TARGET_DIR = $targetRoot
Push-Location -LiteralPath $workspace
try {
    if (!$RustBinDirectory) {
        if ($Offline) { throw 'Use -RustBinDirectory for an offline build.' }
        Invoke-Checked 'rustup.exe' @('toolchain', 'install', $toolchain, '--profile', 'minimal', '--no-self-update')
        $RustBinDirectory = Join-Path $env:RUSTUP_HOME "toolchains/$toolchain-$target/bin"
    }
    Assert-PlainDirectory $RustBinDirectory
    $env:RUSTC = Join-Path $RustBinDirectory 'rustc.exe'
    $cargo = Join-Path $RustBinDirectory 'cargo.exe'
    $version = & $env:RUSTC --version
    if ($LASTEXITCODE -ne 0 -or $version -notmatch '^rustc 1\.93\.1 \(') { throw 'Require exact Rust 1.93.1.' }
    $lock = @('--locked'); if ($Offline) { $lock += '--offline' }
    $features = @()
    if ($MachineCandidate) { $features += @('--features', 'machine-backend') }
    if ($SyntheticRecoveryCandidate) { $features += @('--features', 'synthetic-recovery-a5fb') }
    if ($Test) { Invoke-Checked $cargo (@('test', '--target', $target) + $lock + $features) }
    Invoke-Checked $cargo (@('build', '--release', '--target', $target) + $lock + $features)
    $binary = Join-Path $targetRoot "$target/release/$name"
    if (!$CandidateRoot) { Write-Output $binary; return }

    if (!$DumpbinPath) {
        $dumpbin = Get-Command 'dumpbin.exe' -ErrorAction SilentlyContinue
        if ($null -eq $dumpbin) { throw 'Supply -DumpbinPath to audit the candidate PE imports and loader policy.' }
        $DumpbinPath = $dumpbin.Source
    }
    $imports = & $DumpbinPath '/DEPENDENTS' '/LOADCONFIG' $binary
    if ($LASTEXITCODE -ne 0 -or (($imports -join "`n") -notmatch '(?im)^\s*0*800\s+Dependent Load Flag')) {
        throw 'Native binary lacks LOAD_LIBRARY_SEARCH_SYSTEM32 static import policy.'
    }
    $moduleNames = @($imports | Where-Object { $_ -match '^\s+[A-Za-z0-9_.-]+\.dll\s*$' } | ForEach-Object { $_.Trim().ToLowerInvariant() } | Sort-Object -Unique)
    $windowsDlls = @('advapi32.dll','bcrypt.dll','combase.dll','crypt32.dll','fwpuclnt.dll','kernel32.dll','ntdll.dll',
        'netapi32.dll','ole32.dll','oleaut32.dll','rpcrt4.dll','secur32.dll','shell32.dll','user32.dll',
        'ws2_32.dll','userenv.dll','kernelbase.dll','api-ms-win-core-synch-l1-2-0.dll')
    if (!$moduleNames.Count -or @($moduleNames | Where-Object { $_ -notin $windowsDlls }).Count) {
        throw "Unexpected native binary imports: $($moduleNames -join ', ')"
    }

    # No product package path, qualification receipt or install effect is generated here.
    $destination = if ($SyntheticRecoveryCandidate) { Join-Path $CandidateRoot 'windows-codex-synthetic-recovery-a5fb' }
        else { Join-Path $CandidateRoot 'windows-codex-elevated-unqualified' }
    if (Test-Path -LiteralPath $destination) { throw 'Refusing to overwrite a candidate slot.' }
    $temporary = Join-Path $CandidateRoot ('.elevated-candidate-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $temporary | Out-Null
    Copy-Item -LiteralPath $binary -Destination (Join-Path $temporary $name)
    [IO.File]::WriteAllLines((Join-Path $temporary 'pe-loadconfig.txt'), [string[]]$imports)
    $raw = & $cargo metadata @lock --filter-platform $target --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Locked dependency metadata failed.' }
    $metadata = $raw | ConvertFrom-Json
    $licenseRoot = Join-Path $temporary 'licenses'
    New-Item -ItemType Directory -Path $licenseRoot | Out-Null
    Copy-Item -LiteralPath (Join-Path $root 'CODEX_ELEVATED.md') -Destination $temporary
    Copy-Item -LiteralPath (Join-Path $workspace 'THIRD_PARTY_NOTICE.md') -Destination $licenseRoot
    $allowed = @('MIT', 'Apache-2.0', 'Apache-2.0 OR MIT', 'MIT OR Apache-2.0', 'MIT/Apache-2.0',
        'Unicode-3.0', '(MIT OR Apache-2.0) AND Unicode-3.0', 'Unlicense OR MIT')
    $catalog = foreach ($package in $metadata.packages) {
        if ($null -eq $package.source) { continue }
        if ($package.license -notin $allowed) { throw "Unreviewed crate license: $($package.name): $($package.license)" }
        $licenses = @(Get-ChildItem -LiteralPath (Split-Path -Parent $package.manifest_path) -File |
            Where-Object Name -Match '^(LICENSE|COPYING|NOTICE|COPYRIGHT)')
        if (!$licenses.Count) { throw "No license text found for $($package.name)" }
        $path = Join-Path $licenseRoot "$($package.name)-$($package.version)"
        New-Item -ItemType Directory -Path $path | Out-Null
        foreach ($file in $licenses) { Copy-Item -LiteralPath $file.FullName -Destination $path }
        [ordered]@{ name=$package.name; version=$package.version; license=$package.license }
    }
    [IO.File]::WriteAllText((Join-Path $licenseRoot 'cargo-licenses.json'), ($catalog | ConvertTo-Json -Depth 4))
    $manifest = [ordered]@{
        protocol=if ($SyntheticRecoveryCandidate) { 'yichen.windows-command-sandbox.synthetic-recovery-a5fb.v1' } else { $protocol }
        helper_version=($metadata.packages | Where-Object Name -EQ 'yichen-command-sandbox-elevated').version
        executable=$name
        sha256=(Get-FileHash -LiteralPath (Join-Path $temporary $name) -Algorithm SHA256).Hash.ToLowerInvariant()
        codex_commit=$commit
    }
    if ($SyntheticRecoveryCandidate) { $manifest['purpose'] = 'remove_fixed_failed_synthetic_installation_only' }
    [IO.File]::WriteAllText((Join-Path $temporary 'manifest.json'), ($manifest | ConvertTo-Json))
    [IO.Directory]::Move($temporary, $destination)
    Write-Output $destination
} finally {
    Pop-Location
    $env:CARGO_HOME, $env:RUSTUP_HOME, $env:CARGO_TARGET_DIR, $env:RUSTC = $saved
}
