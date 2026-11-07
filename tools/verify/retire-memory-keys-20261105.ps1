#requires -Version 7.0
[CmdletBinding()]
param([ValidateSet('mem02', 'mem03')][string]$Run, [switch]$Plan, [switch]$Execute, [string]$ExpectedManifestSha256)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-MemoryKeySupport {
    if (-not (Get-Variable MemoryKeySupport -Scope Script -ErrorAction SilentlyContinue)) {
        $script:MemoryKeySupport = New-Module -ArgumentList (Join-Path $PSScriptRoot 'retire-test-keys.ps1') -ScriptBlock {
            param($Path)
            . $Path
        }
    }
    $script:MemoryKeySupport
}

function Memory-KeyPath([string]$Path) {
    & (Get-MemoryKeySupport) { param($P) Get-RetirementPathKey $P } $Path
}

function Assert-MemoryKeyReport($Report, [string]$Run, [string]$Repo) {
    if ($Run -cnotin @('mem02', 'mem03')) { throw 'memory_keys.fixed_run_required' }
    $root = Join-Path $Repo ".validation/beichen-live-20261104-$Run"
    $exe = Join-Path $Repo '.validation/t13/outputs/05-fresh/installed-baseline/yichen.exe'
    if ($Report.kind -cne 'isolated_live_acceptance_20261104' -or $Report.initial_data_empty -ne $true -or
        $Report.status -cnotin @('naturally_exited', 'naturally_exited_with_hold') -or $Report.normal_exit_observed -ne $true -or
        $Report.process.exit.code -ne 0 -or $null -ne $Report.process.exit.signal -or $Report.output_completion.complete -ne $true -or
        $Report.output_completion.child_exit.code -ne 0 -or $null -ne $Report.output_completion.child_exit.signal -or
        $null -ne $Report.output_completion.first_failure -or
        (Memory-KeyPath $Report.paths.root) -cne (Memory-KeyPath $root) -or
        (Memory-KeyPath $Report.paths.data) -cne (Memory-KeyPath (Join-Path $root 'data')) -or
        (Memory-KeyPath $Report.executable) -cne (Memory-KeyPath $exe) -or
        (Memory-KeyPath $Report.process.executable) -cne (Memory-KeyPath $exe) -or
        (Memory-KeyPath $Report.paths.installation) -cne (Memory-KeyPath ([IO.Path]::GetDirectoryName($exe))) -or
        @($Report.commands | Where-Object { $_.command -ceq 'identity.create' -and $_.outcome -ceq 'succeeded' }).Count -ne 1 -or
        @($Report.commands | Where-Object { $_.command -ceq 'identity.confirm_backup' -and $_.outcome -ceq 'succeeded' }).Count -ne 1) {
        throw 'memory_keys.original_normal_lifecycle_required'
    }
    if (@($Report.PSObject.Properties.Name) -ccontains 'process_history') {
        foreach ($process in $Report.process_history) {
            if ($process.exit.code -ne 0 -or $null -ne $process.exit.signal -or
                (Memory-KeyPath $process.executable) -cne (Memory-KeyPath $exe)) { throw 'memory_keys.original_process_history_not_closed' }
        }
    }
    $identity = $Report.identity
    if ($identity.session_kind -cne 'formal_device' -or $identity.person_id -cnotmatch '^[a-f0-9]{64}$' -or
        $identity.device_id -cnotmatch '^[a-f0-9]{32}$' -or $identity.personal_workspace_id -cnotmatch '^[a-f0-9]{32}$' -or
        $identity.person_id -ceq '49bf9db8eb792266b3d5ff6046933f85259319706cdfba4e3d0dc035209c3c30') {
        throw 'memory_keys.new_normal_identity_required'
    }
    $capture = $Report.public_credential_refs
    if ($capture.kind -cne 'isolated_public_credential_ownership' -or $capture.complete -ne $true -or
        $capture.credential_values_read -ne $false -or $capture.business_writes_dispatched -ne 0 -or @($capture.entries).Count -ne 1 -or
        (Memory-KeyPath $capture.binding.data_root) -cne (Memory-KeyPath $Report.paths.data) -or
        @($Report.stages | Where-Object { $_.stage -ceq 'public-keys' -and $_.outcome -ceq 'succeeded' }).Count -ne 1 -or
        @($Report.owner_governance_commands | Where-Object { $_.command -ceq 'governance_settings_page' -and $_.outcome -ceq 'succeeded' }).Count -lt 1) {
        throw 'memory_keys.normal_public_capture_required'
    }
    foreach ($key in @('person_id', 'device_id', 'personal_workspace_id', 'session_kind')) {
        if ($capture.binding.$key -cne $identity.$key) { throw 'memory_keys.public_capture_owner_changed' }
    }
    $principal = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes("yichen.native-device-principal.v1`0$($identity.person_id)`0$($identity.device_id)"))).ToLowerInvariant()
    $entry = $capture.entries[0]
    if ($entry.identity_person_id -cne $principal -or $entry.credential_record_id -cnotmatch '^gcred[a-f0-9]{32}$' -or
        ($entry.credential_revision -isnot [long] -and $entry.credential_revision -isnot [int]) -or
        $entry.credential_revision -le 0 -or $entry.status -cne 'active' -or $entry.credential_state -cne 'ready' -or
        $entry.protected_secret_ref -cne "beichengovernance.$($entry.credential_record_id).$($entry.credential_revision)") {
        throw 'memory_keys.public_governance_binding_invalid'
    }
    [ordered]@{ root = $root; data = $Report.paths.data; executable = $exe; identity = $identity; native_principal_id = $principal
        entries = @(
            [ordered]@{ run_id = "$($Run)_device"; protected_secret_ref = "device.$($identity.device_id)"; target_name = "device.$($identity.device_id).yichen.protected.secret.v1"; credential_type = 1; data_root = $Report.paths.data; executable = $exe },
            [ordered]@{ run_id = "$($Run)_governance"; protected_secret_ref = $entry.protected_secret_ref; target_name = "$($entry.protected_secret_ref).yichen.protected.secret.v1"; credential_type = 1; data_root = $Report.paths.data; executable = $exe }) }
}

function Get-MemoryKeyBinding([string]$Run, [string]$Repo) {
    $root = Join-Path $Repo ".validation/beichen-live-20261104-$Run"
    $source = & (Get-MemoryKeySupport) { param($P, $B) Read-RetirementPublicJson $P $B } (Join-Path $root 'report.json') $Repo
    $binding = Assert-MemoryKeyReport $source.value $Run $Repo
    $wirePath = Join-Path $binding.data "identities/$($binding.identity.person_id)/current.ydevice"
    $wire = & (Get-MemoryKeySupport) { param($P, $B) Read-RetirementPublicJson $P $B } $wirePath $Repo
    $encoded = $wire.value.license.Replace('-', '+').Replace('_', '/')
    $encoded = $encoded.PadRight($encoded.Length + ((4 - $encoded.Length % 4) % 4), '=')
    $license = [Text.UTF8Encoding]::new($false, $true).GetString([Convert]::FromBase64String($encoded)) | ConvertFrom-Json
    if ($wire.value.registration_version -ne 1 -or $wire.value.secret_reference -cne "device.$($binding.identity.device_id)" -or
        $license.claims.person_id -cne $binding.identity.person_id -or $license.claims.device_id -cne $binding.identity.device_id) {
        throw 'memory_keys.public_device_license_binding_invalid'
    }
    $binding.source_files = @([ordered]@{ path = Join-Path $root 'report.json'; sha256 = $source.sha256 },
        [ordered]@{ path = $wirePath; sha256 = $wire.sha256 },
        [ordered]@{ path = $PSCommandPath; sha256 = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash.ToLowerInvariant() })
    $binding
}

function Get-MemoryKeyCold($Binding, [string]$Repo) {
    $rows = @(Get-CimInstance Win32_Process -Property ProcessId, Name, ExecutablePath, CommandLine -ErrorAction Stop)
    $cold = & (Get-MemoryKeySupport) { param($E, $P) Get-RetirementColdEvaluation $E $P } $Binding.entries $rows
    if ($cold.status -cne 'cold') { throw 'memory_keys.scoped_runtime_not_cold' }
    $writer = Join-Path $Binding.data 'system/data-root-writer.lock'
    if (Test-Path -LiteralPath $writer) {
        & (Get-MemoryKeySupport) { param($P, $B) Assert-RetirementRegularPath $P $B -File } $writer $Repo
        $stream = [IO.File]::Open($writer, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
        try { if ($stream.Length -ne 0) { throw 'memory_keys.writer_metadata_invalid' } } finally { $stream.Dispose() }
    }
    if (Test-Path -LiteralPath (Join-Path $Binding.data 'postgres/cluster/postmaster.pid')) { throw 'memory_keys.postmaster_marker_present' }
    $cold
}

function Invoke-MemoryKeyRetirement([string]$Run, [switch]$Plan, [switch]$Execute, [string]$ExpectedHash) {
    if (($Plan -and $Execute) -or (-not $Execute -and $ExpectedHash) -or $Run -cnotin @('mem02', 'mem03')) { throw 'memory_keys.explicit_fixed_run_required' }
    $repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..')).TrimEnd('\', '/')
    if ($repo -ine 'I:\yichen') { throw 'memory_keys.fixed_checkout_required' }
    $directory = Join-Path $repo ".validation/$Run-retirement"
    $binding = Get-MemoryKeyBinding $Run $repo
    $cold = Get-MemoryKeyCold $binding $repo
    if (-not $Execute) {
        if (Test-Path -LiteralPath $directory) { throw 'memory_keys.new_plan_directory_required' }
        $null = New-Item -ItemType Directory -Path $directory
        $manifest = [ordered]@{ schema_version = 1; kind = 'fixed_mem02_mem03_key_retirement'; run = $Run; binding = $binding
            credential_values_read = $false; enumeration_performed = $false; data_deletion_permitted = $false }
        $hash = & (Get-MemoryKeySupport) { param($P, $V) Write-RetirementNewJson $P $V } (Join-Path $directory 'manifest.json') $manifest
        $null = & (Get-MemoryKeySupport) { param($P, $V) Write-RetirementNewJson $P $V } (Join-Path $directory 'plan-cold.receipt.json') $cold
        return [ordered]@{ status = 'planned'; run = $Run; candidate_count = 2; manifest_sha256 = $hash; credential_api_calls = 0 }
    }
    if ($ExpectedHash -cnotmatch '^[a-f0-9]{64}$' -or (Test-Path -LiteralPath (Join-Path $directory 'execute.claim.json'))) { throw 'memory_keys.reviewed_once_only_manifest_required' }
    $stored = & (Get-MemoryKeySupport) { param($P, $B) Read-RetirementPublicJson $P $B } (Join-Path $directory 'manifest.json') $repo
    if ($stored.sha256 -cne $ExpectedHash -or $stored.value.kind -cne 'fixed_mem02_mem03_key_retirement' -or $stored.value.run -cne $Run -or
        (ConvertTo-Json -InputObject $stored.value.binding -Depth 20 -Compress) -cne (ConvertTo-Json -InputObject $binding -Depth 20 -Compress)) {
        throw 'memory_keys.reviewed_public_binding_changed'
    }
    $null = & (Get-MemoryKeySupport) { param($P, $V) Write-RetirementNewJson $P $V } (Join-Path $directory 'execute.claim.json') @{ maximum_delete_calls = 2; retry_permitted = $false; manifest_sha256 = $ExpectedHash }
    $null = & (Get-MemoryKeySupport) { param($P, $V) Write-RetirementNewJson $P $V } (Join-Path $directory 'execute-cold.receipt.json') $cold
    & (Get-MemoryKeySupport) { Initialize-RetirementDeleteHelper }
    $batch = & (Get-MemoryKeySupport) { param($Entries, $Directory)
        Invoke-RetirementDeleteBatch $Entries { param($Reference) [YichenFixedTestDeviceRetirement]::Delete($Reference) } {
            param($Name, $Value) Write-RetirementNewJson (Join-Path $Directory $Name) $Value
        }
    } $binding.entries $directory
    $receipt = [ordered]@{ kind = 'fixed_memory_key_retirement_result'; run = $Run; status = $batch.status; results = $batch.results
        actual_deleted = @($batch.results | Where-Object status -CEQ 'Deleted').Count; already_missing = @($batch.results | Where-Object status -CEQ 'NotFound').Count
        manifest_sha256 = $ExpectedHash; credential_values_read = $false; enumeration_performed = $false; data_changed = $false; retry_permitted = $false }
    $null = & (Get-MemoryKeySupport) { param($P, $V) Write-RetirementNewJson $P $V } (Join-Path $directory 'final.receipt.json') $receipt
    $receipt
}

if ($MyInvocation.InvocationName -ne '.') {
    try {
        $result = Invoke-MemoryKeyRetirement -Run $Run -Plan:$Plan -Execute:$Execute -ExpectedHash $ExpectedManifestSha256
        $result | ConvertTo-Json -Depth 20
        if ($result.status -cnotin @('planned', 'completed')) { exit 3 }
    } catch {
        [ordered]@{ status = 'preflight_or_execution_stopped'; code = $(if ($_.Exception.Message -cmatch '^(memory_keys|test_keys)\.[a-z_0-9]+$') { $_.Exception.Message } else { 'memory_keys.original_failure' })
            exception_type = $_.Exception.GetBaseException().GetType().FullName; retry_permitted = $false } | ConvertTo-Json
        exit 3
    }
}
