#requires -Version 7.0
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'retire-memory-keys-20261105.ps1')
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..')).TrimEnd('\', '/')
function New-MemoryKeyFixture {
    $owner = 'a' * 64; $device = 'b' * 32; $workspace = 'c' * 32; $id = 'gcred' + ('d' * 32)
    $root = Join-Path $repo '.validation/beichen-live-20261104-mem02'; $data = Join-Path $root 'data'
    $exe = Join-Path $repo '.validation/t13/outputs/05-fresh/installed-baseline/yichen.exe'
    $principal = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes("yichen.native-device-principal.v1`0$owner`0$device"))).ToLowerInvariant()
    [pscustomobject]@{ kind = 'isolated_live_acceptance_20261104'; initial_data_empty = $true; status = 'naturally_exited'; normal_exit_observed = $true
        executable = $exe; paths = [pscustomobject]@{ root = $root; data = $data; installation = [IO.Path]::GetDirectoryName($exe) }
        identity = [pscustomobject]@{ person_id = $owner; device_id = $device; personal_workspace_id = $workspace; session_kind = 'formal_device' }
        process = [pscustomobject]@{ pid = 123; executable = $exe; exit = [pscustomobject]@{ code = 0; signal = $null } }
        output_completion = [pscustomobject]@{ complete = $true; child_exit = [pscustomobject]@{ code = 0; signal = $null }; first_failure = $null }
        commands = @([pscustomobject]@{ command = 'identity.create'; outcome = 'succeeded' }, [pscustomobject]@{ command = 'identity.confirm_backup'; outcome = 'succeeded' })
        stages = @([pscustomobject]@{ stage = 'public-keys'; outcome = 'succeeded' })
        owner_governance_commands = @([pscustomobject]@{ command = 'governance_settings_page'; outcome = 'succeeded' })
        public_credential_refs = [pscustomobject]@{ kind = 'isolated_public_credential_ownership'; complete = $true; credential_values_read = $false; business_writes_dispatched = 0
            binding = [pscustomobject]@{ data_root = $data; person_id = $owner; device_id = $device; personal_workspace_id = $workspace; session_kind = 'formal_device' }
            entries = @([pscustomobject]@{ credential_record_id = $id; credential_revision = 1; protected_secret_ref = "beichengovernance.$id.1"
                identity_person_id = $principal; status = 'active'; credential_state = 'ready' }) }
    }
}
$results = [Collections.Generic.List[object]]::new()
function Check-MemoryKeyFixture([string]$Name, [scriptblock]$Change, [bool]$Allowed = $false) {
    $fixture = New-MemoryKeyFixture
    $accepted = $false
    try { & $Change $fixture; $binding = Assert-MemoryKeyReport $fixture 'mem02' $repo; $accepted = $binding.entries.Count -eq 2 } catch {}
    $results.Add([ordered]@{ name = $Name; passed = $accepted -eq $Allowed })
}
Check-MemoryKeyFixture 'exact normal public capture yields only two references' {} $true
Check-MemoryKeyFixture 'live process blocked' { param($r) $r.normal_exit_observed = $false }
Check-MemoryKeyFixture 'incomplete output blocked' { param($r) $r.output_completion.complete = $false }
Check-MemoryKeyFixture 'failed exit blocked' { param($r) $r.process.exit.code = 1 }
Check-MemoryKeyFixture 'wrong root blocked' { param($r) $r.paths.root = 'A:/YiChen' }
Check-MemoryKeyFixture 'wrong executable blocked' { param($r) $r.process.executable = 'A:/YiChen/yichen.exe' }
Check-MemoryKeyFixture 'nonfresh identity blocked' { param($r) $r.initial_data_empty = $false }
Check-MemoryKeyFixture 'formal owner blocked' { param($r) $r.identity.person_id = '49bf9db8eb792266b3d5ff6046933f85259319706cdfba4e3d0dc035209c3c30' }
Check-MemoryKeyFixture 'another principal blocked' { param($r) $r.public_credential_refs.entries[0].identity_person_id = 'e' * 64 }
Check-MemoryKeyFixture 'unbound ref blocked' { param($r) $r.public_credential_refs.entries[0].protected_secret_ref = 'postgres.runtime' }
Check-MemoryKeyFixture 'invalid revision blocked' { param($r) $r.public_credential_refs.entries[0].credential_revision = -1 }
Check-MemoryKeyFixture 'uncaptured key blocked' { param($r) $r.public_credential_refs.complete = $false }
Check-MemoryKeyFixture 'cross-workspace capture blocked' { param($r) $r.public_credential_refs.binding.personal_workspace_id = 'f' * 32 }
Check-MemoryKeyFixture 'unclosed prior process blocked' { param($r) $r | Add-Member -NotePropertyName process_history -NotePropertyValue @([pscustomobject]@{ executable = $r.executable; exit = [pscustomobject]@{ code = 1; signal = $null } }) }
$receipt = [ordered]@{ kind = 'memory_retirement_pure_contracts'; credential_api_calls = 0; credential_values_read = $false
    passed = @($results | Where-Object passed).Count; failed = @($results | Where-Object { -not $_.passed }).Count; tests = $results.ToArray() }
$directory = Join-Path $repo ('.validation/memory-key-tests-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $directory
$null = & (Get-MemoryKeySupport) { param($P, $V) Write-RetirementNewJson $P $V } (Join-Path $directory 'receipt.json') $receipt
$receipt | ConvertTo-Json -Depth 8
if ($receipt.failed -gt 0) { exit 1 }
