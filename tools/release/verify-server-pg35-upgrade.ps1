#requires -Version 7.0

[CmdletBinding()]
param([string]$PostgresRuntime)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$validation = Join-Path $repo '.validation'
$old = Join-Path $validation 'src05\tree'
$refresh = Get-Content -LiteralPath (Join-Path $validation 'b17\source-refresh-a01.json') -Raw | ConvertFrom-Json
$oldReceipt = Get-FileHash -LiteralPath (Join-Path $validation 'src05\receipt.json') -Algorithm SHA256
if ($refresh.target_snapshot -cne 'src05' -or $refresh.first_party_output_reused -or
    $oldReceipt.Hash.ToLowerInvariant() -cne $refresh.target_receipt_sha256) {
    throw 'The retained p17 source-refresh receipt does not bind src05.'
}
if ((Get-Item -LiteralPath $validation).Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
    throw 'Use the owned, non-reparse validation directory.'
}
if (-not $PostgresRuntime) {
    $pgManifest = Get-Content -LiteralPath (Join-Path $repo 'third_party\postgresql\windows-x86_64.json') -Raw | ConvertFrom-Json
    $PostgresRuntime = Join-Path $repo $pgManifest.generated_directory
}
$runtime = (Resolve-Path -LiteralPath $PostgresRuntime).Path
$version = & (Join-Path $runtime 'bin\postgres.exe') --version
if ($LASTEXITCODE -ne 0 -or $version -notmatch '^postgres \(PostgreSQL\) 17\.') {
    throw 'The fixture requires a prepared PostgreSQL 17 runtime.'
}

$run = Join-Path $validation ("pg35-" + [Guid]::NewGuid().ToString('N').Substring(0, 10))
$null = New-Item -Path $run -ItemType Directory
$manifest = Join-Path $run 'Cargo.toml'
$seed = Join-Path $repo 'crates\yichen-server\tests\fixtures\pg35_upgrade\seed.rs'
$target = Join-Path $repo 'target'
$bin = 'yichen-p17-pg35-fixture'
function TomlString([string]$value) { ConvertTo-Json -InputObject $value -Compress }

# The wrapper has its own manifest/lock; neither the retained tree nor the current lock is changed.
$wrapper = @"
[workspace]
[package]
name = "$bin"
version = "0.0.0"
edition = "2024"
[[bin]]
name = "$bin"
path = $(TomlString $seed)
[dependencies]
postgres = "=0.19.14"
serde = { version = "=1.0.228", features = ["derive"] }
serde_json = "=1.0.149"
sha2 = "=0.10.9"
yichen-contracts = { path = $(TomlString (Join-Path $old 'crates\yichen-contracts')) }
yichen-postgres-runtime = { path = $(TomlString (Join-Path $old 'crates\yichen-postgres-runtime')) }
yichen-runtime = { path = $(TomlString (Join-Path $old 'crates\yichen-runtime')) }
yichen-server = { path = $(TomlString (Join-Path $old 'crates\yichen-server')) }
"@
[IO.File]::WriteAllText($manifest, $wrapper)
Copy-Item -LiteralPath (Join-Path $old 'Cargo.lock') -Destination (Join-Path $run 'Cargo.lock')

$oldEnv = @{
    YICHEN_POSTGRES_RUNTIME = $env:YICHEN_POSTGRES_RUNTIME
    YICHEN_PG35_OLD_OWNER_FIXTURE = $env:YICHEN_PG35_OLD_OWNER_FIXTURE
    YICHEN_PG35_FIXTURE_ROOT = $env:YICHEN_PG35_FIXTURE_ROOT
}
Push-Location -LiteralPath $repo
try {
    Write-Host "Build the owner fixture against retained p17 source; evidence directory: $run"
    cargo build --offline --manifest-path $manifest --target-dir $target
    if ($LASTEXITCODE -ne 0) { throw 'p17 source-owner fixture failed to build.' }

    $env:YICHEN_POSTGRES_RUNTIME = $runtime
    $env:YICHEN_PG35_OLD_OWNER_FIXTURE = Join-Path $target "debug\$bin.exe"
    $env:YICHEN_PG35_FIXTURE_ROOT = Join-Path $run 'fixture'
    Write-Host "Test the frozen checksums and nonempty 35-to-36 owner migration ($version)."
    cargo test --offline --locked -p yichen-server --lib --test pg35_upgrade --target-dir $target -- p17 --include-ignored --nocapture
    if ($LASTEXITCODE -ne 0) { throw 'The PostgreSQL 35-to-36 evidence gate failed.' }
}
finally {
    Pop-Location
    foreach ($name in $oldEnv.Keys) {
        [Environment]::SetEnvironmentVariable($name, $oldEnv[$name], 'Process')
    }
}
