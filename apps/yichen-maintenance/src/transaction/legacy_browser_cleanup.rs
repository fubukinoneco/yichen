//! Legacy receipt compatibility and the non-destructive browser switch policy.
//! A program update never opens, renames, migrates or deletes retired user data.

use super::*;

pub(super) fn retained_receipt(scope: BackupDataScope, retained: &RetainedWebviewMembers,
    _cold: &ColdLease) -> Option<LegacyBrowserCleanupReceipt> {
    if !scope.retains_browser_module_v2() { return None; }
    let counts = |kind: usize| retained.directories.iter().chain(&retained.files)
        .filter(|relative| scope.retains_retired_browser_entry(Path::new(relative)))
        .filter_map(|relative| relative.rsplit_once('/').map(|(_, name)| name))
        .filter(|name| *name == LEGACY_BROWSER_DIRECTORIES[kind] || *name == QUARANTINED_BROWSER_DIRECTORIES[kind]).count();
    Some(LegacyBrowserCleanupReceipt {
        outcome: LegacyBrowserCleanupOutcome::RetainedNotMigrated,
        pending_profile_roots: 0, pending_service_roots: 0, removed_roots: 0,
        retained_profile_roots: counts(0), retained_service_roots: counts(1),
    })
}

pub(super) fn valid_receipt(receipt: &LegacyBrowserCleanupReceipt) -> bool {
    let pending = receipt.pending_profile_roots != 0 || receipt.pending_service_roots != 0;
    let retained = receipt.retained_profile_roots != 0 || receipt.retained_service_roots != 0;
    match receipt.outcome {
        LegacyBrowserCleanupOutcome::RetainedNotMigrated => !pending && receipt.removed_roots == 0,
        // Old committed journals remain readable, never replayable deletion authority.
        LegacyBrowserCleanupOutcome::PendingNativeCleanup => pending && !retained,
        LegacyBrowserCleanupOutcome::ObservedAbsent => !pending && !retained && receipt.removed_roots != 0,
    }
}

#[cfg(all(test, windows))]
mod tests;
