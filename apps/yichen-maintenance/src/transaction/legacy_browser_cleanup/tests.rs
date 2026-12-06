use super::*;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            ".browser-retention-fixture-{}-{stamp}-{sequence:x}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn person(&self, digit: char, matches: bool) -> PathBuf {
        let id = digit.to_string().repeat(64);
        let person = self.0.join("data/identities").join(&id);
        fs::create_dir_all(&person).unwrap();
        tree::write_json(&person.join("profile.json"), &serde_json::json!({
            "schema_version": 1, "person_id": if matches { id } else { "e".repeat(64) },
            "personal_workspace_id": "f".repeat(32), "workspace_database_key": "f".repeat(32)
        })).unwrap();
        person
    }

    fn cold(&self) -> ColdLease {
        let program = self.0.join("program");
        fs::create_dir(&program).unwrap();
        ColdLease::wait_for_whole_program(&program, &self.0.join("data"), Duration::ZERO,
            BackupDataScope::IdentityBrowserModuleV2RetainedV1).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        assert_eq!(self.0.parent(), Some(Path::new(env!("CARGO_MANIFEST_DIR"))));
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn member(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"owned fixture").unwrap();
    path
}

#[test]
fn internal_browser_module_v2_retirement_preserves_legacy_data_without_opening_it() {
    let fixture = Fixture::new();
    let good = fixture.person('a', true);
    member(&good, "browser-profile/EBWebView/history");
    member(&good, "browser-service/operations-v2/receipt");
    let active = member(&good, "browser-module-v2/browser-service/site-ai-policy.json");
    let active_udf = member(&good, "browser-module-v2/profile/EBWebView/state");
    let other = member(&good, "other-module/browser-profile/file");
    let bad = fixture.person('b', false);
    let unbound = member(&bad, "browser-profile/stale");
    let busy = fixture.person('c', true);
    let locked = member(&busy, "browser-service/busy");
    let _lock = fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
    let parked = fixture.person('d', true);
    let incumbent = member(&parked, ".browser-profile-retired-v1/unowned");
    let should_not_rename = member(&parked, "browser-profile/stale");
    let external = member(&fixture.0, "other-data/owner-material");
    let linked = fixture.person('f', true);
    let linked_root = linked.join("browser-profile");
    fs::create_dir(&linked_root).unwrap();
    fs::hard_link(&external, linked_root.join("link")).unwrap();
    let redirected = fixture.person('1', true);
    let junction = redirected.join("browser-profile/EBWebView/redirected");
    fs::create_dir_all(junction.parent().unwrap()).unwrap();
    crate::data_scope::tests::fixture_junction(&junction, external.parent().unwrap());

    let scope = BackupDataScope::IdentityBrowserModuleV2RetainedV1;
    let data = fixture.0.join("data");
    let cold = fixture.cold();
    let (_, retained) = tree::live_data_inventory(&data, scope).unwrap();
    let receipt = retained_receipt(scope, &retained, &cold).unwrap();
    assert!(valid_receipt(&receipt));
    assert_eq!(receipt.outcome, LegacyBrowserCleanupOutcome::RetainedNotMigrated);
    assert_eq!((receipt.removed_roots, receipt.pending_profile_roots, receipt.pending_service_roots), (0, 0, 0));
    assert_eq!((receipt.retained_profile_roots, receipt.retained_service_roots), (6, 2));
    assert_eq!(fs::read(good.join("browser-profile/EBWebView/history")).unwrap(), b"owned fixture");
    assert_eq!(fs::read(good.join("browser-service/operations-v2/receipt")).unwrap(), b"owned fixture");
    assert!(!good.join(".browser-profile-retired-v1").exists() && !good.join(".browser-service-retired-v1").exists());
    for path in [active, active_udf, other, unbound, incumbent, should_not_rename, external, linked_root.join("link")] {
        assert_eq!(fs::read(path).unwrap(), b"owned fixture");
    }
    assert!(locked.exists());
    assert!(junction.is_dir());
    fs::remove_dir(junction).unwrap();
}

#[test]
fn internal_browser_module_v2_retirement_never_mutates_substituted_roots() {
    let fixture = Fixture::new();
    let person = fixture.person('a', true);
    let legacy = person.join("browser-service");
    let moved = person.join("preserved-original");
    let protected = person.join("protected-module");
    member(&legacy, "old-receipt");
    member(&protected, "protected-receipt");
    let cold = fixture.cold();
    let scope = BackupDataScope::IdentityBrowserModuleV2RetainedV1;
    let (_, retained) = tree::live_data_inventory(&fixture.0.join("data"), scope).unwrap();
    // The inventory names opaque boundaries, not their contents or identities.
    // No subsequent name substitution may become deletion authority.
    fs::rename(&legacy, &moved).unwrap();
    fs::rename(&protected, &legacy).unwrap();
    let receipt = retained_receipt(scope, &retained, &cold).unwrap();
    assert_eq!(receipt.outcome, LegacyBrowserCleanupOutcome::RetainedNotMigrated);
    assert_eq!((receipt.removed_roots, receipt.retained_service_roots), (0, 1));
    assert_eq!(fs::read(legacy.join("protected-receipt")).unwrap(), b"owned fixture");
    assert_eq!(fs::read(moved.join("old-receipt")).unwrap(), b"owned fixture");
    assert!(!person.join(".browser-service-retired-v1").exists());
}

#[test]
fn internal_browser_module_v2_retirement_receipts_keep_historical_cleanup_readable() {
    for (outcome, pending, removed) in [("pending_native_cleanup", 1, 0), ("observed_absent", 0, 1)] {
        let historical = serde_json::json!({ "outcome": outcome, "pending_profile_roots": pending,
            "pending_service_roots": 0, "removed_roots": removed });
        let mut receipt: LegacyBrowserCleanupReceipt = serde_json::from_value(historical.clone()).unwrap();
        assert!(valid_receipt(&receipt));
        assert_eq!(serde_json::to_value(&receipt).unwrap(), historical, "reading a committed receipt does not rewrite history");
        receipt.retained_profile_roots = 1;
        assert!(!valid_receipt(&receipt));
    }
    let mut retained: LegacyBrowserCleanupReceipt = serde_json::from_value(serde_json::json!({
        "outcome": "retained_not_migrated", "pending_profile_roots": 0, "pending_service_roots": 0,
        "removed_roots": 0, "retained_profile_roots": 1, "retained_service_roots": 1,
    })).unwrap();
    assert!(valid_receipt(&retained));
    retained.removed_roots = 1;
    assert!(!valid_receipt(&retained), "preservation must not imply a successful delete");
    retained.removed_roots = 0;
    retained.pending_service_roots = 1;
    assert!(!valid_receipt(&retained), "preserved user data is not pending automatic cleanup");
}
