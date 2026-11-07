#requires -Version 7.0
param(
    [Parameter(Mandatory = $true)][string[]]$RunRoot,
    [switch]$Apply
)
$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..')).TrimEnd('\', '/')
$runtime = Join-Path $repo 'runtime_state'
$references = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$governanceReferences = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$sources = [Collections.Generic.List[object]]::new()

function Assert-RegularPath([string]$Path, [string]$Boundary) {
    $absolute = [IO.Path]::GetFullPath($Path)
    if (-not $absolute.StartsWith($Boundary + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Test credential metadata escaped its isolated root'
    }
    $cursor = $absolute
    while ($cursor.Length -ge $Boundary.Length) {
        $item = Get-Item -LiteralPath $cursor -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Reparse points are not accepted for credential cleanup' }
        if ($cursor -eq $Boundary) { break }
        $cursor = [IO.Path]::GetDirectoryName($cursor)
    }
}

function Assert-ExactFields($Value, [string[]]$Fields, [string]$Message) {
    if ($Value -isnot [pscustomobject]) { throw $Message }
    $actual = @($Value.PSObject.Properties.Name)
    if ($actual.Count -ne $Fields.Count) { throw $Message }
    foreach ($field in $Fields) {
        if ($actual -cnotcontains $field) { throw $Message }
    }
}

function Test-PositiveSafeInteger($Value) {
    return (($Value -is [long] -or $Value -is [int]) -and $Value -gt 0 -and $Value -le 9007199254740991)
}

foreach ($candidate in $RunRoot) {
    $root = [IO.Path]::GetFullPath($candidate).TrimEnd('\', '/')
    if ([IO.Path]::GetDirectoryName($root) -ne $runtime -or [IO.Path]::GetFileName($root) -notmatch '^packaged-two-peer-\d+-[a-f0-9]{8}$') {
        throw 'Only explicitly named isolated two-peer test roots are accepted'
    }
    Assert-RegularPath $root $runtime
    $reportPath = Join-Path $root 'report.json'
    Assert-RegularPath $reportPath $root
    $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
    if ([IO.Path]::GetFullPath($report.root) -ne $root) { throw 'Test report root binding failed' }
    $governanceEntries = @()
    $matchedGovernancePeers = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    if ($report.PSObject.Properties.Name -ccontains 'test_credential_manifest') {
        $manifest = $report.test_credential_manifest
        Assert-ExactFields $manifest @('schema_version', 'source', 'source_root', 'entries') 'Unexpected test governance credential manifest'
        if (-not (Test-PositiveSafeInteger $manifest.schema_version) -or $manifest.schema_version -ne 1 -or
            $manifest.source -cne 'governance_settings_page.external_core_admins' -or $manifest.source_root -isnot [string] -or
            [IO.Path]::GetFullPath($manifest.source_root).TrimEnd('\', '/') -ne $root -or
            $manifest.entries -isnot [array] -or $manifest.entries.Count -lt 1 -or $manifest.entries.Count -gt 2) {
            throw 'Unexpected test governance credential manifest'
        }
        $seenPeers = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        $seenGovernanceRefs = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        $governanceEntries = @($manifest.entries)
        foreach ($entry in $governanceEntries) {
            Assert-ExactFields $entry @('peer', 'owner_person_id', 'device_id', 'native_principal_id', 'voter_person_id', 'credential_record_id', 'credential_revision') 'Unexpected test governance credential metadata'
            if ($entry.peer -isnot [string] -or $entry.peer -cnotmatch '^[AB]$' -or -not $seenPeers.Add($entry.peer) -or
                $entry.owner_person_id -isnot [string] -or $entry.owner_person_id -cnotmatch '^[a-f0-9]{64}$' -or
                $entry.device_id -isnot [string] -or $entry.device_id -cnotmatch '^[a-f0-9]{32}$' -or
                $entry.native_principal_id -isnot [string] -or $entry.native_principal_id -cnotmatch '^[a-f0-9]{64}$' -or
                $entry.voter_person_id -isnot [string] -or $entry.voter_person_id -cnotmatch '^PID_[0-9A-HJKMNP-TV-Z]{26}$' -or
                $entry.credential_record_id -isnot [string] -or $entry.credential_record_id -cnotmatch '^gcred[a-f0-9]{32}$' -or
                -not (Test-PositiveSafeInteger $entry.credential_revision)) {
                throw 'Unexpected test governance credential metadata'
            }
            if (-not $seenGovernanceRefs.Add("$($entry.credential_record_id).$($entry.credential_revision)")) {
                throw 'Duplicate test governance credential reference'
            }
        }
    }
    if ($Apply) {
        $live = @(Get-CimInstance Win32_Process | Where-Object {
            $_.Name -in @('yichen.exe', 'yichen-desktop.exe', 'postgres.exe', 'beichen-sidecar.exe') -and $_.CommandLine -and $_.CommandLine.Contains($root)
        })
        if ($live.Count) { throw 'The isolated test still has running processes; nothing deleted' }
    }
    foreach ($peer in @('A', 'B')) {
        $identities = Join-Path $root "$peer/identities"
        if (-not (Test-Path -LiteralPath $identities)) { continue }
        Assert-RegularPath $identities $root
        $validPeer = $false
        foreach ($directory in Get-ChildItem -LiteralPath $identities -Directory) {
            if ($directory.Name -notmatch '^[a-f0-9]{64}$') { continue }
            $devicePath = Join-Path $directory.FullName 'current.ydevice'
            if (-not (Test-Path -LiteralPath $devicePath)) { continue }
            Assert-RegularPath $devicePath $root
            $device = Get-Content -LiteralPath $devicePath -Raw | ConvertFrom-Json
            if ($device.registration_version -ne 1 -or $device.secret_reference -notmatch '^device\.[a-f0-9]{32}$') { throw 'Unexpected test device metadata' }
            $encoded = $device.license.Replace('-', '+').Replace('_', '/')
            $encoded = $encoded.PadRight($encoded.Length + ((4 - $encoded.Length % 4) % 4), '=')
            $license = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($encoded)) | ConvertFrom-Json
            if ($license.claims.person_id -ne $directory.Name -or $license.claims.device_name -ne "Test Device $peer" -or $device.secret_reference -ne "device.$($license.claims.device_id)") {
                throw 'Not an automation-owned synthetic device; nothing deleted'
            }
            $validPeer = $true
            if ($references.Add($device.secret_reference)) { $sources.Add(@{ root = $root; reference = $device.secret_reference }) }
            foreach ($entry in $governanceEntries | Where-Object peer -CEQ $peer) {
                if ($entry.owner_person_id -cne $directory.Name -or $entry.device_id -cne $license.claims.device_id) { continue }
                $principalBytes = [Text.Encoding]::UTF8.GetBytes("yichen.native-device-principal.v1`0$($directory.Name)`0$($license.claims.device_id)")
                $nativePrincipal = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($principalBytes)).ToLowerInvariant()
                if ($entry.native_principal_id -cne $nativePrincipal -or -not $matchedGovernancePeers.Add($peer)) {
                    throw 'Test governance credential owner binding failed'
                }
                # Only exact public records observed through the authenticated native settings route are eligible.
                $governanceRef = "beichengovernance.$($entry.credential_record_id).$($entry.credential_revision)"
                $null = $governanceReferences.Add($governanceRef)
                if ($references.Add($governanceRef)) { $sources.Add(@{ root = $root; reference = $governanceRef }) }
            }
            $tlsPath = Join-Path $directory.FullName 'interconnect/personal-tls.json'
            if (Test-Path -LiteralPath $tlsPath) {
                Assert-RegularPath $tlsPath $root
                $tls = Get-Content -LiteralPath $tlsPath -Raw | ConvertFrom-Json
                $certificate = $tls.certificate_der_base64.Replace('-', '+').Replace('_', '/')
                $certificate = $certificate.PadRight($certificate.Length + ((4 - $certificate.Length % 4) % 4), '=')
                $fingerprint = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Convert]::FromBase64String($certificate))).ToLowerInvariant()
                if ($tls.schema_version -ne 1 -or $tls.owner_person_id -ne $directory.Name -or $tls.device_id -ne $license.claims.device_id -or $tls.protected_secret_ref -ne "interconnecttls.$fingerprint") { throw 'Unexpected test TLS metadata' }
                if ($references.Add($tls.protected_secret_ref)) { $sources.Add(@{ root = $root; reference = $tls.protected_secret_ref }) }
            }
            foreach ($slot in @('workspaces-a.json', 'workspaces-b.json')) {
                $slotPath = Join-Path $directory.FullName "interconnect/$slot"
                if (-not (Test-Path -LiteralPath $slotPath)) { continue }
                Assert-RegularPath $slotPath $root
                $connections = Get-Content -LiteralPath $slotPath -Raw | ConvertFrom-Json
                if ($connections.schema_version -ne 1 -or $connections.owner_person_id -ne $directory.Name) { throw 'Unexpected test connection owner' }
                foreach ($connection in $connections.connections) {
                    if ($connection.kind -ne 'server') { continue }
                    if ($connection.workspace_id -notmatch '^[a-f0-9]{32}$') { throw 'Unexpected test server workspace' }
                    foreach ($selector in @($connection.application_id, $connection.member_card.claims.member_id)) {
                    if (-not $selector) { continue }
                    if ($selector -notmatch '^[a-f0-9]{32}$') { throw 'Unexpected test account grant selector' }
                    $hashInput = [IO.MemoryStream]::new()
                    try {
                        $domain = [Text.Encoding]::UTF8.GetBytes("yichen.server.account.credential.v1`0")
                        $hashInput.Write($domain)
                        foreach ($field in @($directory.Name, $license.claims.device_id, $connection.workspace_id, $selector)) {
                            $bytes = [Text.Encoding]::UTF8.GetBytes($field)
                            $length = [BitConverter]::GetBytes([uint64]$bytes.Length)
                            if (-not [BitConverter]::IsLittleEndian) { [Array]::Reverse($length) }
                            $hashInput.Write($length)
                            $hashInput.Write($bytes)
                        }
                        $accountRef = 'serveraccount.' + [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($hashInput.ToArray())).ToLowerInvariant()
                    } finally { $hashInput.Dispose() }
                    if ($references.Add($accountRef)) { $sources.Add(@{ root = $root; reference = $accountRef }) }
                    }
                }
            }
        }
        $descriptorPath = Join-Path $root "$peer/servers/primary/server-runtime.json"
        if ($validPeer -and (Test-Path -LiteralPath $descriptorPath)) {
            Assert-RegularPath $descriptorPath $root
            $descriptor = Get-Content -LiteralPath $descriptorPath -Raw | ConvertFrom-Json
            if ($descriptor.protected_secret_ref -notmatch '^serverruntime\.[a-f0-9]{32}$' -or $descriptor.protected_secret_ref -ne "serverruntime.$($descriptor.credential_id)") { throw 'Unexpected test server credential metadata' }
            if ($references.Add($descriptor.protected_secret_ref)) { $sources.Add(@{ root = $root; reference = $descriptor.protected_secret_ref }) }
        }
    }
    if ($matchedGovernancePeers.Count -ne $governanceEntries.Count) { throw 'Unmatched test governance credential metadata' }
}

if ($Apply) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class YichenRetiredTestCredentialCleanup {
    [DllImport("Advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CredDeleteW(string targetName, uint type, uint flags);
    public static bool Delete(string reference) {
        if (CredDeleteW(reference + ".yichen.protected.secret.v1", 1, 0)) return true;
        int code = Marshal.GetLastWin32Error();
        if (code == 1168) return false;
        throw new System.ComponentModel.Win32Exception(code);
    }
}
'@
}
$deleted = 0
$missing = 0
foreach ($source in $sources) {
    if ($Apply) {
        if ([YichenRetiredTestCredentialCleanup]::Delete($source.reference)) { $deleted++ } else { $missing++ }
    }
}
[ordered]@{
    scope = 'Explicit retired synthetic test roots only; public reference metadata, no secret reads'
    apply = [bool]$Apply
    candidate_count = $references.Count
    governance_candidate_count = $governanceReferences.Count
    deleted_count = $deleted
    already_missing_count = $missing
} | ConvertTo-Json -Compress
