Set-StrictMode -Version Latest

function ConvertTo-ReadonlyProcessPathKey {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { throw 'test.readonly_process_path_unavailable' }
    if ($Path.StartsWith('\\?\')) { $Path = $Path.Substring(4) }
    if ($Path -notmatch '^[a-zA-Z]:[\\/]' -and $Path -notmatch '^\\\\[^\\]+\\[^\\]+') {
        throw 'test.readonly_process_path_not_absolute'
    }
    if ($Path.StartsWith('\\.\')) { throw 'test.readonly_process_device_path_rejected' }
    [IO.Path]::GetFullPath($Path).TrimEnd('\')
}

function Resolve-ReadonlyOwnedWebviewRoots {
    param([string]$OldWebview, [object[]]$ExtraOwnedWebviews = @(), [string]$SessionsRoot,
        [string]$OwnedWebviewProfile, [string]$Installation, [string]$Data, [string]$CurrentLaunchRoot, [string]$CurrentCandidateCycle)
    $profileScope = $null
    if (-not [string]::IsNullOrWhiteSpace($CurrentCandidateCycle) -and [string]::IsNullOrWhiteSpace($OwnedWebviewProfile)) {
        throw 'test.readonly_exact_current_candidate_cycle_required'
    }
    if (-not [string]::IsNullOrWhiteSpace($OwnedWebviewProfile)) {
        $expectedSessions = 'I:\yichen\.validation\pdi-20261017\android-host-sessions'
        $expectedRoots = @(
            (Join-Path $expectedSessions 'run-1792951807411-2986f9a0\host-webview'),
            (Join-Path $expectedSessions 'run-1793306108782-3d32d624\host-webview'),
            (Join-Path $expectedSessions 'run-1793308566168-3527b10a\host-webview'))
        $historyCount = 'three'
        if ($OwnedWebviewProfile -cin @('mainline_current_candidate_20261031_a02', 'mainline_current_candidate_20261031_a03')) {
            $expectedRoots += Join-Path $expectedSessions 'run-1793391233709-5d020b0b\host-webview'
            $historyCount = 'four'
        }
        if ($OwnedWebviewProfile -ceq 'mainline_current_candidate_20261031_a03') {
            $expectedRoots += Join-Path $expectedSessions 'run-1793426127193-3f72c673\host-webview'
            $historyCount = 'five'
        }
        if (-not [string]::IsNullOrWhiteSpace($CurrentCandidateCycle)) {
            if ($OwnedWebviewProfile -cne 'mainline_current_candidate_20261031_a03') { throw 'test.readonly_exact_current_candidate_cycle_required' }
            switch -CaseSensitive ($CurrentCandidateCycle) {
                'mainline_current_candidate_20261031_a03_cycle02' {
                    $expectedRoots += Join-Path $expectedSessions 'run-1793448915569-41743aaf\host-webview'; $historyCount = 'six'
                }
                'mainline_current_candidate_20261031_a03_staged_final' {
                    $expectedRoots += Join-Path $expectedSessions 'run-1793449948562-d1d4279a\host-webview'
                    $expectedRoots += Join-Path $expectedSessions 'run-1793448915569-41743aaf\host-webview'; $historyCount = 'seven'
                }
                default { throw 'test.readonly_exact_current_candidate_cycle_required' }
            }
        }
        $expectedInstallation = switch -CaseSensitive ($OwnedWebviewProfile) {
            'mainline_current_candidate_20261030_a03' { 'I:\yichen\build\yichen-mainline-host-installed-20261030-a02' }
            'mainline_current_candidate_20261031_a01' { 'I:\yichen\build\yichen-mainline-host-installed-20261031-a01' }
            'mainline_current_candidate_20261031_a02' { 'I:\yichen\build\yichen-mainline-host-installed-20261031-a02' }
            'mainline_current_candidate_20261031_a03' { 'I:\yichen\build\yichen-mainline-host-installed-20261031-a02' }
            default { throw 'test.readonly_exact_current_candidate_profile_required' }
        }
        if ((ConvertTo-ReadonlyProcessPathKey $Installation) -ine $expectedInstallation -or
            (ConvertTo-ReadonlyProcessPathKey $Data) -ine (Join-Path $expectedSessions 'run-1792392288505-80bde6dd\host-data') -or
            (ConvertTo-ReadonlyProcessPathKey $SessionsRoot) -ine $expectedSessions -or $ExtraOwnedWebviews.Count -ne $expectedRoots.Count) {
            throw 'test.readonly_exact_current_candidate_profile_required'
        }
        for ($index = 0; $index -lt $expectedRoots.Count; $index++) {
            if ($ExtraOwnedWebviews[$index] -isnot [string] -or
                (ConvertTo-ReadonlyProcessPathKey $ExtraOwnedWebviews[$index]) -ine $expectedRoots[$index]) {
                throw 'test.readonly_exact_current_candidate_historical_profiles_required'
            }
        }
        $oldKey = ConvertTo-ReadonlyProcessPathKey $OldWebview
        if ($oldKey -ieq (Join-Path $expectedSessions 'run-1792421562416-31dc6cf4\host-webview')) {
            $profileScope = "preflight_original_preauth_plus_${historyCount}_historical"
        } else {
            $run = [IO.Directory]::GetParent($oldKey)
            if ([string]::IsNullOrWhiteSpace($CurrentLaunchRoot) -or $null -eq $run -or
                (ConvertTo-ReadonlyProcessPathKey $CurrentLaunchRoot) -ine $run.FullName -or
                $run.Name -notmatch '^run-[0-9]{13}-[a-f0-9]{8}$' -or
                (ConvertTo-ReadonlyProcessPathKey ([IO.Directory]::GetParent($run.FullName).FullName)) -ine $expectedSessions -or
                [IO.Path]::GetFileName($oldKey) -cne 'host-webview' -or $oldKey -in $expectedRoots) {
                throw 'test.readonly_current_candidate_original_launch_profile_required'
            }
            $profileScope = "postflight_current_profile_plus_${historyCount}_historical_preauth_preflight_reused"
        }
    } elseif ($ExtraOwnedWebviews.Count -gt 2) { throw 'test.readonly_extra_webview_root_limit_exceeded' }
    $sessions = ConvertTo-ReadonlyProcessPathKey $SessionsRoot
    $roots = [Collections.Generic.List[string]]::new()
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $old = ConvertTo-ReadonlyProcessPathKey $OldWebview
    [void]$seen.Add($old)
    $roots.Add($old)
    foreach ($value in $ExtraOwnedWebviews) {
        if ($value -isnot [string]) { throw 'test.readonly_extra_webview_root_invalid' }
        $key = ConvertTo-ReadonlyProcessPathKey $value
        $control = [IO.Directory]::GetParent($key)
        if ($null -eq $control) { throw 'test.readonly_extra_webview_root_invalid' }
        $parent = [IO.Directory]::GetParent($control.FullName)
        if ([IO.Path]::GetFileName($key) -cne 'host-webview' -or $null -eq $parent -or
            (ConvertTo-ReadonlyProcessPathKey $parent.FullName) -ine $sessions -or
            $control.Name -notmatch '^run-[0-9]{13}-[a-f0-9]{8}$') {
            throw 'test.readonly_extra_webview_root_outside_control_scope'
        }
        if ($seen.Add($key)) { $roots.Add($key) }
    }
    $result = [ordered]@{ owned_webview_roots = $roots.ToArray() }
    if ($null -ne $profileScope) {
        $result.reviewed_owned_webview_profile = $OwnedWebviewProfile
        $result.owned_webview_profile_scope = $profileScope
    }
    if (-not [string]::IsNullOrWhiteSpace($CurrentCandidateCycle)) { $result.reviewed_current_candidate_cycle = $CurrentCandidateCycle }
    $result
}

function Get-ReadonlyCurrentCandidateLaunchRoot {
    param([string]$OwnedWebviewProfile = 'mainline_current_candidate_20261030_a03', [string]$CurrentCandidateCycle)
    $path = switch -CaseSensitive ($OwnedWebviewProfile) {
        'mainline_current_candidate_20261030_a03' { 'I:\yichen\.validation\mainline-winwin-existing-20261030-a03\host.instance-descriptor.json.attempt.json' }
        'mainline_current_candidate_20261031_a01' { 'I:\yichen\.validation\mainline-winwin-existing-20261031-a01\host.instance-descriptor.json.attempt.json' }
        'mainline_current_candidate_20261031_a02' { 'I:\yichen\.validation\mainline-winwin-existing-20261031-a02\host.instance-descriptor.json.attempt.json' }
        'mainline_current_candidate_20261031_a03' { 'I:\yichen\.validation\mainline-winwin-existing-20261031-a03\host.instance-descriptor.json.attempt.json' }
        default { throw 'test.readonly_exact_current_candidate_profile_required' }
    }
    if (-not [string]::IsNullOrWhiteSpace($CurrentCandidateCycle)) {
        if ($OwnedWebviewProfile -cne 'mainline_current_candidate_20261031_a03') { throw 'test.readonly_exact_current_candidate_cycle_required' }
        $path = switch -CaseSensitive ($CurrentCandidateCycle) {
            'mainline_current_candidate_20261031_a03_cycle02' { 'I:\yichen\.validation\mainline-winwin-existing-20261031-a03-cycle02\host.instance-descriptor.json.attempt.json' }
            'mainline_current_candidate_20261031_a03_staged_final' { 'I:\yichen\.validation\mainline-winwin-staged-20261031-a01\host.instance-descriptor.json.attempt.json' }
            default { throw 'test.readonly_exact_current_candidate_cycle_required' }
        }
    }
    $item = Get-Item -LiteralPath $path -Force -ErrorAction Stop
    if ($item.PSIsContainer -or $item.Length -le 0 -or $item.Length -gt 16384 -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw 'test.readonly_current_candidate_launch_claim_required'
    }
    $claim = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
    if ($claim.schema_version -ne 1 -or [string]::IsNullOrWhiteSpace($claim.root)) {
        throw 'test.readonly_current_candidate_launch_claim_required'
    }
    ConvertTo-ReadonlyProcessPathKey $claim.root
}

function Select-ReadonlyProcessScope {
    param([object[]]$Rows = @(), [string[]]$Bases, [bool]$SnapshotComplete)
    $baseKeys = @($Bases | ForEach-Object { ConvertTo-ReadonlyProcessPathKey $_ })
    $scoped = [Collections.Generic.HashSet[uint32]]::new()
    $unknown = [Collections.Generic.List[object]]::new()
    $processes = [Collections.Generic.List[object]]::new()
    $ignoredInvalid = 0
    $coverage = [ordered]@{ snapshot_rows = $Rows.Count; images_available = 0; command_lines_available = 0
        creation_times_available = 0; noncritical_nullable_command_lines = 0; ignored_unrelated_invalid_executable_paths = 0 }
    foreach ($row in $Rows) {
        if ($row.image_available) { $coverage.images_available++ }
        if ($row.command_line_available) { $coverage.command_lines_available++ }
        if ($row.creation_time_available) { $coverage.creation_times_available++ }
        $match = [bool]$row.command_scope_match
        $critical = $row.name -in @('yichen.exe', 'postgres.exe', 'pg_ctl.exe')
        if ($row.image_available) {
            try {
                $key = ConvertTo-ReadonlyProcessPathKey $row.executable
                foreach ($base in $baseKeys) {
                    if ($key.StartsWith($base + '\', [StringComparison]::OrdinalIgnoreCase)) { $match = $true }
                }
            } catch {
                if ($match -or $critical) {
                    $unknown.Add([ordered]@{ pid = [int]$row.pid; name = $row.name; reason = 'relevant_process_executable_path_invalid' })
                } else { $ignoredInvalid++ }
            }
        }
        if ($critical -and (-not $row.image_available -or -not $row.command_line_available)) {
            $unknown.Add([ordered]@{ pid = [int]$row.pid; name = $row.name; reason = 'relevant_process_path_or_command_line_unavailable' })
        }
        # Orphaned WebView ownership can live only in its user-data command line.
        if ($row.name -ieq 'msedgewebview2.exe' -and -not $row.command_line_available) {
            $unknown.Add([ordered]@{ pid = [int]$row.pid; name = $row.name; reason = 'possible_owned_webview_command_line_unavailable' })
        }
        if (-not $row.command_line_available -and -not $critical -and $row.name -ine 'msedgewebview2.exe') {
            $coverage.noncritical_nullable_command_lines++
        }
        if ($match) { [void]$scoped.Add([uint32]$row.pid) }
    }
    do {
        $added = $false
        foreach ($row in $Rows) {
            if ($scoped.Contains([uint32]$row.parent_pid) -and $scoped.Add([uint32]$row.pid)) { $added = $true }
        }
    } while ($added)
    foreach ($row in $Rows) {
        if (-not $scoped.Contains([uint32]$row.pid)) { continue }
        if (-not $row.image_available -or -not $row.command_line_available -or -not $row.creation_time_available -or
            -not $row.same_snapshot_process -or -not $row.alive) {
            $unknown.Add([ordered]@{ pid = [int]$row.pid; name = $row.name; reason = 'scoped_process_metadata_or_snapshot_identity_unavailable' })
            continue
        }
        try { $null = ConvertTo-ReadonlyProcessPathKey $row.executable } catch {
            $unknown.Add([ordered]@{ pid = [int]$row.pid; name = $row.name; reason = 'scoped_process_executable_path_invalid' })
            continue
        }
        $processes.Add([ordered]@{ pid = [int]$row.pid; parent_pid = [int]$row.parent_pid
            executable = $row.executable; creation_ticks_utc = $row.creation_ticks_utc })
    }
    $coverage.ignored_unrelated_invalid_executable_paths = $ignoredInvalid
    [ordered]@{ inventory_complete = $SnapshotComplete; inventory_scope = 'toolhelp_pid_parent_name_snapshot_only'
        scope_classification_complete = ($SnapshotComplete -and $unknown.Count -eq 0)
        processes = $processes.ToArray(); unresolved_relevant_processes = $unknown.ToArray()
        ignored_unrelated_invalid_executable_paths = $ignoredInvalid; metadata_coverage = $coverage }
}
