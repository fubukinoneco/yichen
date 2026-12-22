#requires -Version 7.0

param(
    [switch]$SkipInstall,
    [switch]$SkipSpeechModels,
    [string]$NoteConversionWheelhouse
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$environmentRoot = Join-Path $root "var\build-tools\beichen-sidecar"
$venv = Join-Path $environmentRoot "venv"
$python = Join-Path $venv "Scripts\python.exe"
$pipCache = Join-Path $environmentRoot "pip-cache"
$work = Join-Path $root "var\build\beichen-sidecar"
$dist = Join-Path $root "build\runtime"
$spec = Join-Path $root "tools\sidecar\beichen-sidecar.spec"
$lock = Join-Path $root "tools\sidecar\requirements-sidecar-build.lock"
$bootstrapLock = Join-Path $root "tools\sidecar\requirements-build-bootstrap.lock"
$bootstrapWheels = Join-Path $root "var\build-tools\security-wheels"
$noteWheels = if ([string]::IsNullOrWhiteSpace($NoteConversionWheelhouse)) { 'var/build-tools/note-conversion-wheels' } else { $NoteConversionWheelhouse }
$noteWheels = [IO.Path]::GetFullPath($noteWheels, $root)

if (-not $SkipSpeechModels) {
    & pwsh -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $root "tools\sidecar\prepare-speech-models.ps1") -VerifyOnly
    if ($LASTEXITCODE -ne 0) {
        throw "Pinned local speech models are missing or invalid. Run prepare-speech-models.ps1 first."
    }
}

New-Item -ItemType Directory -Force -Path $environmentRoot, $pipCache, $work, $dist | Out-Null
if (-not (Test-Path -LiteralPath $python)) {
    & python -m venv $venv
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to create the Beichen sidecar build environment."
    }
}
$requiredPython = "3.13.9"
$actualPython = & $python -c "import platform; print(platform.python_version())"
if ($LASTEXITCODE -ne 0 -or $actualPython.Trim() -ne $requiredPython) {
    throw "Beichen sidecar requires Python $requiredPython for reproducible packaging."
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
        throw "Failed to install pinned Beichen sidecar build dependencies."
    }
    & $python -I -B (Join-Path $PSScriptRoot 'note_conversion_wheels.py') install --wheelhouse $noteWheels
    if ($LASTEXITCODE -ne 0) {
        throw 'The locked offline note conversion wheels are required. Use note_conversion_wheels.py prepare.'
    }
    & $python -m pip install `
        --disable-pip-version-check `
        --no-build-isolation `
        --no-deps `
        $root
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to install the local Beichen package without dependency drift."
    }
}

$pyInstallerExitCode = 1
$nativeInputs = Join-Path $PSScriptRoot 'windows_native_inputs.py'
$freezerPath = & $python -I -B $nativeInputs path beichen-sidecar
if ($LASTEXITCODE -ne 0 -or $freezerPath -isnot [string] -or !$freezerPath) {
    throw "Could not isolate Beichen native library search."
}
$previousPath = $env:PATH
$previousRuntimeLayout = [Environment]::GetEnvironmentVariable('YICHEN_LOCAL_RUNTIME_LAYOUT', 'Process') ?? [NullString]::Value
Push-Location $root
try {
    # The Furnace owns the bundled reviewer independently of the workbench layout.
    $env:YICHEN_LOCAL_RUNTIME_LAYOUT = 'bundled'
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
    throw "Beichen sidecar packaging failed."
}

$bundle = Join-Path $dist "beichen-sidecar"
& $python -I -B $nativeInputs verify beichen-sidecar --work $work
if ($LASTEXITCODE -ne 0) { throw "Beichen native input verification failed." }
$manifestPath = Join-Path $dist "beichen-sidecar-manifest.json"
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
    runtime_id = "beichen-sidecar"
    runtime_version = (Get-Content -LiteralPath (Join-Path $root 'package.json') -Raw | ConvertFrom-Json).version
    platform = "windows-x86_64"
    packager = "pyinstaller-6.21.0"
    files = @($manifestFiles)
}
$manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $manifestPath -Encoding utf8

Write-Output "Beichen sidecar bundle built at $bundle"
