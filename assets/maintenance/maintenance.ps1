param([Parameter(Mandatory=$true)][ValidateSet('check-deps','update-deps','update-online','update-offline','github-login')][string]$Operation,
      [switch]$ResolveOnly, [string]$OfflineFolder)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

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

function Get-Sha256([string]$Path) {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($Path)
    try { ([BitConverter]::ToString($algorithm.ComputeHash($stream))).Replace('-','').ToLowerInvariant() }
    finally { $stream.Dispose(); $algorithm.Dispose() }
}

try {
    $root = [IO.Path]::GetFullPath($PSScriptRoot)
    Assert-PlainPath $root $true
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
    if ((Get-Item -LiteralPath $helper).Length -ne $records[0].size_bytes -or
        (Get-Sha256 $helper) -cne $records[0].sha256) {
        throw 'maintenance.launcher.helper_changed'
    }
    if ($ResolveOnly) { Write-Output $helper; exit 0 }
    if (($Operation -eq 'update-offline') -ne (-not [string]::IsNullOrWhiteSpace($OfflineFolder))) {
        throw 'maintenance.launcher.offline_folder_required_only_for_offline_update'
    }
    if ($Operation -in @('update-online', 'update-offline')) {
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
            if ($state -eq 'helper_exit' -and $result -eq 0) {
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
    if ($Operation -eq 'update-online' -and $result -ne 0) {
        Write-Host 'If authorization is required, run: powershell -NoProfile -File .\maintenance.ps1 -Operation github-login'
    }
    exit $result
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 2
}
