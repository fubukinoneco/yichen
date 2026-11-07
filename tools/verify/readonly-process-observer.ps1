[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Owned', 'Cold')][string]$Mode,
    [switch]$AllowUninitializedPostgres
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'readonly-process-scope.ps1')

function Test-ReadonlyOwnedObserverSupport {
    $self = Get-Process -Id $PID -ErrorAction Stop
    $key = ConvertTo-ReadonlyProcessPathKey $self.Path
    $ticks = $self.StartTime.ToUniversalTime().Ticks.ToString()
    $named = @(Get-Process -Name $self.ProcessName -ErrorAction Stop | Where-Object { $_.Id -eq $PID })
    if ($named.Count -ne 1 -or $self.HasExited -or [string]::IsNullOrWhiteSpace($key) -or
        $ticks -notmatch '^[0-9]+$') { throw 'test.readonly_owned_observer_support_unavailable' }
    [ordered]@{ supported = $true; provider = 'get_process_exact_path_pid_start_ticks'
        probe_scope = 'observer_self_metadata_only'; app_started = $false }
}

function Assert-ReadonlyOrdinaryDirectory {
    param([string]$Path)
    $key = ConvertTo-ReadonlyProcessPathKey $Path
    $cursor = $key
    while (-not [string]::IsNullOrWhiteSpace($cursor)) {
        $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop
        if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw 'test.readonly_scope_directory_alias_or_type_invalid'
        }
        $parent = [IO.Directory]::GetParent($cursor)
        if ($null -eq $parent) { break }
        $cursor = $parent.FullName
    }
    return $key
}

if ($Mode -eq 'Owned') {
    $expected = ConvertTo-ReadonlyProcessPathKey $env:YICHEN_OBSERVER_EXPECTED_EXE
    if ([IO.Path]::GetFileName($expected) -ine 'yichen.exe') { throw 'test.readonly_owned_executable_invalid' }
    $rows = @(Get-Process -Name yichen -ErrorAction Stop | ForEach-Object {
        $process = $_
        $path = $process.Path
        if ([string]::IsNullOrWhiteSpace($path)) { throw 'test.readonly_yichen_image_unavailable' }
        $key = ConvertTo-ReadonlyProcessPathKey $path
        $ticks = $process.StartTime.ToUniversalTime().Ticks.ToString()
        if ($process.HasExited -or $ticks -notmatch '^[0-9]+$') { throw 'test.readonly_yichen_identity_unavailable' }
        if ($key -ieq $expected) {
            [ordered]@{ pid = [int]$process.Id; executable = $path; creation_ticks_utc = $ticks }
        }
    })
    ConvertTo-Json -InputObject $rows -Depth 4 -Compress
    exit 0
}

$installation = Assert-ReadonlyOrdinaryDirectory $env:YICHEN_SYNTHETIC_PROBE_INSTALLATION
$data = Assert-ReadonlyOrdinaryDirectory $env:YICHEN_SYNTHETIC_PROBE_DATA
$oldWebview = Assert-ReadonlyOrdinaryDirectory $env:YICHEN_SYNTHETIC_PROBE_OLD_WEBVIEW
$extraWebviews = [string[]]@()
if (-not [string]::IsNullOrWhiteSpace($env:YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS)) {
    Add-Type -AssemblyName System.Runtime.Serialization
    $bytes = [Text.Encoding]::UTF8.GetBytes($env:YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS)
    $stream = [IO.MemoryStream]::new($bytes, $false)
    try {
        $serializer = [Runtime.Serialization.Json.DataContractJsonSerializer]::new([string[]])
        $extraWebviews = [string[]]$serializer.ReadObject($stream)
        if ($null -eq $extraWebviews) { throw 'test.readonly_extra_webview_array_required' }
    } finally { $stream.Dispose() }
}
$sessionsRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../.validation/internal-release-sessions'))
$profile = $env:YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE
$cycle = $env:YICHEN_SYNTHETIC_PROBE_CURRENT_CANDIDATE_CYCLE
$currentLaunchRoot = $null
if (-not [string]::IsNullOrWhiteSpace($profile)) {
    if ($profile -cnotin @('mainline_current_candidate_20261030_a03', 'mainline_current_candidate_20261031_a01', 'mainline_current_candidate_20261031_a02', 'mainline_current_candidate_20261031_a03') -or $AllowUninitializedPostgres) {
        throw 'test.readonly_exact_current_candidate_profile_required'
    }
    $sessionsRoot = 'I:\yichen\.validation\pdi-20261017\android-host-sessions'
    if ($oldWebview -ine (Join-Path $sessionsRoot 'run-1792421562416-31dc6cf4\host-webview')) {
        $currentLaunchRoot = Get-ReadonlyCurrentCandidateLaunchRoot -OwnedWebviewProfile $profile -CurrentCandidateCycle $cycle
    }
}
$webviews = Resolve-ReadonlyOwnedWebviewRoots -OldWebview $oldWebview -ExtraOwnedWebviews $extraWebviews -SessionsRoot $sessionsRoot `
    -OwnedWebviewProfile $profile -Installation $installation -Data $data -CurrentLaunchRoot $currentLaunchRoot -CurrentCandidateCycle $cycle
foreach ($path in $webviews.owned_webview_roots) { $null = Assert-ReadonlyOrdinaryDirectory $path }
$bases = @($installation, $data) + @($webviews.owned_webview_roots)
$absentPostgresDirectories = @()
foreach ($child in @('system', 'postgres', 'postgres/cluster')) {
    $childPath = Join-Path $data $child
    if ($AllowUninitializedPostgres -and $child -ne 'system') {
        try { $null = Get-Item -LiteralPath $childPath -Force -ErrorAction Stop }
        catch [System.Management.Automation.ItemNotFoundException] {
            $absentPostgresDirectories += $child
            continue
        }
    }
    $null = Assert-ReadonlyOrdinaryDirectory $childPath
}
$support = Test-ReadonlyOwnedObserverSupport
Add-Type -Path (Join-Path $PSScriptRoot 'readonly-process-metadata.cs')
$inventory = [YichenTestObservation.NativeProcessMetadata]::Snapshot([string[]]$bases)
$scope = Select-ReadonlyProcessScope -Rows @($inventory.rows) -Bases $bases `
    -SnapshotComplete $inventory.snapshot_complete

$lock = Join-Path $data 'system/data-root-writer.lock'
$item = Get-Item -LiteralPath $lock -Force -ErrorAction Stop
if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw 'test.readonly_writer_metadata_unknown'
}
$opened = $false
$handle = $null
try {
    $handle = [IO.File]::Open($lock, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
    $opened = $true
} catch [IO.IOException] { $opened = $false }
finally { if ($null -ne $handle) { $handle.Dispose() } }
$marker = [bool](Test-Path -LiteralPath (Join-Path $data 'postgres/cluster/postmaster.pid') -ErrorAction Stop)

$result = [ordered]@{ schema_version = 1; installation_root = $installation; data_root = $data
    owned_webview_roots = $webviews.owned_webview_roots
    inventory_complete = $scope.inventory_complete; inventory_scope = $scope.inventory_scope
    scope_classification_complete = $scope.scope_classification_complete
    processes = $scope.processes; unresolved_relevant_processes = $scope.unresolved_relevant_processes
    ignored_unrelated_invalid_executable_paths = $scope.ignored_unrelated_invalid_executable_paths
    metadata_coverage = $scope.metadata_coverage; provider = 'win32_toolhelp_readonly_v1'
    owned_process_observer_preflight = $support
    writer_lock = [ordered]@{ exists = $true; exclusive_read_open = $opened; bytes_read = 0 }
    postmaster_pid_exists = $marker; late_readiness_supported = $false
    absent_uninitialized_postgres_directories = $absentPostgresDirectories
    boundary = 'Toolhelp PID/PPID snapshot; scoped image and transient command classification; nullable unrelated metadata is not an all-command-lines-readable claim. Existing writer metadata is read-opened share-none then immediately released. No process signals or data writes.'
}
if (-not [string]::IsNullOrWhiteSpace($profile)) {
    $result.reviewed_owned_webview_profile = $webviews.reviewed_owned_webview_profile
    $result.owned_webview_profile_scope = $webviews.owned_webview_profile_scope
}
if (-not [string]::IsNullOrWhiteSpace($cycle)) { $result.reviewed_current_candidate_cycle = $webviews.reviewed_current_candidate_cycle }
$result | ConvertTo-Json -Depth 9 -Compress
