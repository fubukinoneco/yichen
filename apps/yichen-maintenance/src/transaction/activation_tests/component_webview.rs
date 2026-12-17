use super::*;
use crate::data_scope::tests::{DenyFixtureRead, fixture_junction};
use serde_json::{Value, json};
use std::ffi::OsStr;
use yichen_file_native::{NativeDirectory, ObjectIdentity, ObjectSnapshot};

const SCOPE: BackupDataScope = BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1;
const MANAGED: &str = "module-staging/component-realms/managed-v1";

fn binding(snapshot: ObjectSnapshot) -> Value {
    let identity = match snapshot.identity {
        ObjectIdentity::WindowsFileId128 { volume, file_id } => json!({"scheme":"windows_file_id128", "volume":volume, "file_id":file_id}),
        ObjectIdentity::WindowsFileIndex64 { volume, file_index } => json!({"scheme":"windows_file_index64", "volume":volume, "file_index":file_index}),
    };
    json!({"identity":identity, "creation_time_100ns":snapshot.creation_time})
}

pub(super) fn registered_profile(data: &Path) -> (String, [String; 2]) {
    let owner = data.join("module-staging/component-realms");
    fs::create_dir_all(&owner).unwrap();
    let owner = NativeDirectory::open_trusted(&owner).unwrap();
    let private = owner.create_private_directory("managed-v1").unwrap();
    let managed = owner.open_directory(OsStr::new("managed-v1")).unwrap();
    let leaf = format!("local-{}", "a".repeat(48));
    // Deliberately use the old create path with no WebView-specific ACL treatment.
    let profile = managed.create_directory(&leaf).unwrap();
    let registration = serde_json::to_vec(&json!({
        "format":"yichen.component-profile-registration.v1", "profile_leaf":leaf,
        "owner_directory":binding(owner.snapshot().unwrap()), "managed_directory":binding(managed.snapshot().unwrap()),
        "profile_directory":binding(profile.snapshot().unwrap()), "registered_at_unix_ms":100,
    })).unwrap();
    let registration_name = format!("{leaf}.registration-v1.json");
    let mut marker = private.create_staging(&registration_name).unwrap();
    marker.write_range(0, &registration).unwrap();
    let release = serde_json::to_vec(&json!({
        "format":"yichen.component-profile-release.v1", "profile_leaf":leaf,
        "registration_file":binding(marker.snapshot().unwrap()), "registration_sha256":format!("{:x}", Sha256::digest(&registration)),
        "exited_at_unix_ms":200,
    })).unwrap();
    let release_name = format!("{leaf}.release-v1.json");
    private.create_staging(&release_name).unwrap().write_range(0, &release).unwrap();
    (format!("{MANAGED}/{leaf}"), [format!("{MANAGED}/{registration_name}"), format!("{MANAGED}/{release_name}")])
}

fn write(root: &Path, name: &str, bytes: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn diagnostic(code: &str, path: &str, operation: &str, os: &str) -> String {
    let relative: PathBuf = path.split('/').collect();
    format!("{code}:scope=data:relative_path={relative:?}:operation={operation}:os_error={os}")
}

#[test]
fn component_webview_cold_inventory_excludes_only_the_verified_original_cache() {
    let fixture = Fixture::new();
    let data = fixture.0.join("data");
    let (profile, markers) = registered_profile(&data);
    let retained = format!("{profile}/EBWebView");
    let original = format!("{retained}/original-cache.bin");
    let foreign = format!("{MANAGED}/local-{}/EBWebView/ordinary.bin", "b".repeat(48));
    write(&data, &original, b"preserve in place");
    write(&data, &foreign, b"ordinary unregistered data");
    let fingerprint = || NativeDirectory::open_trusted(&data.join(&retained)).unwrap().snapshot().unwrap().identity;
    let before = fingerprint();
    let (inventory, exclusions) = tree::live_cold_data_inventory(&data, SCOPE).unwrap();
    assert_eq!(exclusions.directories, [retained.clone()]);
    assert!(exclusions.files.is_empty());
    assert!(!inventory.files.iter().any(|file| file.path == original));
    for path in markers.iter().chain(std::iter::once(&foreign)) {
        assert!(inventory.files.iter().any(|file| file.path == *path));
    }
    assert_eq!(fingerprint(), before);
    assert_eq!(fs::read(data.join(original)).unwrap(), b"preserve in place");
    let (_, historical_exclusions) = tree::live_cold_data_inventory(&data, BackupDataScope::IdentityBrowserModuleV2RetainedV1).unwrap();
    assert!(historical_exclusions.directories.is_empty());
}

#[test]
fn component_webview_data_only_copy_commit_and_rollback_keep_the_original_cache_and_owner_data() {
    for rollback in [false, true] {
        let fixture = Fixture::new();
        let request = browser_module_v2_same_contract_request(&fixture, None);
        let data = &request.data_root;
        let (profile, markers) = registered_profile(data);
        let webview = format!("{profile}/EBWebView");
        let denied = [format!("{webview}/Default/Cache/No_Vary_Search"), format!("{webview}/Default/Shared Dictionary/cache")];
        for path in &denied { write(data, &format!("{path}/sentinel"), b"old browser data"); }
        let durable = [format!("identities/{}/components/instances-v2.json", "a".repeat(64)),
            format!("{profile}/non-cache-marker.json"), format!("{MANAGED}/local-{}/EBWebView/ordinary", "b".repeat(48))];
        for path in &durable { write(data, path, path.as_bytes()); }
        let saved: Vec<_> = markers.iter().chain(&durable).map(|path| (path, fs::read(data.join(path)).unwrap())).collect();
        let watch = |path: &str| NativeDirectory::open_trusted(&data.join(path)).unwrap().snapshot().unwrap().identity;
        let originals = [watch(&profile), watch(&webview)];
        let fences = denied.each_ref().map(|path| DenyFixtureRead::new(&data.join(path), false));
        let prove_denied = || {
            for path in &denied { assert_eq!(fs::read_dir(data.join(path)).unwrap_err().raw_os_error(), Some(5)); }
        };
        prove_denied();
        let old_scope = BackupDataScope::IdentityBrowserModuleV2RetainedV1;
        assert!(tree::live_data_shape(data, old_scope).unwrap_err().starts_with("maintenance.directory_unreadable"));
        assert!(tree::snapshot_data_inventory(data, SCOPE).unwrap_err().starts_with("maintenance.directory_unreadable"),
            "a snapshot walk never trusts live cache ownership markers");
        let (shape, retained) = tree::live_cold_data_inventory(data, SCOPE).unwrap();
        assert_eq!(retained.directories, [webview.clone()]);
        assert!(retained.files.is_empty());
        for (path, _) in &saved { assert!(shape.files.iter().any(|file| &file.path == *path)); }

        let journal = apply_update_with_approval(&request, None, Duration::ZERO, UpdateEntry::Generic, |path, journal, timeout, plan| {
            assert_eq!(plan.format, BackupFormat::DataOnlyV2);
            assert_eq!(plan.scope, SCOPE);
            apply_cold_with_precommit_approval(path, journal, timeout, Some(plan), None, None, None,
                PortableRelease::classify_program_only_transition, inert_inspection, |_| Ok(()), |_| {
                    if rollback { Err("fixture.component_webview_precommit_failure".into()) } else { Ok(()) }
                }, remove_pending_update, |_| Ok(()))
        }).unwrap();
        assert_eq!(journal.phase, if rollback { MaintenancePhase::RolledBack } else { MaintenancePhase::ActivatedWithoutDataMigration });
        assert!(!data.join(PENDING_FILE).exists());
        let active = activation::read_active_release(request.installation_root()).unwrap().unwrap();
        assert_eq!(active.active_build_id.as_deref(), (!rollback).then_some(request.expected_build_id.as_str()));
        let session_path = request.journal_path();
        let session = session_path.parent().unwrap();
        let inventory = verify_snapshot(session, &journal).unwrap();
        assert_eq!(inventory.data_scope, SCOPE);
        assert!(inventory.program.is_empty());
        let backup = session.join("old-data");
        assert!(!backup.join(&webview).exists());
        for (path, bytes) in saved {
            assert_eq!(fs::read(data.join(path)).unwrap(), bytes, "live: {path}");
            assert_eq!(fs::read(backup.join(path)).unwrap(), bytes, "snapshot: {path}");
        }
        prove_denied();
        assert_eq!([watch(&profile), watch(&webview)], originals);
        drop(fences);
        for path in &denied { assert_eq!(fs::read(data.join(path).join("sentinel")).unwrap(), b"old browser data"); }
        if !rollback {
            write(&backup, &format!("{webview}/unexpected"), b"must not be ignored during snapshot verification");
            assert_eq!(verify_snapshot_inventory(session, &journal, &inventory).unwrap_err(), "maintenance.backup_tree_changed");
        }
    }
}

#[test]
fn component_webview_scope_never_skips_unproved_aliased_or_reparsed_paths() {
    let fixture = Fixture::new();
    let data = fixture.0.join("data");
    let (profile, [registration, release]) = registered_profile(&data);
    let webview = format!("{profile}/EBWebView");
    let ordinary = format!("{MANAGED}/local-{}", "b".repeat(48));
    for path in [format!("{ordinary}/EBWebView"), "module-staging/unrelated/EBWebView".into(), format!("{profile}/ebwebview")] {
        fs::create_dir_all(data.join(&path)).unwrap();
        let deny = DenyFixtureRead::new(&data.join(&path), false);
        let blocked = || {
            let error = tree::live_data_shape(&data, SCOPE).unwrap_err();
            assert_eq!(error, diagnostic("maintenance.directory_unreadable", &path, "read_directory", "5"));
        };
        blocked();
        if path.starts_with(&ordinary) {
            let mut record: Value = serde_json::from_slice(&fs::read(data.join(&registration)).unwrap()).unwrap();
            record["profile_leaf"] = ordinary.rsplit_once('/').unwrap().1.into();
            write(&data, &format!("{ordinary}.registration-v1.json"), &serde_json::to_vec(&record).unwrap());
            blocked(); // Correct marker name/shape does not bind the replacement directory.
        }
        drop(deny);
        fs::remove_dir(data.join(&path)).unwrap();
    }
    let outside = fixture.0.join("outside");
    write(&outside, "sentinel", b"not component data");
    let junction = data.join(&webview);
    fixture_junction(&junction, &outside);
    let error = tree::live_data_shape(&data, SCOPE).unwrap_err();
    fs::remove_dir(&junction).unwrap();
    assert_eq!(error, diagnostic("maintenance.link_not_supported", &webview, "metadata", "none"));
    assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"not component data");

    write(&data, &format!("{webview}/sentinel"), b"ordinary cache contents");
    for marker in [registration, release] {
        let deny = DenyFixtureRead::new(&data.join(&marker), false);
        let error = tree::live_cold_data_inventory(&data, SCOPE).unwrap_err();
        assert_eq!(error, diagnostic("maintenance.file_unreadable", &marker, "open_file", "5"));
        drop(deny);
    }
}
