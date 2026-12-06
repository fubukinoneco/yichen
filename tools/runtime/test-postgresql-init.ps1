#requires -Version 7.0

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$manifest = Get-Content -LiteralPath (Join-Path $repoRoot 'third_party\postgresql\windows-x86_64.json') -Raw -Encoding UTF8 | ConvertFrom-Json
& (Join-Path $PSScriptRoot 'prepare-postgresql.ps1') -VerifyOnly
if ($LASTEXITCODE -ne 0) {
    throw 'Prepared PostgreSQL runtime verification failed'
}

$env:YICHEN_POSTGRES_RUNTIME = [System.IO.Path]::GetFullPath((Join-Path $repoRoot $manifest.generated_directory))
try {
    cargo test -p yichen-postgres-runtime --test real_cluster --test real_process --test real_database --test real_migration --test real_backup --test real_diagnostics --locked -- --ignored --nocapture
    if ($LASTEXITCODE -ne 0) {
        throw "Real PostgreSQL cluster initialization tests failed with exit code $LASTEXITCODE"
    }
}
finally {
    Remove-Item Env:\YICHEN_POSTGRES_RUNTIME -ErrorAction SilentlyContinue
}
