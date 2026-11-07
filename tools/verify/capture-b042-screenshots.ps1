#requires -Version 7.0

$ErrorActionPreference = "Stop"

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..\artifacts\b042-visual")).Path
$temporaryRoot = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath()).TrimEnd([System.IO.Path]::DirectorySeparatorChar)
$profileRoot = Join-Path $temporaryRoot ("yichen-b042-browser-{0}-{1}" -f $PID, [Guid]::NewGuid().ToString("N"))
$browserCandidates = @(
    "C:\Program Files\Google\Chrome\Application\chrome.exe",
    "C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    "C:\Program Files\Microsoft\Edge\Application\msedge.exe"
)
$browser = $browserCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if ($null -eq $browser) {
    throw "Google Chrome or Microsoft Edge is required for B042 visual verification."
}

$probe = [System.Net.Sockets.TcpListener]::new(
    [System.Net.IPAddress]::Loopback,
    0
)
$probe.Start()
$port = ([System.Net.IPEndPoint]$probe.LocalEndpoint).Port
$probe.Stop()

$server = Start-Process `
    -FilePath python `
    -ArgumentList @("-m", "http.server", $port, "--bind", "127.0.0.1", "--directory", $root) `
    -WindowStyle Hidden `
    -PassThru

try {
    New-Item -ItemType Directory -Path $profileRoot -Force | Out-Null
    Start-Sleep -Milliseconds 800
    $cases = @(
        @{ Size = "960,640"; Scene = "settings"; Theme = "default"; Motion = "normal"; File = "settings-default-960x640.png" },
        @{ Size = "960,640"; Scene = "settings"; Theme = "liuli"; Motion = "reduced"; File = "settings-liuli-960x640.png" },
        @{ Size = "1366,768"; Scene = "windows"; Theme = "default"; Motion = "normal"; File = "windows-default-1366x768.png" },
        @{ Size = "1366,768"; Scene = "windows"; Theme = "liuli"; Motion = "normal"; File = "windows-liuli-1366x768.png" },
        @{ Size = "1920,1080"; Scene = "confirmation"; Theme = "liuli"; Motion = "normal"; File = "confirmation-liuli-1920x1080.png" }
    )
    foreach ($case in $cases) {
        $screenshot = Join-Path $root $case.File
        $profile = Join-Path $profileRoot $case.Scene
        Remove-Item -LiteralPath $screenshot -Force -ErrorAction SilentlyContinue
        & $browser `
            --headless=new `
            --disable-gpu `
            --disable-gpu-sandbox `
            --disable-background-networking `
            --disable-extensions `
            --hide-scrollbars `
            --no-default-browser-check `
            --no-first-run `
            --no-sandbox `
            --force-device-scale-factor=1 `
            --run-all-compositor-stages-before-draw `
            --virtual-time-budget=1000 `
            --window-size=$($case.Size) `
            --user-data-dir=$profile `
            --screenshot=$screenshot `
            "http://127.0.0.1:$port/?scene=$($case.Scene)&theme=$($case.Theme)&motion=$($case.Motion)" | Out-Null
        if (-not (Test-Path -LiteralPath $screenshot)) {
            throw "B042 screenshot was not created: $($case.File)"
        }
    }
}
finally {
    Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
    $resolvedProfile = [System.IO.Path]::GetFullPath($profileRoot)
    if ($resolvedProfile.StartsWith("$temporaryRoot$([System.IO.Path]::DirectorySeparatorChar)yichen-b042-browser-", [System.StringComparison]::OrdinalIgnoreCase)) {
        for ($attempt = 0; $attempt -lt 5 -and (Test-Path -LiteralPath $resolvedProfile); $attempt += 1) {
            Start-Sleep -Milliseconds (200 * ($attempt + 1))
            Remove-Item -LiteralPath $resolvedProfile -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

Write-Output "B042 Windows screenshot matrix captured."
