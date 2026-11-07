#requires -Version 7.0

$ErrorActionPreference = "Stop"

Add-Type -AssemblyName System.Drawing

$root = Resolve-Path (Join-Path $PSScriptRoot "..\..\artifacts\b042-visual")
$expected = @{
    "settings-default-960x640.png" = @(960, 640)
    "settings-liuli-960x640.png" = @(960, 640)
    "windows-default-1366x768.png" = @(1366, 768)
    "windows-liuli-1366x768.png" = @(1366, 768)
    "confirmation-liuli-1920x1080.png" = @(1920, 1080)
}

foreach ($entry in $expected.GetEnumerator()) {
    $path = Join-Path $root $entry.Key
    if (-not (Test-Path -LiteralPath $path)) {
        throw "Missing B042 screenshot: $($entry.Key)"
    }
    $bitmap = [System.Drawing.Bitmap]::FromFile($path)
    try {
        if ($bitmap.Width -ne $entry.Value[0] -or $bitmap.Height -ne $entry.Value[1]) {
            throw "Unexpected dimensions for $($entry.Key): $($bitmap.Width)x$($bitmap.Height)"
        }
        $samples = for ($row = 0; $row -lt 12; $row += 1) {
            for ($column = 0; $column -lt 16; $column += 1) {
                $x = [Math]::Min($bitmap.Width - 1, [int](($column + 0.5) * $bitmap.Width / 16))
                $y = [Math]::Min($bitmap.Height - 1, [int](($row + 0.5) * $bitmap.Height / 12))
                $bitmap.GetPixel($x, $y).ToArgb()
            }
        }
        if (($samples | Select-Object -Unique).Count -lt 4) {
            throw "Screenshot appears blank: $($entry.Key)"
        }
    }
    finally {
        $bitmap.Dispose()
    }
}

Write-Output "B042 screenshot dimensions and pixel samples passed."
