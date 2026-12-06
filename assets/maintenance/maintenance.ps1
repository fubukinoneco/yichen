param([Parameter(Mandatory=$true)][ValidateSet('check-deps','update-deps','update-online','update-offline','github-login','repair-online')][string]$Operation,
      [switch]$ResolveOnly, [string]$OfflineFolder)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$consoleEncoding = [Console]::OutputEncoding

function Write-ConsoleMessage([string]$MessageJson) {
    Write-Host (ConvertFrom-Json -InputObject $MessageJson)
}

function Assert-PlainPath([string]$Path, [bool]$Directory) {
    $item = Get-Item -LiteralPath $Path -Force
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or $item.PSIsContainer -ne $Directory) {
        throw 'maintenance.launcher.unsafe_path'
    }
    $parent = if ($Directory) { $item.Parent } else { $item.Directory }
    while ($null -ne $parent) {
        if (($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'maintenance.launcher.unsafe_path' }
        $parent = $parent.Parent
    }
}

function Read-Record([string]$Path, [long]$Maximum) {
    Assert-PlainPath $Path $false
    if ((Get-Item -LiteralPath $Path).Length -gt $Maximum) { throw 'maintenance.launcher.record_too_large' }
    Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json
}

function Get-StreamSha256([IO.Stream]$Stream) {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try { ([BitConverter]::ToString($algorithm.ComputeHash($Stream))).Replace('-','').ToLowerInvariant() }
    finally { $algorithm.Dispose() }
}

function Test-RequiresWindows11([string]$Version) {
    if ($Version -cnotmatch '\A((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?\z') {
        throw 'maintenance.launcher.version_invalid'
    }
    $core = $null
    if (-not [version]::TryParse($Matches[1], [ref]$core)) { throw 'maintenance.launcher.version_invalid' }
    return $core -ge [version]'0.2.1'
}

try {
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    if (-not $ResolveOnly) {
        if ($Operation -eq 'update-deps') {
            Write-ConsoleMessage '"\u4f9d\u8d56\u51c6\u5907 / Dependency preparation"'
            Write-ConsoleMessage '"\u5148\u6838\u5bf9\u672c\u7248\u672c\u4f9d\u8d56\u6e05\u5355\uff1b\u5141\u8bb8\u5b89\u88c5\u65f6\u624d\u8bf7\u6c42\u786e\u8ba4\u3002\u4e0d\u66f4\u6539\u9a71\u52a8\u6216\u7cfb\u7edf Python\u3002 / The release dependency list is checked before installation consent. Drivers and system Python are not changed."'
        } elseif ($Operation -in @('update-online', 'update-offline')) {
            Write-ConsoleMessage '"\u7a0b\u5e8f\u5347\u7ea7 / Program update"'
            Write-ConsoleMessage '"\u5148\u53d6\u5f97\u5e76\u6821\u9a8c\u5b8c\u6574\u66f4\u65b0\u5305\uff0c\u518d\u8bf7\u6c42\u5b89\u88c5\u786e\u8ba4\uff1b\u4e0b\u8f7d\u5b8c\u6210\u4e0d\u4ee3\u8868\u5df2\u7ecf\u5347\u7ea7\u3002 / The complete update is obtained and verified before installation consent. A completed download does not mean the update is installed."'
        } elseif ($Operation -eq 'repair-online') {
            Write-ConsoleMessage '"\u540c\u6784\u5efa\u7a0b\u5e8f\u4fee\u590d / Same-build program repair"'
        }
    }
    $entryRoot = [IO.Path]::GetFullPath($PSScriptRoot)
    Assert-PlainPath $entryRoot $true
    $root = $entryRoot
    $slotEntry = $false
    if ($Operation -eq 'repair-online') {
        # Historical base launchers are immutable. Their updated slot can
        # supply its own sealed BAT, but only if the selector still owns it.
        $directory = Get-Item -LiteralPath $entryRoot
        $parent = $directory.Parent
        if ($null -ne $parent -and $null -ne $parent.Parent -and
            (($parent.Name -ceq '.r' -and $directory.Name -cmatch '^[0-9a-f]{16}$') -or
             ($parent.Name -ceq 'releases' -and $directory.Name -cmatch '^[0-9a-f]{64}$'))) {
            $slotEntry = $true
            $root = $parent.Parent.FullName
        }
    }
    $resource = $root
    $activePath = Join-Path $root 'active-release.json'
    $active = $null
    if (Test-Path -LiteralPath $activePath) {
        $active = Read-Record $activePath 16384
        $fields = @('schema_version','installation_root','data_root','base_build_id','active_build_id','previous_build_id','session_id')
        $names = @($active.PSObject.Properties.Name)
        if ($names.Count -ne $fields.Count -or @($fields | Where-Object { $_ -cnotin $names }).Count -ne 0 -or
            ($active.schema_version -isnot [int] -and $active.schema_version -isnot [long]) -or
            $active.schema_version -notin @(1, 2) -or $active.base_build_id -cnotmatch '^[0-9a-f]{64}$' -or
            $active.session_id -cnotmatch '^[0-9a-f]{64}$') { throw 'maintenance.launcher.activation_invalid' }
        if ($null -ne $active.previous_build_id -and
            ($active.previous_build_id -cnotmatch '^[0-9a-f]{64}$' -or $null -eq $active.active_build_id -or
             $active.previous_build_id -ceq $active.active_build_id)) { throw 'maintenance.launcher.activation_invalid' }
        $boundRoot = ([string]$active.installation_root) -replace '^\\\\\?\\', ''
        if (-not [string]::Equals($root.TrimEnd('\'), $boundRoot.TrimEnd('\'), [StringComparison]::OrdinalIgnoreCase)) {
            throw 'maintenance.launcher.installation_mismatch'
        }
        $base = Read-Record (Join-Path $root 'yichen-release-manifest.json') 67108864
        if ($base.build_id -cne $active.base_build_id) { throw 'maintenance.launcher.base_changed' }
        if ($null -ne $active.active_build_id) {
            if ($active.active_build_id -cnotmatch '^[0-9a-f]{64}$') { throw 'maintenance.launcher.activation_invalid' }
            $resource = if ($active.schema_version -eq 2) {
                Join-Path (Join-Path $root '.r') $active.active_build_id.Substring(0, 16)
            } else {
                Join-Path (Join-Path $root 'releases') $active.active_build_id
            }
        }
    } elseif ((Test-Path -LiteralPath (Join-Path $root 'releases')) -or
              (Test-Path -LiteralPath (Join-Path $root '.r')) -or
              (Test-Path -LiteralPath (Join-Path $root 'active-release.next.json'))) {
        throw 'maintenance.launcher.activation_required'
    }
    if ($slotEntry -and -not [string]::Equals($entryRoot, $resource, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'maintenance.launcher.repair_requires_active_slot'
    }
    Assert-PlainPath $resource $true
    $manifest = Read-Record (Join-Path $resource 'yichen-release-manifest.json') 67108864
    if ($null -ne $active) {
        $expected = if ($null -eq $active.active_build_id) { $active.base_build_id } else { $active.active_build_id }
        if ($manifest.build_id -cne $expected -or $manifest.activation.startup_protocol -ne $active.schema_version) {
            throw 'maintenance.launcher.active_changed'
        }
    }
    $relative = 'runtime/maintenance/yichen-updater.exe'
    $records = @($manifest.program_files | Where-Object { $_.path -ceq $relative })
    if ($records.Count -ne 1) { throw 'maintenance.launcher.helper_not_sealed' }
    $helper = Join-Path $resource $relative
    Assert-PlainPath $helper $false
    $stageRequired = $Operation -in @('update-online', 'update-offline', 'repair-online')
    $source = [IO.File]::OpenRead($helper)
    try {
        if ($source.Length -ne $records[0].size_bytes -or
            (Get-StreamSha256 $source) -cne $records[0].sha256) {
            throw 'maintenance.launcher.helper_changed'
        }
        # Refuse before creating the detached console copy or a failure receipt.
        # Probe only with a verified helper from the Windows 11 release line.
        if (-not $ResolveOnly -and $stageRequired -and
            $manifest.PSObject.Properties.Name -ccontains 'version' -and (Test-RequiresWindows11 $manifest.version)) {
            $platformResult = @(& $helper check-install-platform)
            if ($LASTEXITCODE -ne 0) { exit 2 }
            if ($platformResult.Count -ne 1 -or $platformResult[0] -cne 'maintenance.platform.windows_11_x64_supported') {
                throw 'maintenance.platform.windows_11_x64_detection_unavailable'
            }
        }
    } finally { $source.Dispose() }
    if ($ResolveOnly) { Write-Output $helper; exit 0 }
    if (($Operation -eq 'update-offline') -ne (-not [string]::IsNullOrWhiteSpace($OfflineFolder))) {
        throw 'maintenance.launcher.offline_folder_required_only_for_offline_update'
    }
    if ($stageRequired) {
        function Get-ScopeKey([string]$Path) {
            if ($Path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) { $Path = '\\' + $Path.Substring(8) }
            elseif ($Path.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) { $Path = $Path.Substring(4) }
            return [IO.Path]::GetFullPath($Path).TrimEnd('\')
        }
        $arguments = @($Operation, $root)
        if ($Operation -eq 'update-offline') {
            if ($OfflineFolder -notmatch '^(?:[A-Za-z]:[\\/]|\\\\)') { throw 'maintenance.launcher.offline_folder_absolute_required' }
            $offline = [IO.Path]::GetFullPath($OfflineFolder)
            Assert-PlainPath $offline $true
            $trimmed = $offline.TrimEnd('\')
            $arguments += if ($trimmed.Length -lt [IO.Path]::GetPathRoot($offline).Length) { $offline } else { $trimmed }
        }
        $temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
        Assert-PlainPath $temp $true
        $data = if ($null -ne $active) { [string]$active.data_root } else { Join-Path $root 'data' }
        $tempKey = Get-ScopeKey $temp
        foreach ($boundary in @($root, $data)) {
            $key = Get-ScopeKey $boundary
            if ($tempKey.Equals($key, [StringComparison]::OrdinalIgnoreCase) -or
                $tempKey.StartsWith($key + '\', [StringComparison]::OrdinalIgnoreCase)) {
                throw 'maintenance.launcher.independent_temp_required'
            }
        }
        $stage = Join-Path $temp ('yc-up-' + [Guid]::NewGuid().ToString('N'))
        $created = New-Item -Path $stage -ItemType Directory
        Assert-PlainPath $stage $true
        if ((Get-ScopeKey $created.FullName) -cne (Get-ScopeKey $stage)) { throw 'maintenance.launcher.staging_path_changed' }
        $independent = Join-Path $stage 'yichen-updater.exe'
        $result = 2
        $state = 'launch_failed'
        try {
            $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
            try { $owner = $identity.User } finally { $identity.Dispose() }
            $acl = [Security.AccessControl.DirectorySecurity]::new()
            $acl.SetAccessRuleProtection($true, $false)
            $inherit = [Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [Security.AccessControl.InheritanceFlags]::ObjectInherit
            $acl.SetAccessRule([Security.AccessControl.FileSystemAccessRule]::new($owner,
                [Security.AccessControl.FileSystemRights]::FullControl, $inherit,
                [Security.AccessControl.PropagationFlags]::None, [Security.AccessControl.AccessControlType]::Allow))
            if ($PSVersionTable.PSEdition -eq 'Desktop') { [IO.Directory]::SetAccessControl($stage, $acl) }
            else { Set-Acl -LiteralPath $stage -AclObject $acl }
            [IO.File]::Copy($helper, $independent, $false)
            Assert-PlainPath $independent $false
            $snapshot = Get-Item -LiteralPath $independent
            $pinned = [IO.File]::OpenRead($independent)
            try {
                $algorithm = [Security.Cryptography.SHA256]::Create()
                try { $digest = ([BitConverter]::ToString($algorithm.ComputeHash($pinned))).Replace('-','').ToLowerInvariant() }
                finally { $algorithm.Dispose() }
                if ($pinned.Length -ne $records[0].size_bytes -or $digest -cne $records[0].sha256) {
                    throw 'maintenance.launcher.staged_helper_changed'
                }
                # The console helper waits here while its staged executable remains read-only.
                Push-Location -LiteralPath $stage
                try {
                    & $independent @arguments
                    $result = $LASTEXITCODE
                    $state = 'helper_exit'
                } finally { Pop-Location }
            } finally { $pinned.Dispose() }
        } finally {
            if ($state -eq 'helper_exit' -and ($result -eq 0 -or ($Operation -eq 'repair-online' -and $result -eq 3))) {
                try {
                    Assert-PlainPath $independent $false
                    $current = Get-Item -LiteralPath $independent
                    if ($current.Length -ne $snapshot.Length -or $current.CreationTimeUtc -ne $snapshot.CreationTimeUtc -or
                        $current.LastWriteTimeUtc -ne $snapshot.LastWriteTimeUtc) { throw 'maintenance.launcher.staged_helper_changed' }
                    [IO.File]::Delete($independent)
                    [IO.Directory]::Delete($stage, $false)
                } catch { [Console]::Error.WriteLine('maintenance.launcher.staging_cleanup_incomplete') }
            } else {
                try {
                    Assert-PlainPath $stage $true
                    $receipt = @{ schema_version = 1; operation = $Operation; state = $state; exit_code = $result } | ConvertTo-Json -Compress
                    $output = [IO.File]::Open((Join-Path $stage 'failure.json'), [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
                    try {
                        $bytes = [Text.Encoding]::UTF8.GetBytes($receipt)
                        $output.Write($bytes, 0, $bytes.Length)
                    } finally { $output.Dispose() }
                    [Console]::Error.WriteLine('maintenance.launcher.failure_receipt: ' + $stage)
                } catch { [Console]::Error.WriteLine('maintenance.launcher.failure_receipt_unavailable') }
            }
        }
    } else {
        & $helper $Operation $root
        $result = $LASTEXITCODE
    }
    if (($Operation -eq 'update-online' -and $result -ne 0) -or ($Operation -eq 'repair-online' -and $result -notin @(0, 3))) {
        Write-ConsoleMessage '"\u4ec5\u5f53\u9519\u8bef\u63d0\u793a\u9700\u8981\u6388\u6743\u65f6\uff0c\u5728\u5b89\u88c5\u76ee\u5f55\u8fd0\u884c\u4ee5\u4e0b\u547d\u4ee4\uff1b\u5176\u4ed6\u9519\u8bef\u4e0d\u80fd\u9760\u91cd\u65b0\u6388\u6743\u89e3\u51b3\u3002 / Only for an authorization error, run the following command from the installation directory; reauthorization does not fix other errors."'
        Write-Host 'powershell -NoProfile -File .\maintenance.ps1 -Operation github-login'
    }
    if ($result -ne 0 -and -not $ResolveOnly -and -not ($Operation -eq 'repair-online' -and $result -eq 3)) {
        Write-ConsoleMessage '"\u64cd\u4f5c\u672a\u6b63\u5e38\u5b8c\u6210\uff0c\u8bf7\u4fdd\u7559\u4e0a\u65b9\u9519\u8bef\u7801\u3002\u5347\u7ea7\u7ed3\u679c\u672a\u77e5\u65f6\uff0c\u5148\u6838\u5bf9\u5f53\u524d\u7248\u672c\uff0c\u4e0d\u8981\u76f2\u76ee\u91cd\u590d\u6267\u884c\u3002 / The operation did not complete normally. Keep the error code above. If an update outcome is unknown, check the current version before retrying."'
        Write-Host ('Exit code / ' + $result)
    }
    exit $result
} catch {
    if (-not $ResolveOnly) {
        Write-ConsoleMessage '"\u7ef4\u62a4\u64cd\u4f5c\u5931\u8d25\uff0c\u8bf7\u4fdd\u7559\u4ee5\u4e0b\u539f\u59cb\u9519\u8bef\uff1b\u4e0d\u8981\u4fee\u6539\u7a0b\u5e8f\u6821\u9a8c\u6587\u4ef6\u6216\u4f9d\u8d56\u6e05\u5355\u7ed5\u8fc7\u68c0\u67e5\u3002 / Maintenance failed. Keep the original error below; do not edit integrity records or dependency lists to bypass checks."'
        if ($Operation -eq 'repair-online') {
            Write-ConsoleMessage '"\u5982\u679c\u5728\u7ebf\u4fee\u590d\u65e0\u6cd5\u542f\u52a8\uff0c\u8bf7\u4f7f\u7528\u5b8c\u5168\u76f8\u540c\u6784\u5efa\u7684\u5b89\u88c5\u5305\u4fee\u590d\u3002 / If online repair cannot start, use the installer bundle for the exact same build."'
        }
    }
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 2
} finally {
    if (-not $ResolveOnly -and $Operation -in @('update-deps', 'update-online', 'repair-online')) {
        Write-ConsoleMessage '"\u4ece BAT \u542f\u52a8\u65f6\uff0c\u6309\u4efb\u610f\u952e\u5173\u95ed\u6b64\u7a97\u53e3\u3002 / When launched from the BAT, press any key to close this window."'
    }
    [Console]::OutputEncoding = $consoleEncoding
}
