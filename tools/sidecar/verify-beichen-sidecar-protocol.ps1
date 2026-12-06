#requires -Version 7.0

$ErrorActionPreference = "Stop"

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$bundle = Join-Path $root "build\runtime\beichen-sidecar"
$executable = Join-Path $bundle "beichen-sidecar.exe"
$resourceRoot = Join-Path $bundle "_internal"
$dataRoot = Join-Path $root "var\test\beichen-sidecar-protocol"

if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    throw "Missing packaged Beichen sidecar executable."
}
New-Item -ItemType Directory -Force -Path $dataRoot | Out-Null

$tokenBytes = New-Object byte[] 32
$random = [System.Security.Cryptography.RandomNumberGenerator]::Create()
try {
    $random.GetBytes($tokenBytes)
}
finally {
    $random.Dispose()
}
$token = ([System.BitConverter]::ToString($tokenBytes)).Replace("-", "").ToLowerInvariant()

$savedProcessPath = [System.Environment]::GetEnvironmentVariable(
    "PATH",
    [System.EnvironmentVariableTarget]::Process
)
try {
    # Some managed runners inject both Path and PATH. ProcessStartInfo rejects
    # that case-insensitive collision while materializing its environment map.
    [System.Environment]::SetEnvironmentVariable(
        "PATH",
        $null,
        [System.EnvironmentVariableTarget]::Process
    )
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = $executable
    $start.Arguments = "--stdio --data-root `"$dataRoot`" --resource-root `"$resourceRoot`""
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.Environment["YICHEN_SIDECAR_SESSION_TOKEN"] = $token
    $start.Environment["PATH"] = ""

    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $start
    if (-not $process.Start()) {
        throw "Failed to start packaged Beichen sidecar protocol process."
    }
} finally {
    [System.Environment]::SetEnvironmentVariable(
        "PATH",
        $savedProcessPath,
        [System.EnvironmentVariableTarget]::Process
    )
}

$hello = [ordered]@{
    type = "hello"
    protocol_version = 3
    session_token = $token
} | ConvertTo-Json -Compress
$request = [ordered]@{
    type = "request"
    protocol_version = 3
    request_id = "packaged-health-01"
    operation = "system.health"
    trace = [ordered]@{
        trace_id = "0123456789abcdef0123456789abcdef"
        span_id = "0123456789abcdef"
    }
    payload = [ordered]@{}
    max_output_bytes = 4096
} | ConvertTo-Json -Compress -Depth 5
$shutdown = [ordered]@{
    type = "shutdown"
    protocol_version = 3
} | ConvertTo-Json -Compress

$process.StandardInput.WriteLine($hello)
$process.StandardInput.WriteLine($request)
$process.StandardInput.WriteLine($shutdown)
$process.StandardInput.Close()
$stdout = $process.StandardOutput.ReadToEnd()
$stderr = $process.StandardError.ReadToEnd()
if (-not $process.WaitForExit(15000)) {
    $process.Kill()
    throw "Packaged Beichen sidecar protocol check timed out."
}
if ($process.ExitCode -ne 0) {
    throw "Packaged Beichen sidecar protocol process failed: $stderr"
}
if ($stderr.Trim().Length -ne 0) {
    throw "Packaged Beichen sidecar wrote unexpected stderr output."
}
if ($stdout.Contains($token)) {
    throw "Packaged Beichen sidecar echoed its authentication token."
}

$frames = @($stdout -split "`r?`n" | Where-Object { $_.Trim().Length -gt 0 } | ForEach-Object {
    $_ | ConvertFrom-Json
})
$accepted = @($frames | Where-Object { $_.type -eq "hello_accepted" })
$result = @($frames | Where-Object {
    $_.type -eq "result" -and $_.request_id -eq "packaged-health-01"
})
if ($accepted.Count -ne 1 -or $accepted[0].protocol_version -ne 3) {
    throw "Packaged Beichen sidecar did not negotiate protocol version 3."
}
if ($result.Count -ne 1 -or $result[0].payload.status -ne "ready") {
    throw "Packaged Beichen sidecar did not complete the authenticated health request."
}

Write-Output "Packaged Beichen sidecar authenticated stdio protocol passes."
