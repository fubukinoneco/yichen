param([string]$ProjectRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path)
$ErrorActionPreference = 'Stop'
$root = Join-Path $ProjectRoot 'runtime/media'
$downloads = Join-Path $ProjectRoot 'artifacts/tool-dependencies/media-20261103'
if (Test-Path -LiteralPath $root) { throw 'Media runtime already exists; refusing to overwrite.' }
New-Item -ItemType Directory -Path $downloads -Force | Out-Null
$assets = @(
    @{ Name='ffmpeg.zip'; Url='https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl-shared.zip'; Hash='86e7d2cc17db00284cc8cfbb942374409e1650462ad560a98b21b34efb34de28' },
    @{ Name='yt-dlp.exe'; Url='https://github.com/yt-dlp/yt-dlp/releases/download/2026.10.26/yt-dlp.exe'; Hash='f5389d3698ecde4ef06f4e6b1ce0294fe9ac1396228c8990b8d3416d6d177a7d' }
)
foreach ($asset in $assets) {
    $file = Join-Path $downloads $asset.Name
    if (-not (Test-Path -LiteralPath $file)) {
        Invoke-WebRequest -Uri $asset.Url -OutFile $file
    }
    if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant() -ne $asset.Hash) {
        throw "Source checksum mismatch: $($asset.Name)"
    }
}
$unpacked = Join-Path $downloads 'ffmpeg-unpacked'
if (-not (Test-Path -LiteralPath $unpacked)) {
    Expand-Archive -LiteralPath (Join-Path $downloads 'ffmpeg.zip') -DestinationPath $unpacked
}
$package = @(Get-ChildItem -LiteralPath $unpacked -Directory)
if ($package.Count -ne 1) { throw 'Unexpected FFmpeg archive layout.' }
New-Item -ItemType Directory -Path $root | Out-Null
foreach ($file in Get-ChildItem -LiteralPath (Join-Path $package[0].FullName 'bin') -File) {
    if ($file.Extension -eq '.dll' -or $file.Name -in @('ffmpeg.exe','ffprobe.exe')) {
        Copy-Item -LiteralPath $file.FullName -Destination $root
    }
}
Copy-Item -LiteralPath (Join-Path $downloads 'yt-dlp.exe') -Destination $root
$notices = Join-Path $root 'notices'
New-Item -ItemType Directory -Path $notices | Out-Null
foreach ($file in Get-ChildItem -LiteralPath $package[0].FullName -File) {
    Copy-Item -LiteralPath $file.FullName -Destination $notices
}
foreach ($name in @('LICENSE','THIRD_PARTY_LICENSES.txt')) {
    Invoke-WebRequest -Uri "https://raw.githubusercontent.com/yt-dlp/yt-dlp/2026.10.26/$name" -OutFile (Join-Path $notices "yt-dlp-$name")
}
$files = [ordered]@{}
foreach ($file in Get-ChildItem -LiteralPath $root -Recurse -File | Sort-Object FullName) {
    $relative = [IO.Path]::GetRelativePath($root, $file.FullName).Replace('\','/')
    $files[$relative] = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
}
$toolRecords = [ordered]@{}
foreach ($name in @('ffmpeg','ffprobe','yt-dlp')) {
    $exe = Join-Path $root "$name.exe"
    $flag = if ($name -eq 'yt-dlp') { '--version' } else { '-version' }
    $output = & $exe $flag
    if ($LASTEXITCODE -ne 0) { throw "Runtime version probe failed: $name" }
    $key = if ($name -eq 'yt-dlp') { 'yt_dlp' } else { $name }
    $toolRecords[$key] = @{ path="$name.exe"; version=@($output)[0]; sha256=$files["$name.exe"] }
}
$manifest = [ordered]@{ schema_version=1; tools=$toolRecords; files=$files; sources=$assets; redistribution_review='Internal development runtime only; review exact binaries and included licenses before release.' }
$manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $root 'manifest.json') -Encoding utf8NoBOM
[pscustomobject]@{ root=$root; files=$files.Count; tools=$toolRecords } | ConvertTo-Json -Depth 4
