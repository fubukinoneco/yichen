#requires -Version 7.0

param(
    [switch]$SkipInstall,
    [ValidateSet('bundled', 'external')][string]$LocalRuntimeLayout = 'bundled'
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$releaseVersion = (Get-Content -LiteralPath (Join-Path $root 'package.json') -Raw | ConvertFrom-Json).version
$environmentRoot = Join-Path $root "var\build-tools\llm-workbench-sidecar"
$venv = Join-Path $environmentRoot "venv"
$python = Join-Path $venv "Scripts\python.exe"
$pipCache = Join-Path $environmentRoot "pip-cache"
$work = Join-Path $root "var\build\llm-workbench-sidecar"
if ($LocalRuntimeLayout -eq 'external') { $work = Join-Path $work 'external' }
$dist = Join-Path $root "build\runtime"
$spec = Join-Path $root "tools\sidecar\llm-workbench-sidecar.spec"
$lock = Join-Path $root "tools\sidecar\requirements-sidecar-build.lock"
$bootstrapLock = Join-Path $root "tools\sidecar\requirements-build-bootstrap.lock"
$bootstrapWheels = Join-Path $root "var\build-tools\security-wheels"

New-Item -ItemType Directory -Force -Path $environmentRoot, $pipCache, $work, $dist | Out-Null
$obsoleteBundle = Join-Path $dist "yichen-llm-workbench"
$obsoleteManifest = Join-Path $dist "yichen-llm-workbench-manifest.json"
foreach ($obsolete in @($obsoleteBundle, $obsoleteManifest)) {
    if (Test-Path -LiteralPath $obsolete) {
        $resolvedObsolete = [System.IO.Path]::GetFullPath($obsolete)
        $distPrefix = [System.IO.Path]::GetFullPath($dist).TrimEnd('\') + '\'
        if (-not $resolvedObsolete.StartsWith($distPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Obsolete sidecar output must remain inside build/runtime."
        }
        Remove-Item -LiteralPath $obsolete -Recurse -Force
    }
}
if (-not (Test-Path -LiteralPath $python)) {
    & python -m venv $venv
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to create the LLM workbench build environment."
    }
}
$requiredPython = "3.13.9"
$actualPython = & $python -c "import platform; print(platform.python_version())"
if ($LASTEXITCODE -ne 0 -or $actualPython.Trim() -ne $requiredPython) {
    throw "LLM workbench requires Python $requiredPython for reproducible packaging."
}
if (-not $SkipInstall) {
    & $python -m pip install --no-index --no-deps --require-hashes --find-links $bootstrapWheels -r $bootstrapLock
    if ($LASTEXITCODE -ne 0) {
        throw "Project-local pinned pip and CA wheels are required before dependency downloads."
    }
    & $python -m pip install `
        --disable-pip-version-check `
        --cache-dir $pipCache `
        --only-binary=:all: `
        --progress-bar off `
        -r $lock
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to install pinned sidecar build dependencies."
    }
    & $python -m pip install `
        --disable-pip-version-check `
        --no-build-isolation `
        --no-deps `
        $root
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to install the local LLM workbench package."
    }
}

$pyInstallerExitCode = 1
$nativeInputs = Join-Path $PSScriptRoot 'windows_native_inputs.py'
$freezerPath = & $python -I -B $nativeInputs path llm-workbench-sidecar
if ($LASTEXITCODE -ne 0 -or $freezerPath -isnot [string] -or !$freezerPath) {
    throw "Could not isolate LLM workbench native library search."
}
$previousPath = $env:PATH
$previousRuntimeLayout = [Environment]::GetEnvironmentVariable('YICHEN_LOCAL_RUNTIME_LAYOUT', 'Process')
Push-Location $root
try {
    $env:YICHEN_LOCAL_RUNTIME_LAYOUT = $LocalRuntimeLayout
    $env:PATH = $freezerPath
    & $python -E -s -m PyInstaller `
        --noconfirm `
        --workpath $work `
        --distpath $dist `
        $spec
    $pyInstallerExitCode = $LASTEXITCODE
} finally {
    $env:PATH = $previousPath
    [Environment]::SetEnvironmentVariable('YICHEN_LOCAL_RUNTIME_LAYOUT', $previousRuntimeLayout, 'Process')
    Pop-Location
}
if ($pyInstallerExitCode -ne 0) {
    throw "LLM workbench sidecar packaging failed."
}

$bundle = Join-Path $dist "llm-workbench-sidecar"
& $python -I -B $nativeInputs verify llm-workbench-sidecar --work $work
if ($LASTEXITCODE -ne 0) { throw "LLM workbench native input verification failed." }
$manifestPath = Join-Path $dist "llm-workbench-sidecar-manifest.json"
$files = Get-ChildItem -LiteralPath $bundle -File -Recurse | Sort-Object FullName
$manifestFiles = foreach ($file in $files) {
    $relative = $file.FullName.Substring($bundle.Length).TrimStart("\").Replace("\", "/")
    [ordered]@{
        path = $relative
        length = $file.Length
        sha256 = Get-Sha256Hex -LiteralPath $file.FullName
    }
}
$manifest = [ordered]@{
    schema_version = 1
    runtime_id = "llm-workbench-sidecar"
    runtime_version = $releaseVersion
    platform = "windows-x86_64"
    packager = "pyinstaller-6.21.0"
    files = @($manifestFiles)
}
$manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $manifestPath -Encoding utf8

Write-Output "YiChen LLM workbench sidecar bundle built at $bundle"
