#requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$ExecutablePath
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$executable = [System.IO.Path]::GetFullPath($ExecutablePath)
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    throw "Windows executable is unavailable: $executable"
}

$bytes = [System.IO.File]::ReadAllBytes($executable)
if ($bytes.Length -lt 512 -or $bytes[0] -ne 0x4d -or $bytes[1] -ne 0x5a) {
    throw "Windows executable has no valid DOS header: $executable"
}

$peOffset = [BitConverter]::ToInt32($bytes, 0x3c)
if (
    $peOffset -lt 0 -or
    $peOffset + 96 -gt $bytes.Length -or
    $bytes[$peOffset] -ne 0x50 -or
    $bytes[$peOffset + 1] -ne 0x45 -or
    $bytes[$peOffset + 2] -ne 0 -or
    $bytes[$peOffset + 3] -ne 0
) {
    throw "Windows executable has no valid PE header: $executable"
}

$optionalHeader = $peOffset + 24
$subsystem = [BitConverter]::ToUInt16($bytes, $optionalHeader + 68)
if ($subsystem -ne 2) {
    throw "Windows desktop executable must use the GUI subsystem; observed subsystem $subsystem"
}

Write-Output "Windows GUI executable check passed."
