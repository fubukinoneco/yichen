# Keep the runtime/installer boundary aligned with windows_release_policy.py and
# release_platform.rs. The sealed Windows line does not revert on a version bump.
function Test-Windows11Release([string]$Version) {
    if ($Version -cnotmatch '\A((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?\z') {
        throw 'Invalid Windows release version.'
    }
    $core = $null
    if (-not [version]::TryParse($Matches[1], [ref]$core)) { throw 'Invalid Windows release version.' }
    return $core -ge [version]'0.2.1'
}

function Test-BundledWindowsRelease([string]$Version) {
    return $Version -cmatch '\A(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\z' -and (Test-Windows11Release $Version)
}
