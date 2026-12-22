use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

mod component_webview;
mod cold_copy_privacy;
mod fresh_restore;
mod local_023_to_024;
mod manual_upgrade_backups;
pub(crate) use local_023_to_024::{seal_rolling_program, with_protected_026_setup};

#[test]
fn local_021_to_022_requires_a_target_inert_inspection_not_owner_validation() {
    let mut inspection = serde_json::json!({
        "schema_version": 1, "read_only": true, "supported": true, "block_reasons": [],
        "supported_design_layout": 5, "database_validation": "authenticated_owner_startup",
        "custom_sql_schema_matching_required": false,
    });
    assert!(validate_local_021_inspection(&inspection).is_ok());
    assert!(validate_local_022_inspection(&inspection).is_err());
    inspection["local_021_to_022"] = serde_json::json!({
        "schema_version": 1, "scope": "registered_owner_metadata_envelopes_only",
        "authenticated_owner_readback_performed": false,
        "checked_files": {"directory": 2, "schedules": 1, "plugin_catalog": 1, "compaction": 0},
    });
    assert!(validate_local_022_inspection(&inspection).is_ok());
    inspection["local_021_to_022"]["authenticated_owner_readback_performed"] = true.into();
    assert!(validate_local_022_inspection(&inspection).is_err());
    inspection["local_021_to_022"]["authenticated_owner_readback_performed"] = false.into();
    inspection["local_021_to_022"]["checked_files"]["compaction"] = 1025.into();
    assert!(validate_local_022_inspection(&inspection).is_err());

    let transition = ProgramOnlyTransition::ReviewedLocal021To022;
    assert!(require_browser_backup_scope(BackupDataScope::IdentityBrowserModuleV2RetainedV1, transition).is_ok());
    let component = BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1;
    assert_eq!(UpdateBackupPlan::for_transition(BackupFormat::DataOnlyV2, transition).scope, component);
    assert!(require_browser_backup_scope(component, transition).is_ok());
    let p17 = ProgramOnlyTransition::ReviewedP17DeferredServerMigration;
    assert_eq!(UpdateBackupPlan::for_transition(BackupFormat::DataOnlyV2, p17).scope, BackupDataScope::IdentityWebviewLocalExceptionsV3);
    assert!(require_browser_backup_scope(component, p17).is_err());
    assert!(require_browser_backup_scope(BackupDataScope::Full, transition).is_err());
    assert!(require_browser_backup_scope(BackupDataScope::IdentityWebviewLocalExceptionsV3, transition).is_err());

    let fixture = Fixture::new();
    let (_, mut journal) = fixture.request();
    inspection["local_021_to_022"]["checked_files"]["compaction"] = 1.into();
    journal.read_only_inspection = Some(inspection);
    journal.program_only_validation = Some(ProgramOnlyValidation { scope: LOCAL_022_PROGRAM_SCOPE.into(),
        data_snapshot_unchanged: true, owner_contracts_unchanged: false,
        authenticated_owner_readback_performed: false, legacy_browser_cleanup: None });
    // The selected codecs and unchanged bytes cannot replace the original local recovery point.
    assert_eq!(validate_program_only_receipt(&journal, transition), Err("maintenance.program_only_commit_not_available".into()));
    journal.phase = MaintenancePhase::ActivatedWithoutDataMigration;
    journal.inventory_sha256 = Some("f".repeat(64));
    assert_eq!(require_rollback_available(&journal), Err("maintenance.rollback_not_available".into()));
}

#[test]
fn automatic_backup_real_precommit_failure_restores_only_when_live_data_is_unchanged() {
    for changed in [false, true] {
        let fixture = Fixture::new();
        let mut request = outer_request(&fixture);
        request.backup_root = request.installation_root().join(crate::automatic_backup::DIRECTORY);
        let request = request.normalize().unwrap();
        let owner = request.data_root.join("unknown-owner/material.bin");
        let before = fs::read(&owner).unwrap();
        let result = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
            apply_cold_with_precommit(path, journal, timeout, PortableRelease::classify_program_only_transition, inert_inspection, |_| Ok(()), |scope| {
                if changed { fs::write(scope.data_root.join("unknown-owner/material.bin"), b"unexpected external write").unwrap(); }
                Err("maintenance.synthetic_precommit_failure".into())
            }, remove_pending_update, |_| panic!("failed transaction must never launch an App"))
        });
        let retained = read_journal(&request.journal_path()).unwrap();
        assert!(request.journal_path().parent().unwrap().join("old-data/unknown-owner/material.bin").exists());
        if changed {
            assert!(result.unwrap_err().contains("rollback_incomplete=maintenance.data_changed_during_program_only_update"));
            assert_eq!(retained.phase, MaintenancePhase::ReplacingProgram);
            assert!(request.data_root.join(PENDING_FILE).exists());
            assert_eq!(fs::read(&owner).unwrap(), b"unexpected external write");
            assert_eq!(activation::read_active_release(request.installation_root()).unwrap().unwrap().active_build_id.as_deref(),
                Some(request.expected_build_id.as_str()));
        } else {
            assert_eq!(result.unwrap().phase, MaintenancePhase::RolledBack);
            assert_eq!(retained.phase, MaintenancePhase::RolledBack);
            assert!(!request.data_root.join(PENDING_FILE).exists());
            assert_eq!(fs::read(&owner).unwrap(), before);
            assert!(activation::read_active_release(request.installation_root()).unwrap().unwrap().active_build_id.is_none());
        }
    }
}

struct Fixture(PathBuf);
impl Fixture {
    fn short_package(&self, name: &str, content: &[u8], from: Vec<String>) -> PortableRelease {
        self.short_package_at_version(name, content, from, "0.1.0")
    }

    fn short_package_at_version(&self, name: &str, content: &[u8], from: Vec<String>, version: &str) -> PortableRelease {
        self.short_package_with_scripts(name, content, from, version, &activation::ROOT_SCRIPTS)
    }

    fn short_package_with_scripts(&self, name: &str, content: &[u8], from: Vec<String>, version: &str,
        scripts: &[&str]) -> PortableRelease {
        let mut release = self.package(name, content, Vec::new());
        let root = self.0.join(name);
        if release.version != version {
            release.version = version.into();
            tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &release).unwrap();
        }
        for script in scripts {
            fs::write(root.join(script), script.as_bytes()).unwrap();
        }
        PortableRelease::seal_with_startup_protocol(&root, "2026-11-06T00:00:00Z".into(), None, from,
            activation::SHORT_STARTUP_PROTOCOL).expect("sealed short-slot fixture")
    }

    fn internal_package(&self, name: &str, content: &[u8], from: Vec<String>, role: &str) -> PortableRelease {
        self.package(name, content, Vec::new());
        let root = self.0.join(name);
        let mut release = PortableRelease::read(&root).expect("fixture manifest");
        release.version = "0.3.0".into();
        release.distribution = "portable-release".into();
        release.package_profile = Some("internal".into());
        release.release_channel = Some("internal".into());
        release.release_role = Some(role.into());
        tree::write_json(&root.join("release-source-inputs.json"), &serde_json::json!({
            "schema_version": 1, "fixture_only": true, "not_a_real_source_snapshot": true
        })).expect("synthetic source binding");
        tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &release).expect("fixture header");
        PortableRelease::seal_with_compatibility(&root, "2026-10-26T00:00:00Z".into(), None, from).expect("internal fixture seal")
    }

    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("owned boundary");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = boundary.join(format!(".program-activation-{}-{stamp}-{sequence:x}", std::process::id()));
        fs::create_dir(&root).expect("exclusive synthetic fixture");
        Self(root)
    }

    fn package(&self, name: &str, content: &[u8], from: Vec<String>) -> PortableRelease {
        let root = self.0.join(name);
        for file in ["yichen.exe", crate::manifest::HELPER_PATH,
            "runtime/beichen-sidecar/beichen-sidecar.exe", "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
            "runtime/file-worker/yichen-file-worker.exe", "runtime/postgresql/bin/postgres.exe"] {
            let path = root.join(file); fs::create_dir_all(path.parent().expect("parent")).expect("directory");
            fs::write(path, content).expect("inert fixture bytes, never executable");
        }
        tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &serde_json::json!({
            "schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.0","platform":"windows-x86_64",
            "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate"
        })).expect("fixture header");
        PortableRelease::seal_with_compatibility(&root, "2026-10-16T00:00:00Z".into(), None, from).expect("seal fixture")
    }

    fn request(&self) -> (MaintenanceRequest, MaintenanceJournal) {
        let previous = self.package("program", b"inert old payload", Vec::new());
        let next = self.package("candidate", b"inert new payload", vec![previous.build_id.expect("old build")]);
        fs::create_dir_all(self.0.join("program/data/system")).expect("system");
        fs::create_dir_all(self.0.join("program/data/unknown-owner/empty")).expect("unknown owner");
        fs::write(self.0.join("program/data/unknown-owner/material.bin"), b"keep unknown encrypted owner bytes").expect("owner");
        fs::create_dir(self.0.join("backup")).expect("backup");
        let request = MaintenanceRequest { program_root: self.0.join("program"), installation_root: None,
            data_root: self.0.join("program/data"), candidate_root: self.0.join("candidate"), backup_root: self.0.join("backup"),
            session_id: "e".repeat(64), expected_build_id: next.build_id.expect("new build") }.normalize().expect("scope");
        let preview = inspect_request(&request).expect("explicit approved whole release combination");
        let journal = MaintenanceJournal { schema_version:2, request:request.clone(), phase:MaintenancePhase::Prepared,
            updated_at_ms:1, previous_version:preview.current_release.version, candidate_version:preview.candidate_release.version,
            inventory_sha256:None, read_only_inspection:None, owner_validation:None, error_code:None,
            activation:None, program_only_validation:None, root_handoff:None, p17_bootstrap:None, recovery_point:None,
            setup_archive_descriptor_sha256:None };
        fs::create_dir(request.journal_path().parent().expect("session")).expect("session");
        (request, journal)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("boundary");
        assert!(self.0.starts_with(boundary));
        fs::remove_dir_all(&self.0).expect("only owned synthetic fixture cleanup");
    }
}

fn inert_inspection(_: &Path, _: &Path, _: ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value> {
    Ok(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"fixture_only":true,
        "database_validation":"not_performed_synthetic_inert_payload"}))
}

fn short_request(fixture: &Fixture) -> MaintenanceRequest {
    let old = fixture.short_package("program", b"inert baseline", Vec::new());
    let next = fixture.short_package("candidate", b"inert next", vec![old.build_id.unwrap()]);
    short_request_for_build(fixture, next.build_id.unwrap())
}

fn short_request_for_build(fixture: &Fixture, build: String) -> MaintenanceRequest {
    let installation = fixture.0.join("program");
    let data = installation.join("data");
    fs::create_dir_all(data.join("system")).unwrap();
    fs::write(data.join("opaque.bin"), b"original owner bytes").unwrap();
    fs::create_dir_all(installation.join("resource-data")).unwrap();
    fs::write(installation.join("resource-data/opaque.bin"), b"original external library").unwrap();
    MaintenanceRequest { program_root: installation.clone(), installation_root: Some(installation.clone()),
        data_root: data, candidate_root: fixture.0.join("candidate"), backup_root: installation.join(".yu"),
        session_id: "1".repeat(64), expected_build_id: build }.normalize().unwrap()
}

fn activate_inert(request: &MaintenanceRequest) -> MaintenanceResult<MaintenanceJournal> {
    activate_retention_inert(request, None, inert_inspection)
}

#[test]
fn internal_browser_module_v2_first_switch_commits_without_mutating_retained_sources() {
    for transition in [ProgramOnlyTransition::ReviewedBrowserModuleV2, ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward] {
        assert_browser_module_v2_first_switch_retains_originals(transition, None);
    }
}

#[test]
fn internal_browser_owner_forward_precommit_failure_keeps_sealed_base_and_opaque_credentials() {
    crate::manifest::p17_bootstrap::with_historical_browser_support(|support| {
        assert_browser_module_v2_first_switch_retains_originals(ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward, Some(support));
    });
}

fn assert_browser_module_v2_first_switch_retains_originals(transition: ProgramOnlyTransition,
    rollback_support: Option<&crate::manifest::MaintenanceSupport>) {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new();
    let mut request = short_request(&fixture);
    let fail_before_commit = rollback_support.is_some();
    if let Some(support) = rollback_support {
        request.backup_root = fixture.0.join("external-backups");
        fs::create_dir(&request.backup_root).unwrap();
        // The exact old raw sources are tested separately. Give rollback a real sealed pair
        // with the identical Browser backup scope instead of faking its reclassification.
        let resources = request.program_root.join("resource-data");
        let held = fixture.0.join("parked-resource-data");
        fs::rename(&resources, &held).unwrap();
        let old = seal_browser_update_fixture(&request.program_root, "0.1.9", "f".repeat(64), Some(support));
        fs::rename(held, resources).unwrap();
        let candidate = seal_browser_update_fixture(&request.candidate_root, "0.1.10", old.build_id.clone().unwrap(), Some(support));
        request.expected_build_id = candidate.build_id.unwrap();
    }
    let original_program_manifest = fs::read(request.program_root.join(crate::manifest::RELEASE_MANIFEST)).unwrap();
    let search_relative = "runtime_state/beichen_hub/search_channels.json";
    let search = request.data_root.join(search_relative);
    let original_search = br#"{"schema_version":"1.0","revision":8,"backend":"local_no_api","default_limit":7,"request_timeout_seconds":12.5,"credential_generation":0,"routing_generation":2}"#;
    fs::create_dir_all(search.parent().unwrap()).unwrap();
    fs::write(&search, original_search).unwrap();
    let person = request.data_root.join("identities").join("a".repeat(64));
    let source_paths = ["browser-profile/EBWebView/Default/History", "browser-service/managed-recipes.v1.json",
        ".browser-profile-retired-v1/retained", ".browser-service-retired-v1/retained"];
    for name in source_paths {
        let path = person.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, name.as_bytes()).unwrap();
    }
    let credential = person.join("browser-profile/EBWebView/Default/Network/Cookies");
    fs::create_dir_all(credential.parent().unwrap()).unwrap();
    fs::write(&credential, b"unreadable retained credentials").unwrap();
    let credential_lock = fs::OpenOptions::new().read(true).share_mode(0).open(&credential).unwrap();
    let launched = std::cell::Cell::new(false);
    let journal = apply_update_with_approval(&request, None, Duration::ZERO, UpdateEntry::Generic, |path, journal, timeout, format| {
        // Only the source-admission and owner-reader boundary is synthetic here;
        // real backup, selection, journal and source retention run unchanged.
        apply_cold_with_precommit_approval(path, journal, timeout,
            Some(UpdateBackupPlan::for_transition(format.format, transition)), None, None, None,
            |candidate, previous| {
                let sealed_class = if fail_before_commit { ProgramOnlyTransition::SameBrowserModuleV2Contract }
                    else { ProgramOnlyTransition::SameContract };
                assert_eq!(candidate.classify_program_only_transition(previous)?, sealed_class);
                Ok(transition)
            }, |_, _, _| Ok(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[],
                "supported_design_layout":5,"database_validation":"authenticated_owner_startup","custom_sql_schema_matching_required":false})),
            |_| Ok(()), |request| {
                if !fail_before_commit { return Ok(()); }
                let active = activation::read_active_release(request.installation_root())?.unwrap();
                assert_eq!(active.active_build_id.as_deref(), Some(request.expected_build_id.as_str()));
                Err("fixture.owner_forward_precommit_failure".into())
            }, remove_pending_update, |request| {
                let active = activation::read_active_release(request.installation_root())?.unwrap();
                assert_eq!(active.active_build_id.as_deref(), Some(request.expected_build_id.as_str()));
                assert_ne!(activation::resource_for(request.installation_root(), Some(&active))?, request.program_root);
                for name in source_paths { assert_eq!(fs::read(person.join(name)).unwrap(), name.as_bytes()); }
                launched.set(true);
                Ok(())
            })
    }).unwrap();
    if fail_before_commit {
        assert!(!launched.get());
        assert_eq!(journal.phase, MaintenancePhase::RolledBack);
        assert_eq!(journal.error_code.as_deref(), Some("fixture.owner_forward_precommit_failure"));
        assert!(!request.data_root.join(PENDING_FILE).exists());
        let selected = activation::resolve_startup(&request.program_root.join("yichen.exe"), None).unwrap();
        assert_eq!(selected.resource_root, request.program_root);
        assert_eq!(selected.data_root, request.data_root);
        assert!(!selected.forward_to_active);
        assert_eq!(fs::read(selected.resource_root.join(crate::manifest::RELEASE_MANIFEST)).unwrap(), original_program_manifest);
        assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
        let session = request.journal_path().parent().unwrap().to_path_buf();
        let inventory = read_verified_inventory(&session, &journal).unwrap();
        assert_eq!(inventory.data_scope, BackupDataScope::IdentityBrowserModuleV2RetainedV1);
        assert!(!inventory.program.is_empty(), "external FullTree must retain the sealed program");
        assert_eq!(fs::read(&search).unwrap(), original_search);
        assert_eq!(fs::read(session.join("old-data").join(search_relative)).unwrap(), original_search);
        assert!(!session.join("old-data").join(credential.strip_prefix(&request.data_root).unwrap()).exists());
        for name in source_paths { assert_eq!(fs::read(person.join(name)).unwrap(), name.as_bytes()); }
        drop(credential_lock);
        assert_eq!(fs::read(credential).unwrap(), b"unreadable retained credentials");
        return;
    }
    assert!(launched.get());
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    let receipt = journal.program_only_validation.as_ref().unwrap().legacy_browser_cleanup.as_ref().unwrap();
    assert_eq!(receipt.outcome, LegacyBrowserCleanupOutcome::RetainedNotMigrated);
    assert_eq!((receipt.retained_profile_roots, receipt.retained_service_roots, receipt.removed_roots), (2, 2, 0));
    validate_program_only_receipt(&journal, transition).unwrap();
    if transition == ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward {
        let mut forged = journal.clone();
        forged.program_only_validation.as_mut().unwrap().legacy_browser_cleanup = None;
        assert!(validate_program_only_receipt(&forged, transition).is_err());
        let mut forged = journal.clone();
        forged.read_only_inspection.as_mut().unwrap()["database_validation"] = "setup_migrated".into();
        assert!(validate_program_only_receipt(&forged, transition).is_err());
    }
    for name in source_paths { assert_eq!(fs::read(person.join(name)).unwrap(), name.as_bytes()); }
    assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
    assert_eq!(fs::read(request.journal_path().with_file_name("old-data/opaque.bin")).unwrap(), b"original owner bytes");
    assert_eq!(fs::read(&search).unwrap(), original_search);
    if transition == ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward {
        // A newer owner may now write. The program rollback entry must not
        // overwrite either post-commit data or its original recovery copy.
        let saved = br#"{"schema_version":"2.0","revision":9}"#;
        fs::write(&search, saved).unwrap();
        let selected = fs::read(request.installation_root().join(activation::ACTIVE_RELEASE_FILE)).unwrap();
        assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
        assert_eq!(fs::read(&search).unwrap(), saved);
        assert_eq!(fs::read(request.journal_path().with_file_name("old-data").join(search_relative)).unwrap(), original_search);
        assert_eq!(fs::read(request.installation_root().join(activation::ACTIVE_RELEASE_FILE)).unwrap(), selected);
    }
    drop(credential_lock);
    assert_eq!(fs::read(credential).unwrap(), b"unreadable retained credentials");
}

#[test]
fn internal_browser_module_v2_same_contract_updates_keep_new_udf_opaque_for_both_backup_formats() {
    // Exercise the entire classifier and transaction against the old, reviewed contract,
    // not a preclassified update or an approval of today's bundled owner declarations.
    crate::manifest::p17_bootstrap::with_historical_browser_support(|support| {
        assert_browser_module_v2_same_contract_update(support);
    });
}

fn seal_browser_update_fixture(root: &Path, version: &str, source: String,
    historical: Option<&crate::manifest::MaintenanceSupport>) -> PortableRelease {
    let mut release = PortableRelease::read(root).unwrap();
    release.version = version.into();
    release.distribution = "portable-release".into();
    release.package_profile = Some("internal".into());
    release.release_channel = Some("internal".into());
    release.release_role = Some("update".into());
    tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &release).unwrap();
    tree::write_json(&root.join("release-source-inputs.json"), &serde_json::json!({"fixture_only": true})).unwrap();
    let mut release = PortableRelease::seal_with_startup_protocol(root, "2026-11-11T00:00:00Z".into(), None,
        vec![source], activation::SHORT_STARTUP_PROTOCOL).unwrap();
    if let Some(support) = historical {
        // The sealer takes matrices from today's build. Bind the exact old matrices too.
        release.maintenance = Some(support.clone());
        rebind_fixture_declaration(&mut release);
        tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &release).unwrap();
    }
    let release = PortableRelease::read(root).unwrap();
    release.validate_update_package().unwrap();
    release
}

fn browser_module_v2_same_contract_request(fixture: &Fixture, support: Option<&crate::manifest::MaintenanceSupport>) -> MaintenanceRequest {
    let mut request = short_request(fixture);
    // Installed user resources are outside the sealed program inventory.
    let resources = request.program_root.join("resource-data");
    let parked_resources = fixture.0.join("fixture-resources");
    fs::rename(&resources, &parked_resources).unwrap();
    let previous = seal_browser_update_fixture(&request.program_root, "0.1.9", "f".repeat(64), support);
    fs::rename(parked_resources, resources).unwrap();
    let target = seal_browser_update_fixture(&request.candidate_root, "0.1.10", previous.build_id.clone().unwrap(), support);
    request.expected_build_id = target.build_id.clone().unwrap();
    assert_eq!(target.classify_program_only_transition(&previous), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    request
}

fn assert_browser_module_v2_same_contract_update(support: &crate::manifest::MaintenanceSupport) {
    use std::os::windows::fs::OpenOptionsExt;
    for format in [BackupFormat::DataOnlyV2, BackupFormat::FullTreeV1] {
        let fixture = Fixture::new();
        let mut request = browser_module_v2_same_contract_request(&fixture, Some(support));
        if format == BackupFormat::FullTreeV1 {
            request.backup_root = fixture.0.join("external-backups");
            fs::create_dir(&request.backup_root).unwrap();
        }
        let relative = format!("identities/{}", "a".repeat(64));
        let person = request.data_root.join(&relative);
        let udf = "browser-module-v2/profile/EBWebView/opaque";
        let service = "browser-module-v2/browser-service/site-ai-policy.json";
        let legacy = "browser-service/operations-v2/legacy";
        for name in [udf, service, legacy] {
            let path = person.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name.as_bytes()).unwrap();
        }
        tree::write_json(&person.join("profile.json"), &serde_json::json!({"schema_version":1,"person_id":"a".repeat(64),
            "personal_workspace_id":"b".repeat(32),"workspace_database_key":"c".repeat(32)})).unwrap();
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(person.join(udf)).unwrap();
        let journal = activate_inert(&request).unwrap();
        assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        let validation = journal.program_only_validation.as_ref().unwrap();
        assert_eq!(validation.scope, PROGRAM_ONLY_SCOPE);
        assert!(validation.owner_contracts_unchanged);
        assert!(validation.legacy_browser_cleanup.is_none(), "later updates do not replay the initial retirement approval");
        let path = request.journal_path();
        let session = path.parent().unwrap();
        let inventory = read_verified_inventory(session, &journal).unwrap();
        let scope = if format == BackupFormat::DataOnlyV2 { BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1 }
            else { BackupDataScope::IdentityBrowserModuleV2RetainedV1 };
        assert_eq!(inventory.data_scope, scope);
        assert_eq!(inventory.program.is_empty(), format == BackupFormat::DataOnlyV2);
        let backup = session.join("old-data").join(&relative);
        assert_eq!(fs::read(backup.join(service)).unwrap(), service.as_bytes());
        assert!(!backup.join(udf).exists() && !backup.join(legacy).exists());
        assert_eq!(fs::read(person.join(legacy)).unwrap(), legacy.as_bytes());
        drop(lock);
        assert_eq!(fs::read(person.join(udf)).unwrap(), udf.as_bytes());
    }
}

#[test]
fn ordinary_formal_successor_needs_more_than_a_compatible_manifest_to_start() {
    let fixture = Fixture::new();
    fixture.short_package("program", b"inert baseline", Vec::new());
    fixture.short_package("candidate", b"inert next", Vec::new());
    let previous = seal_browser_update_fixture(&fixture.0.join("program"), "0.2.0", "f".repeat(64), None);
    let target = seal_browser_update_fixture(&fixture.0.join("candidate"), "3.24.7", previous.build_id.clone().unwrap(), None);
    previous.validate_previous_package().unwrap();
    assert_eq!(serde_json::to_value(&previous.maintenance).unwrap(), serde_json::to_value(&target.maintenance).unwrap());
    assert_eq!(target.classify_program_only_transition(&previous), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    assert_eq!(classify_new_transaction(&target, &previous, UpdateEntry::Generic),
        Err(crate::updates::package::DESKTOP_REQUIRED.into()));
}

fn activate_retention_inert(request: &MaintenanceRequest, approval: Option<BackupRetentionApproval<'_>>,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>) -> MaintenanceResult<MaintenanceJournal> {
    apply_update_with_approval(request, approval, Duration::ZERO, UpdateEntry::Generic, |path, journal, timeout, format| {
        apply_cold_with_precommit_approval(path, journal, timeout, Some(format), approval, None, None, PortableRelease::classify_program_only_transition,
            inspect, |_| Ok(()), |_| Ok(()), remove_pending_update, |_| Ok(()))
    })
}

#[test]
fn data_inspection_refusal_retains_original_and_reports_only_a_known_code() {
    let untrusted_reason = r"Unexpected private inspector value: I:\owner\workspace.json";
    for (reason, expected) in [
        ("maintenance.identity_catalog_missing", "maintenance.identity_catalog_missing"),
        (untrusted_reason, "maintenance.data_compatibility_unconfirmed"),
    ] {
        let fixture = Fixture::new();
        let request = short_request(&fixture);
        let data_file = request.data_root.join("opaque.bin");
        let before = fs::read(&data_file).unwrap();
        let journal = activate_retention_inert(&request, None, |_, _, _| Ok(serde_json::json!({
            "schema_version": 1, "read_only": true, "supported": false, "block_reasons": [reason],
        }))).unwrap();
        assert_eq!(journal.phase, MaintenancePhase::RolledBack);
        let stored = read_journal(&request.journal_path()).unwrap();
        assert!(stored.recovery_point.is_some(), "exercise the retained data-only transaction");
        assert_eq!(stored.error_code.as_deref(), Some(expected));
        let selected = activation::resolve_startup(&request.program_root.join("yichen.exe"), None).unwrap();
        assert_eq!(selected.resource_root, request.program_root);
        assert!(!selected.forward_to_active);
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert_eq!(fs::read(&data_file).unwrap(), before);
        assert_eq!(fs::read(request.journal_path().parent().unwrap().join("old-data/opaque.bin")).unwrap(), before);
    }
}

fn fixture_approval(offer: &BackupRetentionOffer, waive_p17_recovery: bool) -> BackupRetentionApproval<'_> {
    BackupRetentionApproval { confirmation_sha256: &offer.confirmation_sha256, waive_p17_recovery }
}

fn next_short_request(fixture: &Fixture, journal: &MaintenanceJournal, suffix: &str, session: char) -> MaintenanceRequest {
    let mut request = journal.request.clone();
    let active = activation::read_active_release(request.installation_root()).unwrap().unwrap();
    let next = fixture.short_package(suffix, suffix.as_bytes(), vec![active.active_build_id.clone().unwrap()]);
    request.program_root = activation::resource_for(request.installation_root(), Some(&active)).unwrap();
    request.candidate_root = fixture.0.join(suffix);
    request.expected_build_id = next.build_id.unwrap();
    request.session_id = session.to_string().repeat(64);
    request
}

fn p17_inert_identity_files(directory: &Path) {
    fs::create_dir_all(directory).unwrap();
    fs::write(directory.join("formal.yid"), b"opaque synthetic identity fixture").unwrap();
    fs::write(directory.join("profile.json"), b"synthetic stable local workspace keys").unwrap();
    fs::write(directory.join("current.ydevice"), b"synthetic stable device registration").unwrap();
}

fn p17_recovery_fixture(fixture: &Fixture, managed: bool, launch_failure: bool) -> (MaintenanceJournal, Option<Vec<u8>>) {
    p17_recovery_fixture_with(fixture, managed, launch_failure, false, |_| {})
}

fn p17_recovery_fixture_with(fixture: &Fixture, managed: bool, launch_failure: bool, scoped_admission: bool,
    prepare: impl FnOnce(&Path)) -> (MaintenanceJournal, Option<Vec<u8>>) {
    let (request, original_pointer) = p17_recovery_request(fixture, managed, ("0.1.0", "0.1.0"));
    prepare(&request.data_root);
    let applied = apply_p17_recovery_fixture(&request, scoped_admission, admit_synthetic_p17_recovery, |_| Ok(()),
        |_| if launch_failure { Err("fixture.p17_launch_failure".into()) } else { Ok(()) });
    let journal = if launch_failure {
        assert!(applied.unwrap_err().contains("maintenance.committed_launch_failed:fixture.p17_launch_failure"));
        read_journal(&request.journal_path()).unwrap()
    } else { applied.unwrap() };
    assert_p17_fixture_commit(&journal);
    (journal, original_pointer)
}

fn p17_recovery_request(fixture: &Fixture, managed: bool, versions: (&str, &str)) -> (MaintenanceRequest, Option<Vec<u8>>) {
    let mut request = short_request(fixture);
    let original_pointer = if managed {
        let base = PortableRelease::read(request.installation_root()).unwrap().build_id.unwrap();
        let previous = fixture.short_package_at_version("p17", b"inert p17 slot", vec![base.clone()], versions.0);
        let old_build = previous.build_id.unwrap();
        let old_slot = activation::slot_path(request.installation_root(), activation::SHORT_STARTUP_PROTOCOL, &old_build).unwrap();
        fs::create_dir_all(&old_slot).unwrap();
        tree::copy_tree(&fixture.0.join("p17"), &old_slot, false).unwrap();
        let initial = ActiveRelease { schema_version: 2, installation_root: request.installation_root().to_path_buf(),
            data_root: request.data_root.clone(), base_build_id: base, active_build_id: Some(old_build.clone()),
            previous_build_id: None, session_id: "a".repeat(64) };
        // Preserve noncanonical JSON bytes as well as the selected build.
        let raw = serde_json::to_vec(&initial).unwrap();
        tree::durable_write_bytes(&request.installation_root().join(activation::ACTIVE_RELEASE_FILE), &raw).unwrap();
        let candidate = fixture.short_package_at_version("bootstrap", b"inert bootstrap slot", vec![old_build], versions.1);
        request.program_root = old_slot;
        request.candidate_root = fixture.0.join("bootstrap");
        request.expected_build_id = candidate.build_id.unwrap();
        Some(raw)
    } else { None };
    let person = "a".repeat(64);
    let package = request.data_root.join("identities").join(&person).join("formal.yid");
    p17_inert_identity_files(package.parent().unwrap());
    tree::write_json(&request.data_root.join("identities/catalog.json"), &serde_json::json!({
        "registry_version": 1, "default_person_id": person, "identities": [{"person_id": person, "package_path": package}]
    })).unwrap();
    fs::create_dir_all(request.data_root.join("postgres/cluster")).unwrap();
    fs::write(request.data_root.join("postgres/cluster/PG_VERSION"), b"17\n").unwrap();
    fs::write(request.data_root.join("postgres/cluster/fixture-ledger"), b"schema 35 synthetic").unwrap();
    fs::create_dir(fixture.0.join("external-runtime")).unwrap();
    fs::write(fixture.0.join("external-runtime/shared-environment"), b"never part of Data").unwrap();
    (request, original_pointer)
}

fn apply_p17_recovery_fixture(request: &MaintenanceRequest, scoped_admission: bool,
    classify: impl Fn(&PortableRelease, &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition>,
    before_commit: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    // The fixture substitutes the App and database; backup, activation, and recovery use real cold I/O.
    let inspect = |_: &Path, _: &Path, transition| {
        assert_eq!(transition, ProgramOnlyTransition::ReviewedP17DeferredServerMigration);
        Ok(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,
        "block_reasons":[],"supported_design_layout":5,"database_validation":"authenticated_owner_startup",
        "custom_sql_schema_matching_required":false}))
    };
    apply_update_with_approval(request, None, Duration::ZERO, UpdateEntry::Generic, |path, journal, timeout, format| {
        apply_cold_with_precommit_approval(path, journal, timeout, scoped_admission.then_some(format), None, None, None,
            classify, inspect, |_| Ok(()), before_commit, remove_pending_update, launch)
    })
}

fn assert_p17_fixture_commit(journal: &MaintenanceJournal) {
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.retains_deferred_owner_backup());
    assert_eq!(journal.program_only_validation.as_ref().unwrap().scope, P17_BOOTSTRAP_SCOPE);
    assert!(!journal.program_only_validation.as_ref().unwrap().owner_contracts_unchanged);
    assert!(!journal.program_only_validation.as_ref().unwrap().authenticated_owner_readback_performed);
}

fn admit_synthetic_p17_recovery(candidate: &PortableRelease, previous: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
    assert_eq!(candidate.classify_program_only_transition(previous)?, ProgramOnlyTransition::SameContract);
    Ok(ProgramOnlyTransition::ReviewedP17DeferredServerMigration)
}

fn p17_webview_member_evidence(path: &Path, directory: bool) -> (u64, u64, [u8; 32]) {
    use std::os::windows::fs::OpenOptionsExt;
    use yichen_file_native::NativeDirectory;

    let file = fs::OpenOptions::new().access_mode(0x80).share_mode(7).custom_flags(0x0220_0000)
        .open(path).unwrap(); // Attribute-only evidence for the fixture; not an update requirement.
    let identity = winapi_util::file::information(&file).unwrap();
    let parent = NativeDirectory::open_trusted(path.parent().unwrap()).unwrap();
    let dacl = parent.capture_child_copy_security(path.file_name().unwrap(), directory).unwrap().dacl_fingerprint();
    (identity.volume_serial_number(), identity.file_index(), dacl)
}

const P17_DIRECT_SOURCE: &str = "0.1.2";
// The real catalog proof below is for the regular 0.1.8 target, never the current Setup.
const P17_DIRECT_IO_TARGET: &str = "0.1.8";
const NO_VARY_SEARCH_CACHE: &str = "Cache/No_Vary_Search";

fn reviewed_p17_direct_transition() -> ProgramOnlyTransition {
    use crate::manifest::MAX_MANIFEST_BYTES;

    let packed = include_bytes!("../../tests/fixtures/p17-0.1.2/yichen-release-manifest.json.gz");
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(packed.as_slice()).take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut raw).unwrap();
    let previous = PortableRelease::decode_manifest(&raw).unwrap();
    assert_eq!(previous.version, P17_DIRECT_SOURCE);
    let classify = crate::manifest::p17_bootstrap::reviewed_regular_p17_catalog;
    let transition = classify(&previous).unwrap();
    assert_eq!(transition, ProgramOnlyTransition::ReviewedP17DeferredServerMigration);
    raw.push(b'\n');
    let unreviewed = PortableRelease::decode_manifest(&raw).unwrap();
    assert_eq!(classify(&unreviewed).unwrap_err(),
        "maintenance.compatible_combination_not_approved", "version and build ID alone cannot admit a source");
    transition
}

fn direct_p17_fixture_admission(transition: ProgramOnlyTransition)
    -> impl Fn(&PortableRelease, &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> + Copy {
    move |candidate, previous| {
        // Model the already-reviewed transition with inert same-contract payloads only for NTFS I/O.
        assert_eq!(previous.version, P17_DIRECT_SOURCE);
        assert_eq!(candidate.version, P17_DIRECT_IO_TARGET);
        assert_eq!(candidate.distribution, "portable-test-candidate");
        assert_eq!(candidate.classify_program_only_transition(previous)?, ProgramOnlyTransition::SameContract);
        Ok(transition)
    }
}

#[test]
fn internal_p17_direct_upgrade_and_recovery_preserve_unreadable_webview_cache() {
    use crate::data_scope::tests::{DenyFixtureRead, SHARED_DICTIONARY_DB_FILES, profile_root};

    let classify = direct_p17_fixture_admission(reviewed_p17_direct_transition());
    for fail_before_commit in [false, true] {
        let fixture = Fixture::new();
        let (request, original_pointer) = p17_recovery_request(&fixture, true, (P17_DIRECT_SOURCE, P17_DIRECT_IO_TARGET));
        let original_pointer = original_pointer.unwrap();
        let profile = profile_root(&request.data_root);
        let cache = profile.join(NO_VARY_SEARCH_CACHE);
        let body = cache.join("index.bin");
        let dictionary_cache = profile.join("Shared Dictionary/cache");
        let dictionary_body = dictionary_cache.join("body.bin");
        let dictionary_files = SHARED_DICTIONARY_DB_FILES.map(|name| profile.join(name));
        let cookies = profile.join("Network/Cookies");
        let ledger = request.data_root.join("postgres/cluster/fixture-ledger");
        fs::create_dir_all(&cache).unwrap();
        fs::write(&body, b"cache before update").unwrap();
        fs::create_dir_all(&dictionary_cache).unwrap();
        fs::write(&dictionary_body, b"dictionary before update").unwrap();
        for file in &dictionary_files { fs::write(file, b"index before update").unwrap(); }
        fs::create_dir_all(cookies.parent().unwrap()).unwrap();
        fs::write(&cookies, b"login before update").unwrap();
        let retained_directories = [cache.as_path(), cache.parent().unwrap(), dictionary_cache.as_path(), dictionary_cache.parent().unwrap()];
        let _denied = [DenyFixtureRead::new(&cache, false), DenyFixtureRead::new(&dictionary_cache, false)];
        let denied_dictionary_files = dictionary_files.iter().map(|file| DenyFixtureRead::new(file, false)).collect::<Vec<_>>();
        let evidence = || retained_directories.into_iter().map(|path| p17_webview_member_evidence(path, true))
            .chain(dictionary_files.iter().map(|path| p17_webview_member_evidence(path, false))).collect::<Vec<_>>();
        let assert_denied = || {
            for path in [&cache, &dictionary_cache] {
                assert_eq!(fs::read_dir(path).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            }
            for file in &dictionary_files {
                assert_eq!(fs::read(file).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            }
        };
        let assert_not_copied = |profile: &Path| {
            for name in [NO_VARY_SEARCH_CACHE, "Shared Dictionary/cache"].into_iter().chain(SHARED_DICTIONARY_DB_FILES) {
                assert!(!profile.join(name).exists(), "cache member copied: {name}");
            }
        };
        let before = evidence();
        assert_denied();

        let journal = apply_p17_recovery_fixture(&request, true, classify, |_| {
            if fail_before_commit {
                fs::write(&body, b"cache during rollback").unwrap();
                fs::write(&dictionary_body, b"dictionary during rollback").unwrap();
                for file in &dictionary_files { fs::write(file, b"index during rollback").unwrap(); }
                Err("fixture.p17_precommit_failure".into())
            } else { Ok(()) }
        }, |_| { assert!(!fail_before_commit, "rolled-back update must never launch"); Ok(()) }).unwrap();
        assert_eq!(journal.previous_version, P17_DIRECT_SOURCE);
        assert_eq!(journal.candidate_version, P17_DIRECT_IO_TARGET);
        let path = request.journal_path();
        let session = path.parent().unwrap();
        let backup_profile = profile_root(&session.join("old-data"));
        let inventory: ScopedBackupInventory<BackupInventory> = serde_json::from_reader(
            fs::File::open(session.join(INVENTORY_FILE)).unwrap()).unwrap();
        assert_eq!(inventory.schema_version, 2);
        assert_eq!(inventory.data_scope, BackupDataScope::IdentityWebviewLocalExceptionsV3);
        assert_not_copied(&backup_profile);
        assert_eq!(fs::read(backup_profile.join("Network/Cookies")).unwrap(), b"login before update");
        assert_eq!(evidence(), before, "cold update and precommit rollback leave directory identity and DACL untouched");
        assert_denied();
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert_eq!(fs::read(&cookies).unwrap(), b"login before update");
        assert_eq!(fs::read(&ledger).unwrap(), b"schema 35 synthetic");
        let selected = || activation::read_active_record(request.installation_root(), None).unwrap().unwrap();

        if fail_before_commit {
            assert_eq!(journal.phase, MaintenancePhase::RolledBack);
            assert_eq!(journal.error_code.as_deref(), Some("fixture.p17_precommit_failure"));
            assert_eq!(selected().1, original_pointer);
            assert_eq!(fs::read(&body).unwrap(), b"cache during rollback");
            assert_eq!(fs::read(&dictionary_body).unwrap(), b"dictionary during rollback");
            drop(denied_dictionary_files);
            for file in &dictionary_files { assert_eq!(fs::read(file).unwrap(), b"index during rollback"); }
            continue;
        }
        assert_p17_fixture_commit(&journal);
        assert_eq!(selected().0.active_build_id.as_deref(), Some(request.expected_build_id.as_str()));
        assert_eq!(fs::read(&body).unwrap(), b"cache before update");

        fs::write(&body, b"cache after update").unwrap();
        fs::write(cache.join("new-entry.bin"), b"new live cache entry").unwrap();
        fs::write(&dictionary_body, b"dictionary after update").unwrap();
        for file in &dictionary_files { fs::write(file, b"index after update").unwrap(); }
        fs::write(&cookies, b"login after update").unwrap();
        fs::write(&ledger, b"schema 36 synthetic").unwrap();
        p17_recovery::recover_with(&path, &sha256_file(&path).unwrap(), Duration::ZERO, classify, |_| Ok(())).unwrap();
        assert_eq!(selected().1, original_pointer);
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert_eq!(evidence(), before, "P17 recovery must not replace the retained directory or its parent");
        assert_denied();
        assert_eq!(fs::read(&body).unwrap(), b"cache after update");
        assert_eq!(fs::read(cache.join("new-entry.bin")).unwrap(), b"new live cache entry");
        assert_eq!(fs::read(&dictionary_body).unwrap(), b"dictionary after update");
        drop(denied_dictionary_files);
        for file in &dictionary_files { assert_eq!(fs::read(file).unwrap(), b"index after update"); }
        assert_eq!(fs::read(&cookies).unwrap(), b"login before update");
        assert_eq!(fs::read(&ledger).unwrap(), b"schema 35 synthetic");
        let recovery = session.join("p17-recovery");
        let failed_profile = profile_root(&recovery.join("failed-data"));
        assert_not_copied(&failed_profile);
        assert_eq!(fs::read(failed_profile.join("Network/Cookies")).unwrap(), b"login after update");
        let receipt: serde_json::Value = serde_json::from_reader(fs::File::open(recovery.join("restored.json")).unwrap()).unwrap();
        assert_eq!(receipt["data_scope"], "identity_webview_local_exceptions_v3");
    }
}

#[test]
fn internal_p17_direct_upgrade_rejects_unreadable_unknown_webview_members() {
    use crate::data_scope::tests::{DenyFixtureRead, SHARED_DICTIONARY_DB_FILES, profile_root};

    let classify = direct_p17_fixture_admission(reviewed_p17_direct_transition());
    for (is_directory, known, unknown_name, error_code, operation) in [
        (true, NO_VARY_SEARCH_CACHE, "No_Vary_Search.old", "maintenance.directory_unreadable", "read_directory"),
        (false, SHARED_DICTIONARY_DB_FILES[0], "db.bak", "maintenance.file_unreadable", "open_file"),
    ] {
        let fixture = Fixture::new();
        let (request, original_pointer) = p17_recovery_request(&fixture, true, (P17_DIRECT_SOURCE, P17_DIRECT_IO_TARGET));
        let known = profile_root(&request.data_root).join(known);
        let unknown = known.with_file_name(unknown_name);
        let members = [&known, &unknown];
        let body = |member: &Path| if is_directory { member.join("body.bin") } else { member.to_path_buf() };
        for member in members {
            let file = body(member);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b"do not touch").unwrap();
        }
        let denied = members.map(|member| DenyFixtureRead::new(member, false));
        let assert_denied = |member: &Path| {
            let error = if is_directory { fs::read_dir(member).unwrap_err() } else { fs::read(member).unwrap_err() };
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        };
        let before = members.map(|member| {
            assert_denied(member);
            p17_webview_member_evidence(member, is_directory)
        });
        let error = apply_p17_recovery_fixture(&request, true, classify, |_| panic!("blocked update must never reach commit"),
            |_| panic!("blocked update must never launch")).unwrap_err();
        let expected = format!("{error_code}:scope=data:relative_path={:?}:operation={operation}",
            unknown.strip_prefix(&request.data_root).unwrap());
        assert!(error.starts_with(&expected), "{error}");
        let path = request.journal_path();
        let blocked = read_journal(&path).unwrap();
        assert_eq!(blocked.phase, MaintenancePhase::Blocked);
        assert!(blocked.inventory_sha256.is_none() && blocked.recovery_point.is_none() && blocked.activation.is_none());
        let old_data = path.parent().unwrap().join("old-data");
        if is_directory { assert!(!old_data.exists()); }
        else if old_data.exists() { assert!(fs::read_dir(old_data).unwrap().next().is_none()); }
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap().unwrap().1, original_pointer.unwrap());
        let slot = activation::slot_path(request.installation_root(), activation::SHORT_STARTUP_PROTOCOL, &request.expected_build_id).unwrap();
        assert!(!slot.exists());
        assert_eq!(members.map(|member| p17_webview_member_evidence(member, is_directory)), before);
        for member in members { assert_denied(member); }
        drop(denied);
        for member in members { assert_eq!(fs::read(body(member)).unwrap(), b"do not touch"); }
    }
}

#[test]
fn internal_p17_recovery_preserves_live_identity_webview_disk_cache() {
    for (scope, token) in [
        (BackupDataScope::IdentityWebviewLocalExceptionsV1, "identity_webview_local_exceptions_v1"),
        (BackupDataScope::IdentityWebviewLocalExceptionsV2, "identity_webview_local_exceptions_v2"),
    ] {
        assert_p17_historical_webview_recovery(scope, token);
    }
}

fn assert_p17_historical_webview_recovery(scope: BackupDataScope, token: &str) {
    use crate::data_scope::tests::{CACHE_PATHS, DenyFixtureRead, NETWORK_TEMPS, SHARED_DICTIONARY_DB_FILES, profile_root};
    let fixture = Fixture::new();
    let mut denied = Vec::new();
    let (mut journal, original_pointer) = p17_recovery_fixture_with(&fixture, true, false, true, |data| {
        let profile = profile_root(data);
        for leaf in CACHE_PATHS {
            let dir = profile.join(leaf);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("body"), b"pre-upgrade cache").unwrap();
            denied.push(DenyFixtureRead::new(&dir, false));
        }
        fs::create_dir_all(profile.join("Network")).unwrap();
        for leaf in NETWORK_TEMPS {
            let file = profile.join(leaf);
            fs::write(&file, b"pre-upgrade security temp").unwrap();
            denied.push(DenyFixtureRead::new(&file, false));
        }
        fs::write(profile.join("Network/Cookies"), b"original login bytes").unwrap();
        fs::write(profile.join("History"), b"original history").unwrap();
        fs::write(profile.join("Cache/unknown-owner.bin"), b"original ordinary sibling").unwrap();
    });
    let path = journal.request.journal_path();
    let session = path.parent().unwrap();
    // The snapshot contains no later exceptions. Replay it under each historical scope.
    let inventory_path = session.join(INVENTORY_FILE);
    let mut stored: ScopedBackupInventory<BackupInventory> = serde_json::from_reader(fs::File::open(&inventory_path).unwrap()).unwrap();
    assert_eq!(stored.data_scope, BackupDataScope::IdentityWebviewLocalExceptionsV3);
    stored.data_scope = scope;
    tree::write_json(&inventory_path, &stored).unwrap();
    journal.inventory_sha256 = Some(sha256_file(&inventory_path).unwrap());
    save_journal(&path, &mut journal, MaintenancePhase::ActivatedWithoutDataMigration).unwrap();
    let digest = sha256_file(&path).unwrap();
    let request = &journal.request;
    let profile = profile_root(&request.data_root);
    let backup_profile = profile_root(&session.join("old-data"));
    for leaf in CACHE_PATHS { assert!(!backup_profile.join(leaf).exists()); }
    for leaf in NETWORK_TEMPS { assert!(!backup_profile.join(leaf).exists()); }
    let observed = || CACHE_PATHS.into_iter().map(|leaf| (profile.join(leaf), true))
        .chain(NETWORK_TEMPS.into_iter().map(|leaf| (profile.join(leaf), false)))
        .chain(["Cache", "Shared Dictionary", "Network"].into_iter().map(|leaf| (profile.join(leaf), true)))
        .chain(std::iter::once((profile.clone(), true)))
        .map(|(path, directory)| p17_webview_member_evidence(&path, directory)).collect::<Vec<_>>();
    let before = observed();
    for leaf in CACHE_PATHS { fs::write(profile.join(leaf).join("body"), b"current disk cache").unwrap(); }
    for leaf in NETWORK_TEMPS { fs::write(profile.join(leaf), b"current security temp").unwrap(); }
    fs::write(profile.join("Network/Cookies"), b"changed login bytes").unwrap();
    fs::write(profile.join("History"), b"changed history").unwrap();
    fs::write(profile.join("Cache/unknown-owner.bin"), b"changed ordinary sibling").unwrap();
    let dictionary_db = SHARED_DICTIONARY_DB_FILES[0];
    fs::write(profile.join(dictionary_db), b"created after this historical snapshot").unwrap();

    p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(())).unwrap();
    assert_eq!(observed(), before, "exact retained objects and their ancestors keep their DACL and identity");
    for leaf in CACHE_PATHS { assert_eq!(fs::read_dir(profile.join(leaf)).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied); }
    for leaf in NETWORK_TEMPS { assert_eq!(fs::read(profile.join(leaf)).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied); }
    drop(denied);
    for leaf in CACHE_PATHS { assert_eq!(fs::read(profile.join(leaf).join("body")).unwrap(), b"current disk cache"); }
    for leaf in NETWORK_TEMPS { assert_eq!(fs::read(profile.join(leaf)).unwrap(), b"current security temp"); }
    assert_eq!(fs::read(profile.join("Network/Cookies")).unwrap(), b"original login bytes");
    assert_eq!(fs::read(profile.join("History")).unwrap(), b"original history");
    assert_eq!(fs::read(profile.join("Cache/unknown-owner.bin")).unwrap(), b"original ordinary sibling");
    assert!(!profile.join(dictionary_db).exists(), "the historical recovery point must not retain the newer file exception");
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap().unwrap().1, original_pointer.unwrap());

    let recovery = session.join("p17-recovery");
    let failed_profile = profile_root(&recovery.join("failed-data"));
    assert_eq!(fs::read(failed_profile.join("Network/Cookies")).unwrap(), b"changed login bytes");
    assert_eq!(fs::read(failed_profile.join(dictionary_db)).unwrap(), b"created after this historical snapshot");
    for leaf in CACHE_PATHS { assert!(!failed_profile.join(leaf).exists()); }
    for leaf in NETWORK_TEMPS { assert!(!failed_profile.join(leaf).exists()); }
    let receipt: serde_json::Value = serde_json::from_slice(&fs::read(recovery.join("restored.json")).unwrap()).unwrap();
    assert_eq!(receipt["data_scope"], token);
}

#[test]
fn special_profile_inventory_recovery_keeps_the_live_opaque_root_and_restores_siblings() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new();
    let (mut journal, original) = p17_recovery_fixture_with(&fixture, true, false, true, |_| {});
    let path = journal.request.journal_path();
    let session = path.parent().unwrap();
    let inventory_path = session.join(INVENTORY_FILE);
    let mut stored: ScopedBackupInventory<BackupInventory> = serde_json::from_reader(fs::File::open(&inventory_path).unwrap()).unwrap();
    stored.data_scope = BackupDataScope::IdentityWebviewProfileRetainedV1;
    tree::write_json(&inventory_path, &stored).unwrap();
    journal.inventory_sha256 = Some(sha256_file(&inventory_path).unwrap());
    save_journal(&path, &mut journal, MaintenancePhase::ActivatedWithoutDataMigration).unwrap();
    let digest = sha256_file(&path).unwrap();
    let data = &journal.request.data_root;
    let relative = format!("identities/{}/browser-profile", "a".repeat(64));
    let profile = data.join(&relative);
    fs::create_dir(&profile).unwrap();
    let cookie = profile.join("Cookies");
    fs::write(&cookie, b"post-upgrade retained browser bytes").unwrap();
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&cookie).unwrap();
    let before = p17_webview_member_evidence(&profile, true);
    let ledger = data.join("postgres/cluster/fixture-ledger");
    fs::write(&ledger, b"changed owner data").unwrap();

    p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(())).unwrap();
    assert_eq!(p17_webview_member_evidence(&profile, true), before);
    assert_eq!(fs::read(&ledger).unwrap(), b"schema 35 synthetic");
    assert!(!session.join("p17-recovery/failed-data").join(&relative).exists());
    assert_eq!(activation::read_active_record(journal.request.installation_root(), None).unwrap().unwrap().1, original.unwrap());
    drop(lock);
    assert_eq!(fs::read(cookie).unwrap(), b"post-upgrade retained browser bytes");
}

#[test]
fn p17_scoped_recovery_unproved_retained_ancestor_fails_before_guard_and_clear() {
    use crate::data_scope::tests::{CACHE_PATHS, profile_root};
    let fixture = Fixture::new();
    let (journal, _) = p17_recovery_fixture_with(&fixture, true, false, true, |_| {});
    let request = &journal.request;
    let path = request.journal_path();
    let digest = sha256_file(&path).unwrap();
    let cache = profile_root(&request.data_root).join(CACHE_PATHS[0]);
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("body"), b"newly created cache subtree").unwrap();
    let active = activation::read_active_record(request.installation_root(), None).unwrap();
    assert_eq!(p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(())).unwrap_err(),
        "maintenance.p17_recovery_retained_webview_anchor_unproved");
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert!(!path.parent().unwrap().join("p17-recovery/failed-data").exists());
    assert_eq!(fs::read(cache.join("body")).unwrap(), b"newly created cache subtree");
    assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), active);
}

#[test]
fn p17_explicit_recovery_preserves_failed_data_and_raw_selection_even_after_interruption() {
    use p17_recovery::RecoveryCheckpoint as Checkpoint;

    let fixture = Fixture::new();
    let (journal, original_pointer) = p17_recovery_fixture(&fixture, true, false);
    let original_pointer = original_pointer.unwrap();
    let request = &journal.request;
    let path = request.journal_path();
    let digest = sha256_file(&path).unwrap();
    let ledger = request.data_root.join("postgres/cluster/fixture-ledger");
    fs::write(&ledger, b"schema 36 synthetic with new owner changes").unwrap();
    let new_file = request.data_root.join("schema36-only");
    fs::write(request.data_root.join("system/changed-after-start.json"), b"new system member").unwrap();
    fs::write(&new_file, b"preserve failed additions").unwrap();
    let mut permissions = fs::metadata(&new_file).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&new_file, permissions).unwrap();
    let selected = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
    let failed_slot = activation::resource_for(request.installation_root(), Some(&selected.0)).unwrap();
    assert_eq!(activation::inspect_short_slot(request.installation_root(), &"d".repeat(64), Some(&selected.0)).unwrap_err(),
        "maintenance.release_retention_action_required");
    assert_eq!(recover_p17_bootstrap(&path, &digest, Duration::ZERO).unwrap_err(), "maintenance.p17_recovery_manifest_unproved");
    let restore = |checkpoint: &mut dyn FnMut(Checkpoint) -> MaintenanceResult<()>| p17_recovery::recover_with(&path, &digest, Duration::ZERO,
        admit_synthetic_p17_recovery, checkpoint);
    assert_eq!(restore(&mut |point| if point == Checkpoint::DataCleared {
        Err("fixture.interrupted_after_clear".into())
    } else { Ok(()) }).unwrap_err(), "fixture.interrupted_after_clear");
    assert_eq!(rollback_update(&path, Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
    assert!(complete_program_only_update(&path, Duration::ZERO).is_err());
    let launcher = request.installation_root().join("yichen.exe");
    assert_eq!(activation::resolve_startup(&launcher, None).unwrap_err(), "maintenance.pending_startup_blocked_use_independent_helper");
    assert!(!ledger.exists());
    let recovery = path.parent().unwrap().join("p17-recovery");
    assert_eq!(fs::read(recovery.join("failed-data/postgres/cluster/fixture-ledger")).unwrap(), b"schema 36 synthetic with new owner changes");
    assert_eq!(fs::read(recovery.join("failed-data/schema36-only")).unwrap(), b"preserve failed additions");
    assert_eq!(fs::read(recovery.join("failed-active-release.json")).unwrap(), selected.1);

    let pointer_next = request.installation_root().join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json");
    assert_eq!(restore(&mut |point| if point == Checkpoint::DataRestored {
        tree::durable_write_bytes(&pointer_next, &original_pointer)?;
        Err("fixture.interrupted_pointer_publication".into())
    } else { Ok(()) }).unwrap_err(), "fixture.interrupted_pointer_publication");
    assert!(pointer_next.is_file());
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap().unwrap(), selected);
    assert_eq!(restore(&mut |point| if point == Checkpoint::ReceiptPublished {
        Err("fixture.interrupted_pending_cleanup".into())
    } else { Ok(()) }).unwrap_err(), "fixture.interrupted_pending_cleanup");
    assert!(!pointer_next.exists());
    assert!(request.data_root.join(PENDING_FILE).is_file());
    assert!(recovery.join("restored.json").is_file());
    restore(&mut |_| Ok(())).unwrap();
    let receipt: serde_json::Value = serde_json::from_slice(&fs::read(recovery.join("restored.json")).unwrap()).unwrap();
    assert_eq!(receipt["source_journal_sha256"], digest);
    assert_eq!(receipt["application_started"], false);
    assert_eq!(receipt["authenticated_owner_readback_performed"], false);
    assert_eq!(receipt["original_activation_was_present"], true);
    assert_eq!(sha256_file(&path).unwrap(), digest, "original committed journal is immutable");
    assert_eq!(fs::read(&ledger).unwrap(), b"schema 35 synthetic");
    assert!(!new_file.exists());
    assert!(!request.data_root.join("system/changed-after-start.json").exists());
    assert!(fs::read_dir(request.data_root.join("system")).unwrap().all(|item|
        !item.unwrap().file_name().to_string_lossy().starts_with("p17-recovery-stage-")));
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap().unwrap().1, original_pointer);
    assert_eq!(activation::resolve_startup(&launcher, None).unwrap().resource_root, request.program_root);
    assert!(failed_slot.join("yichen.exe").is_file());
    assert_eq!(fs::read(request.installation_root().join("resource-data/opaque.bin")).unwrap(), b"original external library");
    assert_eq!(fs::read(fixture.0.join("external-runtime/shared-environment")).unwrap(), b"never part of Data");
    assert_eq!(fs::read(path.parent().unwrap().join("old-data/postgres/cluster/fixture-ledger")).unwrap(), b"schema 35 synthetic");
    assert!(restore(&mut |_| Ok(())).is_err(), "a completed recovery must not replay");
}

#[test]
fn p17_explicit_recovery_refuses_unrelated_transaction_identity_pending_and_changed_backup() {
    let fixture = Fixture::new();
    let (journal, original) = p17_recovery_fixture(&fixture, false, true);
    assert!(original.is_none());
    let request = &journal.request;
    let path = request.journal_path();
    let digest = sha256_file(&path).unwrap();
    assert_eq!(rollback_update(&path, Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
    let restore = |digest: &str| p17_recovery::recover_with(&path, digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(()));
    let ledger = request.data_root.join("postgres/cluster/fixture-ledger");
    fs::write(&ledger, b"post-start synthetic").unwrap();
    assert_eq!(restore(&"e".repeat(64)).unwrap_err(), "maintenance.p17_recovery_journal_changed");
    let candidate = &journal.activation.as_ref().unwrap().candidate;
    let mut other = candidate.clone();
    other.session_id = "c".repeat(64);
    activation::write_active_release(request.installation_root(), &other).unwrap();
    assert_eq!(restore(&digest).unwrap_err(), "maintenance.p17_recovery_active_release_changed");
    activation::write_active_release(request.installation_root(), candidate).unwrap();

    let pending = request.data_root.join(PENDING_FILE);
    tree::write_json(&pending, &serde_json::json!({"schema_version":1,"unrelated":"newer transaction"})).unwrap();
    assert_eq!(restore(&digest).unwrap_err(), "maintenance.previous_update_unresolved");
    fs::remove_file(pending).unwrap();

    let catalog_path = request.data_root.join("identities/catalog.json");
    let catalog = fs::read(&catalog_path).unwrap();
    let mut new_catalog: serde_json::Value = serde_json::from_slice(&catalog).unwrap();
    let new_person = "b".repeat(64);
    let new_identity = request.data_root.join("identities").join(&new_person).join("formal.yid");
    p17_inert_identity_files(new_identity.parent().unwrap());
    new_catalog["identities"].as_array_mut().unwrap().push(serde_json::json!({"person_id":new_person,"package_path":new_identity}));
    new_catalog["default_person_id"] = new_person.into();
    tree::write_json(&catalog_path, &new_catalog).unwrap();
    assert_eq!(restore(&digest).unwrap_err(), "maintenance.p17_recovery_identity_changed");
    fs::write(&catalog_path, catalog).unwrap();

    for name in ["profile.json", "current.ydevice"] {
        let authority = request.data_root.join("identities").join("a".repeat(64)).join(name);
        let before = fs::read(&authority).unwrap();
        fs::write(&authority, b"same person, different local authority").unwrap();
        assert_eq!(restore(&digest).unwrap_err(), "maintenance.p17_recovery_identity_changed");
        fs::write(authority, before).unwrap();
    }

    let inventory_path = path.parent().unwrap().join(INVENTORY_FILE);
    let inventory = fs::read(&inventory_path).unwrap();
    let mut different_bytes = inventory.clone();
    different_bytes.push(b' '); // Same JSON meaning does not authenticate changed bytes.
    fs::write(&inventory_path, different_bytes).unwrap();
    assert_eq!(restore(&digest).unwrap_err(), "maintenance.backup_inventory_changed");
    fs::write(&inventory_path, inventory).unwrap();

    let old_ledger = path.parent().unwrap().join("old-data/postgres/cluster/fixture-ledger");
    fs::write(old_ledger, b"schema 99 synthetic").unwrap();
    assert_eq!(restore(&digest).unwrap_err(), "maintenance.backup_file_changed");
    assert_eq!(fs::read(&ledger).unwrap(), b"post-start synthetic");
    assert!(fs::read_dir(path.parent().unwrap().join("p17-recovery")).unwrap().next().is_none());
}

#[test]
fn p17_interrupted_preservation_leaves_live_data_and_both_programs_untouched() {
    let fixture = Fixture::new();
    let (journal, _) = p17_recovery_fixture(&fixture, false, false);
    let request = &journal.request;
    let path = request.journal_path();
    let digest = sha256_file(&path).unwrap();
    let ledger = request.data_root.join("postgres/cluster/fixture-ledger");
    fs::write(&ledger, b"failed data after launch").unwrap();
    let active = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
    let restore = || p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(()));
    assert!(crate::copy_security::with_security_failure(restore).unwrap_err().contains("injected_test_failure"));
    assert_eq!(restore().unwrap_err(), "maintenance.p17_recovery_exists_inspect_preserved_state");
    assert_eq!(fs::read(&ledger).unwrap(), b"failed data after launch");
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap().unwrap(), active);
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert!(!path.parent().unwrap().join("p17-recovery/restored.json").exists());
}

#[test]
fn p17_recovery_never_removes_replaced_same_name_or_replays_an_uncertain_copy() {
    use p17_recovery::RecoveryCheckpoint as Checkpoint;

    for fault in [Checkpoint::GuardPublished, Checkpoint::DataRestoreStarted] {
        let fixture = Fixture::new();
        let (journal, _) = p17_recovery_fixture(&fixture, false, false);
        let request = &journal.request;
        let path = request.journal_path();
        let digest = sha256_file(&path).unwrap();
        let live = request.data_root.join("opaque.bin");
        let before = fs::read(&live).unwrap();
        let partial = b"unknown partial bytes".as_slice();
        assert_eq!(p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |point| {
            if point != fault { return Ok(()); }
            if fault == Checkpoint::GuardPublished {
                fs::rename(&live, fixture.0.join("replaced-live-original.bin")).unwrap();
                fs::write(&live, &before).unwrap();
            } else {
                fs::write(&live, partial).unwrap();
            }
            Err("fixture.interrupted_recovery".into())
        }).unwrap_err(), "fixture.interrupted_recovery");
        let err = p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(())).unwrap_err();
        if fault == Checkpoint::GuardPublished {
            assert_eq!(err, "maintenance.p17_recovery_live_member_changed");
            assert_eq!(fs::read(&live).unwrap(), before);
            assert!(request.data_root.join("postgres/cluster/fixture-ledger").is_file(), "preflight precedes all removals");
        } else {
            assert!(err.starts_with("maintenance.p17_recovery_copy_outcome_unproved:"), "{err}");
            assert_eq!(fs::read(&live).unwrap(), partial);
        }
        assert!(request.data_root.join(PENDING_FILE).is_file());
        assert_eq!(activation::read_active_release(request.installation_root()).unwrap().unwrap(), journal.activation.as_ref().unwrap().candidate);
        assert_eq!(fs::read(path.parent().unwrap().join("p17-recovery/failed-data/opaque.bin")).unwrap(), before);
        assert!(!path.parent().unwrap().join("p17-recovery/restored.json").exists());
    }
}

#[test]
fn p17_restore_no_replace_keeps_a_file_created_after_clear() {
    use p17_recovery::RecoveryCheckpoint as Checkpoint;

    let fixture = Fixture::new();
    let (journal, _) = p17_recovery_fixture(&fixture, false, false);
    let request = &journal.request;
    let path = request.journal_path();
    let digest = sha256_file(&path).unwrap();
    let collision = request.data_root.join("opaque.bin");
    let foreign = b"foreign bytes created after clear";
    let error = p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |point| {
        if point == Checkpoint::DataRestoreStarted { fs::write(&collision, foreign).unwrap(); }
        Ok(())
    }).unwrap_err();
    assert_eq!(error, "maintenance.p17_recovery_no_replace_publish_failed");
    assert_eq!(fs::read(&collision).unwrap(), foreign);
    let error = p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(())).unwrap_err();
    assert!(error.starts_with("maintenance.p17_recovery_copy_outcome_unproved:"));
    assert_eq!(fs::read(&collision).unwrap(), foreign);
    assert!(request.data_root.join(PENDING_FILE).is_file());
    assert!(!path.parent().unwrap().join("p17-recovery/restored.json").exists());
}

#[test]
fn p17_recovery_does_not_remove_live_data_when_its_preserved_copy_is_changed() {
    use p17_recovery::RecoveryCheckpoint as Checkpoint;

    let fixture = Fixture::new();
    let (journal, _) = p17_recovery_fixture(&fixture, false, false);
    let request = &journal.request;
    let path = request.journal_path();
    let digest = sha256_file(&path).unwrap();
    let unique = request.data_root.join("after-schema-36.txt");
    fs::write(&unique, b"not in the old snapshot").unwrap();
    let preserved = path.parent().unwrap().join("p17-recovery/failed-data/after-schema-36.txt");
    let error = p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |point| {
        if point == Checkpoint::GuardPublished { fs::write(&preserved, b"tampered failed copy").unwrap(); }
        Ok(())
    }).unwrap_err();
    assert_eq!(error, "maintenance.p17_recovery_preservation_changed");
    assert_eq!(fs::read(&unique).unwrap(), b"not in the old snapshot");
    assert!(request.data_root.join("opaque.bin").is_file());
    assert!(request.data_root.join(PENDING_FILE).is_file());
    assert!(!path.parent().unwrap().join("p17-recovery/restoring-data.json").exists());
}

#[test]
fn rollback_rechecks_terminal_phase_after_cold_ownership() {
    let fixture = Fixture::new();
    let request = short_request(&fixture);
    let mut journal = activate_inert(&request).unwrap();
    let path = request.journal_path();
    let original = activation::read_active_record(request.installation_root(), None).unwrap();
    save_journal(&path, &mut journal, MaintenancePhase::ReplacingProgram).unwrap();
    let pending = PendingUpdate { schema_version: 1, journal: path.clone(), session_id: request.session_id.clone(),
        build_id: request.expected_build_id.clone() };
    tree::durable_write_json(&request.data_root.join(PENDING_FILE), &pending).unwrap();
    assert_eq!(rollback_update_with(&path, Duration::ZERO, |path| {
        save_journal(path, &mut journal, MaintenancePhase::ActivatedWithoutDataMigration)
    }).unwrap_err(), "maintenance.rollback_not_available");
    assert_eq!(read_journal(&path).unwrap().phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), original);
    assert!(request.data_root.join(PENDING_FILE).is_file());
}

#[test]
fn post_upgrade_witness_matches_only_the_committed_running_installation() {
    let fixture = Fixture::new();
    let request = short_request(&fixture);
    let installation = request.installation_root();
    let launcher = installation.join("yichen.exe");
    assert!(activation::resolve_startup(&launcher, None).unwrap().committed_upgrade().is_none());

    let journal = activate_inert(&request).unwrap();
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.activation.as_ref().unwrap().candidate.previous_build_id.is_none());
    let forwarded = activation::resolve_startup(&launcher, None).unwrap();
    assert!(forwarded.forward_to_active);
    assert!(forwarded.committed_upgrade().is_none());
    let executable = forwarded.resource_root.join("yichen.exe");
    let startup = activation::resolve_startup(&executable, None).unwrap();
    assert_eq!(startup.installation_root, installation);
    assert_eq!(startup.data_root, request.data_root);
    let upgrade = startup.committed_upgrade().unwrap();
    assert_eq!(upgrade.session_id, request.session_id);
    assert_eq!(upgrade.build_id, request.expected_build_id);
    startup.verify_running_upgrade_executable(&executable).unwrap();
    assert!(startup.verify_running_upgrade_executable(&launcher).is_err());

    assert!(activation::resolve_startup(&executable, Some(&request.backup_root)).is_err());
    fs::write(&executable, b"different running executable bytes").unwrap();
    assert!(startup.verify_running_upgrade_executable(&executable).is_err());

    fs::write(request.data_root.join(PENDING_FILE), b"unresolved transaction").unwrap();
    assert_eq!(activation::resolve_startup(&executable, None).unwrap_err(),
        "maintenance.pending_startup_blocked_use_independent_helper");
}

#[test]
fn post_upgrade_excludes_a_same_build_selection() {
    let fixture = Fixture::new();
    let request = short_request(&fixture);
    let installation = request.installation_root();
    let base = PortableRelease::read(installation).unwrap().build_id.unwrap();
    let exact = fixture.short_package("exact", b"inert baseline", Vec::new());
    assert_eq!(exact.build_id.as_deref(), Some(base.as_str()));
    let slot = activation::prepare_release_slot(installation, activation::SHORT_STARTUP_PROTOCOL, &base).unwrap();
    tree::copy_tree(&fixture.0.join("exact"), &slot, false).unwrap();
    activation::write_active_release(installation, &ActiveRelease {
        schema_version: activation::SHORT_STARTUP_PROTOCOL,
        installation_root: installation.to_path_buf(),
        data_root: request.data_root.clone(),
        base_build_id: base.clone(),
        active_build_id: Some(base),
        previous_build_id: None,
        session_id: request.session_id.clone(),
    }).unwrap();
    let startup = activation::resolve_startup(&slot.join("yichen.exe"), None).unwrap();
    assert!(!startup.forward_to_active);
    assert!(startup.committed_upgrade().is_none());
}

#[test]
fn short_fresh_first_and_second_update_use_stable_entrypoints_and_full_build_ids() {
    let fixture = Fixture::new();
    let mut request = short_request(&fixture);
    let installation = request.installation_root().to_path_buf();
    let exe = installation.join("yichen.exe");
    let startup = activation::resolve_startup(&exe, None).unwrap();
    assert_eq!(startup.resource_root, installation);
    assert!(!startup.forward_to_active);
    let old_entrypoints = std::iter::once("yichen.exe").chain(activation::ROOT_SCRIPTS)
        .map(|name| (name, fs::read(installation.join(name)).unwrap())).collect::<Vec<_>>();
    let base = PortableRelease::read(&installation).unwrap().build_id.unwrap();

    let first = activate_inert(&request).unwrap();
    assert_eq!(first.schema_version, SHORT_JOURNAL);
    assert!(first.root_handoff.is_none());
    assert_eq!(first.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    let first_build = request.expected_build_id.clone();
    let first_root = installation.join(".r").join(&first_build[..16]);
    assert_eq!(activation::resolve_startup(&exe, None).unwrap().resource_root, first_root);
    let active = activation::read_active_release(&installation).unwrap().unwrap();
    assert_eq!(active.schema_version, 2);
    assert_eq!(active.base_build_id, base);
    assert_eq!(active.active_build_id.as_ref(), Some(&first_build));
    assert!(active.previous_build_id.is_none());
    let colliding = format!("{}{}", &first_build[..16], if first_build.ends_with('f') { "a".repeat(48) } else { "f".repeat(48) });
    assert_eq!(activation::inspect_short_slot(&installation, &colliding, Some(&active)),
        Err("maintenance.release_slot_already_exists".into()));
    let mut alias = active.clone();
    alias.active_build_id = Some(colliding);
    activation::write_active_release(&installation, &alias).unwrap();
    assert_eq!(activation::resolve_startup(&exe, None).unwrap_err(), "maintenance.activation_build_changed");
    activation::write_active_release(&installation, &active).unwrap();

    let next = fixture.short_package("candidate2", b"inert subsequent", vec![first_build.clone()]);
    request.program_root = first_root.clone();
    request.candidate_root = fixture.0.join("candidate2");
    request.expected_build_id = next.build_id.unwrap();
    request.session_id = "2".repeat(64);
    assert!(inspect_request(&request).unwrap().retention_offer.is_none());
    let second = activate_inert(&request).unwrap();
    assert!(second.root_handoff.is_none());
    let active = activation::read_active_release(&installation).unwrap().unwrap();
    let second_root = installation.join(".r").join(&request.expected_build_id[..16]);
    assert_eq!(active.previous_build_id.as_ref(), Some(&first_build));
    let startup = activation::resolve_startup(&exe, Some(&request.data_root)).unwrap();
    assert!(startup.forward_to_active);
    assert_eq!(startup.resource_root, second_root);
    assert_eq!(startup.data_root, request.data_root);
    assert!(!activation::resolve_startup(&second_root.join("yichen.exe"), None).unwrap().forward_to_active);
    assert_eq!(activation::resolve_startup(&first_root.join("yichen.exe"), None).unwrap_err(),
        "maintenance.inactive_release_startup_blocked");
    assert_eq!(crate::managed::ManagedContext::open(&installation).unwrap().resource_root, second_root);
    assert_eq!(read_journal(&request.journal_path()).unwrap().request.program_root, first_root);
    assert!(!installation.join("releases").exists());
    assert_eq!(activation::inspect_short_slot(&installation, &"f".repeat(64), Some(&active)),
        Err("maintenance.release_retention_action_required".into()));
    for (name, original) in old_entrypoints { assert_eq!(fs::read(installation.join(name)).unwrap(), original); }
    assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
    assert_eq!(fs::read(installation.join("resource-data/opaque.bin")).unwrap(), b"original external library");
}

#[test]
fn internal_upgrade_preserves_half_cleaned_v1_history_with_free_short_slot() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new();
    let request = short_request(&fixture);
    let prior = apply_update_with(&request, Duration::ZERO, |path, journal, _| {
        // Build an owned synthetic pre-V2 point with the same full-tree
        // inventory and control records as a committed short-slot upgrade.
        let session = path.parent().unwrap();
        let old_program = session.join("old-program");
        let old_data = session.join("old-data");
        let new_program = session.join("new-program");
        for root in [&old_program, &old_data, &new_program] { fs::create_dir(root).unwrap(); }
        tree::copy_payload_tree(&request.program_root, &old_program)?;
        tree::copy_tree(&request.data_root, &old_data, true)?;
        tree::copy_tree(&request.candidate_root, &new_program, false)?;
        let old_root = session.join(handoff::SAVE);
        fs::create_dir(&old_root).unwrap();
        fs::write(old_root.join("former-launcher.exe"), b"inert legacy root material").unwrap();
        crate::automatic_backup::record_copy(&old_root, &tree::inventory(&old_root, false)?)?;
        let previous = PortableRelease::read(&old_program)?;
        let (program, program_directories) = previous.verified_previous_snapshot(&old_program)?;
        let data = tree::inventory(&old_data, true)?;
        let inventory = BackupInventory { data_scope: BackupDataScope::Full, program, program_directories,
            data: hash_inventory_files(&old_data, data.files)?, data_directories: data.directories };
        let inventory_path = session.join(INVENTORY_FILE);
        tree::write_json(&inventory_path, &inventory)?;
        journal.inventory_sha256 = Some(sha256_file(&inventory_path)?);
        let previous = ActiveRelease { schema_version: activation::SHORT_STARTUP_PROTOCOL,
            installation_root: request.installation_root().to_path_buf(), data_root: request.data_root.clone(),
            base_build_id: previous.build_id.unwrap(), active_build_id: None, previous_build_id: None,
            session_id: request.session_id.clone() };
        let candidate = ActiveRelease { active_build_id: Some(request.expected_build_id.clone()), ..previous.clone() };
        let slot = activation::slot_path(request.installation_root(), activation::SHORT_STARTUP_PROTOCOL, &request.expected_build_id)?;
        fs::create_dir_all(&slot).unwrap();
        tree::copy_tree(&request.candidate_root, &slot, false)?;
        activation::write_active_release(request.installation_root(), &candidate)?;
        journal.activation = Some(ActivationReceipt { previous, candidate });
        journal.program_only_validation = Some(ProgramOnlyValidation { scope: PROGRAM_ONLY_SCOPE.into(),
            data_snapshot_unchanged: true, owner_contracts_unchanged: true, authenticated_owner_readback_performed: false,
            legacy_browser_cleanup: None });
        save_journal(path, journal, MaintenancePhase::ActivatedWithoutDataMigration)
    }).unwrap();
    assert!(prior.recovery_point.is_none());

    let next = next_short_request(&fixture, &prior, "post-legacy-next", '2');
    let prior_path = prior.request.journal_path();
    let history = prior_path.parent().unwrap();
    // Older cleanup removed program trees but left the indexes, Data and root material.
    for name in ["new-program", "old-program"] { fs::remove_dir_all(history.join(name)).unwrap(); }
    let history_bytes = || {
        let inventory = tree::inventory(history, false).unwrap();
        (inventory.directories, inventory.files.into_iter().map(|file| {
            let bytes = fs::read(history.join(&file.path)).unwrap();
            (file.path, bytes)
        }).collect::<Vec<_>>())
    };
    let retained = history_bytes();
    let history_locks = ["owner.json", JOURNAL_FILE, INVENTORY_FILE].map(|name|
        fs::OpenOptions::new().read(true).share_mode(0).open(history.join(name)).unwrap());
    let active = activation::read_active_record(next.installation_root(), None).unwrap();
    let preview = inspect_request(&next).unwrap();
    assert_eq!(preview.backup_format, BackupFormat::DataOnlyV2);
    assert!(preview.retention_offer.is_none());
    assert!(!next.journal_path().exists());
    assert_eq!(activation::read_active_record(next.installation_root(), None).unwrap(), active);

    let pending = next.data_root.join(PENDING_FILE);
    fs::write(&pending, b"unresolved pending marker").unwrap();
    assert_eq!(activate_inert(&next).unwrap_err(), "maintenance.pending_invalid");
    assert!(!next.journal_path().exists());
    fs::remove_file(&pending).unwrap();

    let live = next.data_root.join("opaque.bin");
    fs::write(&live, b"new current owner bytes").unwrap();
    let live_lock = fs::OpenOptions::new().read(true).share_mode(0).open(&live).unwrap();
    let mut blocked = next.clone();
    blocked.session_id = "3".repeat(64);
    assert!(activate_inert(&blocked).is_err());
    drop(live_lock);
    let failed = read_journal(&blocked.journal_path()).unwrap();
    assert_eq!(failed.phase, MaintenancePhase::Blocked);
    assert!(failed.recovery_point.is_none());
    assert!(!pending.exists());
    assert_eq!(activation::read_active_record(next.installation_root(), None).unwrap(), active);

    let updated = activate_inert(&next).unwrap();
    assert_eq!(updated.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(prior_backup_retirement(&updated).0, PriorBackupRetirement::NotRequested);
    assert!(updated.recovery_point.is_some());
    assert!(!pending.exists());
    let path = updated.request.journal_path();
    let session = path.parent().unwrap();
    assert_eq!(fs::read(session.join("old-data/opaque.bin")).unwrap(), b"new current owner bytes");
    assert_eq!(fs::read(live).unwrap(), b"new current owner bytes");
    assert_ne!(activation::read_active_record(next.installation_root(), None).unwrap(), active);
    drop(history_locks);
    assert_eq!(history_bytes(), retained);
}

#[test]
fn data_only_rotation_reproves_consent_and_keeps_only_the_approved_previous_pair() {
    let fixture = Fixture::new();
    let first = activate_inert(&short_request(&fixture)).unwrap();
    let second_request = next_short_request(&fixture, &first, "retention-second", '2');
    assert!(inspect_request(&second_request).unwrap().retention_offer.is_none());
    let stale = BackupRetentionApproval { confirmation_sha256: &"0".repeat(64), waive_p17_recovery: false };
    assert_eq!(activate_retention_inert(&second_request, Some(stale), inert_inspection).unwrap_err(), "maintenance.retention_approval_unexpected");
    assert!(!second_request.journal_path().exists());
    let second = activate_inert(&second_request).unwrap();
    assert_eq!(prior_backup_retirement(&second).0, PriorBackupRetirement::NotRequested);
    assert!(first.request.journal_path().parent().unwrap().join("old-data").is_dir());
    let third_request = next_short_request(&fixture, &second, "retention-third", '3');
    let third_offer = inspect_request(&third_request).unwrap().retention_offer.unwrap();
    let inactive = third_offer.inactive_slot.as_ref().unwrap();
    assert_eq!(inactive, &second_request.program_root);
    assert_eq!(activate_inert(&third_request).unwrap_err(), "maintenance.retention_confirmation_required");
    assert_eq!(activate_retention_inert(&third_request, Some(stale), inert_inspection).unwrap_err(), "maintenance.retention_approval_changed");
    assert!(!third_request.journal_path().exists());
    let business = third_request.data_root.join("backups/owner-point");
    fs::create_dir_all(business.parent().unwrap()).unwrap();
    fs::write(&business, b"owned by Data's business module").unwrap();
    let external = fixture.0.join("manual-backup");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("sentinel"), b"not automatic").unwrap();
    let third = activate_retention_inert(&third_request, Some(fixture_approval(&third_offer, false)), inert_inspection).unwrap();
    let (retirement, _, detail) = prior_backup_retirement_status(&third);
    assert_eq!(retirement, PriorBackupRetirement::Retired, "{detail:?}");
    assert!(!inactive.exists());
    assert!(!third_offer.backup_session.join("old-data").exists());
    assert!(third_request.program_root.is_dir());
    let path = third.request.journal_path();
    let session = path.parent().unwrap();
    assert_eq!(serde_json::to_value(&third).unwrap()["recovery_point"]["schema_version"], 2);
    assert!(!session.join("new-program").exists() && !session.join("old-program").exists());
    assert_eq!(fs::read(session.join("old-data/backups/owner-point")).unwrap(), fs::read(&business).unwrap());
    assert_eq!(fs::read(external.join("sentinel")).unwrap(), b"not automatic");
}

#[test]
fn data_only_retirement_preserves_backup_when_parked_material_or_prior_consent_changes() {
    use std::io::Write;

    for (damage, code) in [
        ("missing", "maintenance.retention_parked_slot_changed"),
        ("replaced", "maintenance.retention_parked_slot_changed"),
        ("added", "maintenance.automatic_backup_unknown_or_changed_entry"),
        ("prior-controls", "maintenance.retention_approval_changed"),
    ] {
        let fixture = Fixture::new();
        let first = activate_inert(&short_request(&fixture)).unwrap();
        let second = activate_inert(&next_short_request(&fixture, &first, "parked-second", '2')).unwrap();
        let third_request = next_short_request(&fixture, &second, "parked-third", '3');
        let offer = inspect_request(&third_request).unwrap().retention_offer.unwrap();
        let prior_journal = second.request.journal_path();
        let prior_data = offer.backup_session.join("old-data/opaque.bin");
        let original = fs::read(&prior_data).unwrap();
        let parked = third_request.journal_path().with_file_name("retiring-slot");
        let retained = fixture.0.join("moved-but-not-deleted");
        let third = activate_retention_inert(&third_request, Some(fixture_approval(&offer, false)), |slot, data, transition| {
            assert!(!offer.inactive_slot.as_ref().unwrap().exists());
            assert!(parked.join("yichen.exe").is_file());
            match damage {
                "missing" | "replaced" => {
                    fs::rename(&parked, &retained).unwrap();
                    if damage == "replaced" {
                        fs::create_dir(&parked).unwrap();
                        let name = crate::manifest::RELEASE_MANIFEST;
                        fs::copy(retained.join(name), parked.join(name)).unwrap();
                        fs::write(parked.join("unrelated.bin"), b"unowned replacement").unwrap();
                    }
                }
                "added" => fs::write(parked.join("unrelated.bin"), b"unowned addition").unwrap(),
                "prior-controls" => fs::OpenOptions::new().append(true).open(&prior_journal).unwrap().write_all(b"\n").unwrap(),
                _ => panic!("unknown test case"),
            }
            inert_inspection(slot, data, transition)
        }).unwrap();
        assert_eq!(third.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        let (outcome, _, detail) = prior_backup_retirement_status(&third);
        assert_eq!(outcome, PriorBackupRetirement::RetainedWarning, "{damage}");
        assert_eq!(detail, Some(PriorBackupRetirementDiagnostic {
            phase: PriorBackupRetirementPhase::RecheckApproval, error_code: code.into(), os_error: None,
        }), "{damage}");
        assert_eq!(fs::read(&prior_data).unwrap(), original, "{damage}");
        assert_eq!(fs::read(third_request.data_root.join("opaque.bin")).unwrap(), original);
        if matches!(damage, "missing" | "replaced") { assert!(retained.join("yichen.exe").is_file()); }
        if matches!(damage, "replaced" | "added") { assert!(parked.join("unrelated.bin").is_file()); }
    }
}

#[test]
fn internal_upgrade_rotates_two_full_slots_after_committed_retention_warning() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new();
    let first = activate_inert(&short_request(&fixture)).unwrap();
    let second_request = next_short_request(&fixture, &first, "unreadable-index-second", '2');
    let second = activate_inert(&second_request).unwrap();
    let third_request = next_short_request(&fixture, &second, "unreadable-index-third", '3');
    let prior_path = second.request.journal_path();
    let prior = prior_path.parent().unwrap();
    let index = prior.join(INVENTORY_FILE);
    let index_bytes = fs::read(&index).unwrap();
    let locked = fs::OpenOptions::new().read(true).share_mode(0).open(&index).unwrap();
    let old_data = prior.join("old-data/opaque.bin");
    let old_bytes = fs::read(&old_data).unwrap();
    let offer = inspect_request(&third_request).unwrap().retention_offer.unwrap();
    let new_path = third_request.journal_path();
    let new_session = new_path.parent().unwrap();
    let third = activate_retention_inert(&third_request, Some(fixture_approval(&offer, false)), |slot, data, transition| {
        assert!(data.join(PENDING_FILE).is_file());
        assert!(new_session.join("retiring-slot/yichen.exe").is_file());
        assert_eq!(fs::read(&old_data).unwrap(), old_bytes);
        inert_inspection(slot, data, transition)
    }).unwrap();
    let warning = (PriorBackupRetirement::RetainedWarning, Some("maintenance.retention_prior_cleanup_incomplete".into()));
    assert_eq!(third.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(prior_backup_retirement(&third), warning);
    assert_eq!(prior_backup_retirement_status(&third).2, Some(PriorBackupRetirementDiagnostic {
        phase: PriorBackupRetirementPhase::QualifyPriorBackup,
        error_code: "native_file.Conflict".into(),
        os_error: None,
    }));
    assert!(!third_request.data_root.join(PENDING_FILE).exists());
    assert!(new_session.join("retiring-slot/yichen.exe").is_file());
    assert_eq!(fs::read(&old_data).unwrap(), old_bytes);
    assert_eq!(fs::read(new_session.join("old-data/opaque.bin")).unwrap(), old_bytes);
    assert_eq!(activation::read_active_release(third_request.installation_root()).unwrap().unwrap().active_build_id.as_ref(),
        Some(&third_request.expected_build_id));
    drop(locked);
    assert_eq!(fs::read(&index).unwrap(), index_bytes);

    let fourth_request = next_short_request(&fixture, &third, "warning-successor", '4');
    let fourth_offer = inspect_request(&fourth_request).unwrap().retention_offer.unwrap();
    assert_eq!(fourth_offer.backup_session, new_session);
    assert_eq!(fourth_offer.inactive_slot.as_ref(), Some(&third_request.program_root));
    assert!(fourth_offer.preserves_unresolved_cleanup && !fourth_offer.preserves_local_023_to_024_recovery);
    let isolated = fourth_offer.preserved_program_path().unwrap();
    assert!(isolated.starts_with(new_session.join("old-program/.r")));
    let active = activation::read_active_record(fourth_request.installation_root(), None).unwrap();
    let pending = fourth_request.data_root.join(PENDING_FILE);
    let result_path = new_session.join("retention-result.json");
    let intent_path = new_session.join("retention-intent.json");
    let result = fs::read(&result_path).unwrap();
    let intent = fs::read(&intent_path).unwrap();
    let mut legacy: serde_json::Value = serde_json::from_slice(&result).unwrap();
    let detail = legacy.as_object_mut().unwrap().remove("diagnostic").unwrap();
    fs::write(&result_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(prior_backup_retirement(&third), warning);
    assert!(prior_backup_retirement_status(&third).2.is_none());
    assert!(inspect_request(&fourth_request).unwrap().retention_offer.is_some());
    legacy["diagnostic"] = detail;
    legacy["diagnostic"]["error_code"] = serde_json::json!(r"maintenance.test:C:\private\name");
    fs::write(&result_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(prior_backup_retirement(&third), warning);
    assert!(prior_backup_retirement_status(&third).2.is_none(), "diagnostic paths must not escape");
    fs::write(&result_path, &result).unwrap();
    let assert_blocked = || {
        let code = "maintenance.retention_reconciliation_required";
        assert_eq!(prior_backup_retirement(&third), (PriorBackupRetirement::RetainedWarning, Some(code.into())));
        assert_eq!(activate_retention_inert(&fourth_request, Some(fixture_approval(&fourth_offer, false)), inert_inspection).unwrap_err(), code);
        assert_eq!(activation::read_active_record(fourth_request.installation_root(), None).unwrap(), active);
        assert!(!fourth_request.journal_path().exists() && !pending.exists());
        assert!(third_request.program_root.join("yichen.exe").is_file());
    };
    fs::remove_file(&result_path).unwrap();
    assert_blocked();
    let mut malformed: serde_json::Value = serde_json::from_slice(&result).unwrap();
    malformed["error_code"] = serde_json::json!(null);
    fs::write(&result_path, serde_json::to_vec(&malformed).unwrap()).unwrap();
    assert_blocked();
    fs::write(&result_path, &result).unwrap();
    fs::remove_file(&intent_path).unwrap();
    assert_blocked();
    fs::write(&intent_path, &intent).unwrap();

    let mut republished = result.clone();
    republished.push(b'\n');
    fs::write(&result_path, &republished).unwrap();
    assert_eq!(prior_backup_retirement(&third), warning);
    assert_eq!(activate_retention_inert(&fourth_request, Some(fixture_approval(&fourth_offer, false)), inert_inspection).unwrap_err(),
        "maintenance.retention_approval_changed");
    fs::write(&result_path, &result).unwrap();
    assert_eq!(activate_inert(&fourth_request).unwrap_err(), "maintenance.retention_confirmation_required");
    assert_eq!(activate_retention_inert(&fourth_request, Some(fixture_approval(&offer, false)), inert_inspection).unwrap_err(),
        "maintenance.retention_approval_changed");
    assert!(!fourth_request.journal_path().exists());

    let contents = |path: &Path| {
        let inventory = tree::inventory(path, false).unwrap();
        (inventory.directories, inventory.files.into_iter().map(|file| {
            let bytes = fs::read(path.join(&file.path)).unwrap();
            (file.path, bytes)
        }).collect::<Vec<_>>())
    };
    let older_history = [contents(prior), contents(new_session)];
    let live_data = fourth_request.data_root.join("opaque.bin");
    fs::write(&live_data, b"current protected data").unwrap();
    let fourth_path = fourth_request.journal_path();
    let fourth_session = fourth_path.parent().unwrap();
    let fourth = activate_retention_inert(&fourth_request, Some(fixture_approval(&fourth_offer, false)), |slot, data, transition| {
        assert!(pending.is_file());
        assert_eq!(fs::read(fourth_session.join("old-data/opaque.bin")).unwrap(), b"current protected data");
        assert_eq!(fs::read(isolated.join("yichen.exe")).unwrap(), b"unreadable-index-second");
        assert!(!fourth_session.join("retiring-slot").exists());
        assert!(!third_request.program_root.exists());
        inert_inspection(slot, data, transition)
    }).unwrap();
    assert_eq!(fourth.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(prior_backup_retirement(&fourth), (PriorBackupRetirement::RetainedProtected, None));
    assert!(prior_backup_retirement_status(&fourth).2.is_none(), "retaining a predecessor is not a new OS failure");
    assert_eq!(retention::read_previous(fourth_session, &fourth).unwrap().build_id, Some(third_request.expected_build_id.clone()));
    assert!(!pending.exists());

    let fifth_request = next_short_request(&fixture, &fourth, "warning-next-successor", '5');
    let fifth_offer = inspect_request(&fifth_request).unwrap().retention_offer.unwrap();
    assert_eq!(fifth_offer.backup_session, fourth_session);
    assert_eq!(fifth_offer.inactive_slot.as_ref(), Some(&fourth_request.program_root));
    assert!(!fifth_offer.preserves_unresolved_cleanup && fifth_offer.preserved_program_path().is_none());
    assert_eq!(activate_inert(&fifth_request).unwrap_err(), "maintenance.retention_confirmation_required");
    assert_eq!(activate_retention_inert(&fifth_request, Some(fixture_approval(&fourth_offer, false)), inert_inspection)
        .unwrap_err(), "maintenance.retention_approval_changed");
    fs::write(&result_path, &republished).unwrap();
    assert_eq!(inspect_request(&fifth_request).unwrap_err(), "maintenance.retention_reconciliation_required");
    assert!(!fifth_request.journal_path().exists());
    fs::write(&result_path, &result).unwrap();
    let sealed_history = [contents(prior), contents(new_session)];
    assert_eq!(sealed_history[0], older_history[0]);
    for entry in &older_history[1].1 { assert!(sealed_history[1].1.contains(entry)); }
    assert!(fourth_session.join("old-data/opaque.bin").exists());
    let fifth = activate_retention_inert(&fifth_request, Some(fixture_approval(&fifth_offer, false)), inert_inspection).unwrap();
    assert_eq!(fifth.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(prior_backup_retirement(&fifth), (PriorBackupRetirement::Retired, None));
    assert!(!pending.exists());
    assert_eq!(activation::read_active_release(fifth_request.installation_root()).unwrap().unwrap(), fifth.activation.unwrap().candidate);
    assert_eq!(fs::read_dir(fifth_request.installation_root().join(".r")).unwrap().count(), 2);
    assert_eq!([contents(prior), contents(new_session)], sealed_history);
    assert!(!fourth_session.join("old-data").exists());
    assert!(!fourth_request.program_root.exists());
    assert_eq!(fs::read(isolated.join("yichen.exe")).unwrap(), b"unreadable-index-second");
    assert_eq!(prior_backup_retirement(&third), warning);
    assert_eq!(prior_backup_retirement(&fourth), (PriorBackupRetirement::RetainedProtected, None));
    assert_eq!(fs::read(live_data).unwrap(), b"current protected data");
}

#[test]
fn data_only_rotation_requires_live_slot_ownership_when_both_slots_are_occupied() {
    let fixture = Fixture::new();
    let first = activate_inert(&short_request(&fixture)).unwrap();
    let second_request = next_short_request(&fixture, &first, "no-slot-proof-second", '2');
    let second = activate_inert(&second_request).unwrap();
    let third_request = next_short_request(&fixture, &second, "no-slot-proof-third", '3');
    let prior_path = second.request.journal_path();
    fs::remove_file(prior_path.with_file_name("owned-previous-program.json")).unwrap();
    assert_eq!(inspect_request(&third_request).unwrap_err(), "maintenance.release_retention_action_required");
    assert_eq!(activate_inert(&third_request).unwrap_err(), "maintenance.release_retention_action_required");
    assert!(!third_request.journal_path().exists());
    assert!(!third_request.data_root.join(PENDING_FILE).exists());
    assert!(second_request.program_root.join("yichen.exe").is_file());
    assert!(third_request.program_root.join("yichen.exe").is_file());
    assert!(prior_path.parent().unwrap().join("old-data/opaque.bin").is_file());
}

#[test]
fn data_only_archive_materializes_the_final_slot_from_held_archive_not_preview_tree() {
    assert_data_only_archive_application(false, false);
}

#[test]
fn data_only_framework_archive_moves_models_and_preserves_absence_before_activation() {
    assert_data_only_archive_application(true, false);
}

#[test]
fn data_only_framework_archive_rollback_moves_the_original_model_back() {
    assert_data_only_archive_application(true, true);
}

fn assert_data_only_archive_application(detach_models: bool, fail_precommit: bool) {
    use std::io::Write;
    let fixture = Fixture::new();
    let source = fixture.0.join("program");
    let candidate = fixture.0.join("candidate");
    let release_path = candidate.join(crate::manifest::RELEASE_MANIFEST);
    let stock = b"inert stock model";
    let custom = b"larger user-customized model, untouched by version upgrade";
    let mut base = fixture.short_package("program", b"inert baseline", Vec::new());
    let models = if detach_models {
        let paths = serde_json::from_str::<serde_json::Value>(include_str!("../../../../architecture/windows_builtin_model_assets.json")).unwrap();
        let mut paths = paths["files"].as_array().unwrap().iter().map(|row| row["path"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        paths.sort();
        for path in &paths[..2] {
            let file = source.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, stock).unwrap();
        }
        base = PortableRelease::seal_with_startup_protocol(&source, "2026-11-07T00:00:00Z".into(), None,
            Vec::new(), activation::SHORT_STARTUP_PROTOCOL).unwrap();
        fs::write(source.join(&paths[0]), custom).unwrap();
        fs::remove_file(source.join(&paths[1])).unwrap();
        paths
    } else { Vec::new() };
    let base_build = base.build_id.unwrap();
    fixture.short_package("candidate", b"inert next", vec![base_build.clone()]);
    if detach_models {
        let mut rows = Vec::new();
        for path in &models {
            let file = candidate.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, stock).unwrap();
            rows.push(serde_json::json!({"path":path, "size_bytes":stock.len(), "sha256":sha256_file(&file).unwrap()}));
        }
        tree::write_json(&candidate.join(crate::builtin_models::CATALOG), &serde_json::json!({
            "schema_version":1, "kind":"yichen_builtin_model_assets", "files":rows,
        })).unwrap();
    }
    let lock = crate::managed::deps::LOCK_FILE;
    fs::write(candidate.join(lock), b"fixture-only sealed dependency descriptor").unwrap();
    let release = PortableRelease::seal_with_startup_protocol(&candidate, "2026-11-08T01:00:00Z".into(), None,
        vec![base_build.clone()], activation::SHORT_STARTUP_PROTOCOL).unwrap();
    let mut request = short_request_for_build(&fixture, release.build_id.as_ref().unwrap().clone());
    let archive_path = fixture.0.join("candidate.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive_path).unwrap());
    for name in release.program_files.iter().map(|row| row.path.as_str()).chain([crate::manifest::RELEASE_MANIFEST]) {
        assert!(!detach_models || !crate::builtin_models::stock_path(name));
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(&fs::read(candidate.join(name)).unwrap()).unwrap();
    }
    writer.finish().unwrap();
    let manifest_sha = sha256_file(&release_path).unwrap();
    let lock_sha = sha256_file(&candidate.join(lock)).unwrap();
    let mut archive = VerifiedProgramArchive::open(&archive_path, fs::metadata(&archive_path).unwrap().len(), 32 * 1024 * 1024,
        &sha256_file(&archive_path).unwrap(), &manifest_sha, &lock_sha).unwrap();
    request.candidate_root = fixture.0.join("metadata-only");
    fs::create_dir(&request.candidate_root).unwrap();
    fs::copy(&release_path, request.candidate_root.join(crate::manifest::RELEASE_MANIFEST)).unwrap();
    let models_at = |path: &str| source.join(crate::builtin_models::ROOT).join(crate::builtin_models::stable_relative(path).unwrap());
    let identity_at = |path: &Path| {
        let parent = yichen_file_native::NativeDirectory::open_trusted(path.parent().unwrap()).unwrap();
        parent.metadata(path.file_name().unwrap()).unwrap().identity
    };
    let old_identity = detach_models.then(|| identity_at(&source.join(&models[0])));
    let journal = apply_update_with_approval(&request, None, Duration::ZERO, UpdateEntry::Generic, |path, journal, timeout, format| {
        apply_cold_with_precommit_approval(path, journal, timeout, Some(format), None, None, Some(&mut archive),
            PortableRelease::classify_program_only_transition, |slot, data, transition| {
                assert_eq!(slot, activation::slot_path(request.installation_root(), activation::SHORT_STARTUP_PROTOCOL, &request.expected_build_id)?);
                assert!(slot.join(lock).is_file() && data.join(PENDING_FILE).is_file());
                if detach_models {
                    assert!(!slot.join(&models[0]).exists());
                    assert!(!slot.join(&models[1]).exists());
                }
                inert_inspection(slot, data, transition)
            }, |_| Ok(()), |_| {
                if let Some(identity) = old_identity {
                    assert!(!source.join(&models[0]).exists());
                    assert_eq!(identity_at(&models_at(&models[0])), identity);
                }
                if fail_precommit { Err("fixture.fail_after_model_move".into()) } else { Ok(()) }
            }, remove_pending_update, |_| Ok(()))
    }).unwrap();
    assert_eq!(journal.phase, if fail_precommit { MaintenancePhase::RolledBack } else { MaintenancePhase::ActivatedWithoutDataMigration });
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
    assert_eq!(fs::read(source.join("resource-data/opaque.bin")).unwrap(), b"original external library");
    if detach_models {
        let old = source.join(&models[0]);
        let stable = models_at(&models[0]);
        let active = activation::read_active_release(&source).unwrap().unwrap();
        assert!(!source.join(&models[1]).exists() && !models_at(&models[1]).exists());
        if fail_precommit {
            assert_eq!(journal.error_code.as_deref(), Some("fixture.fail_after_model_move"));
            assert!(active.active_build_id.is_none() && !stable.exists());
            assert_eq!(fs::read(&old).unwrap(), custom);
            assert_eq!(Some(identity_at(&old)), old_identity);
        } else {
            assert_eq!(active.active_build_id.as_deref(), Some(request.expected_build_id.as_str()));
            let slot = activation::resource_path(&source, Some(&active)).unwrap();
            assert!(!old.exists() && !slot.join(&models[0]).exists());
            assert_eq!(fs::read(&stable).unwrap(), custom);
            assert_eq!(Some(identity_at(&stable)), old_identity);
        }
    }
    assert!(!request.candidate_root.join("yichen.exe").exists());
    let path = request.journal_path();
    let session = path.parent().unwrap();
    assert!(!session.join("new-program").exists());
    let record: serde_json::Value = serde_json::from_slice(&fs::read(session.join(INVENTORY_FILE)).unwrap()).unwrap();
    assert_eq!(record["schema_version"], 2);
    assert_eq!(record["data_scope"], "identity_webview_local_exceptions_v3");
    assert_eq!(read_verified_inventory(session, &journal).unwrap().data_scope, BackupDataScope::IdentityWebviewLocalExceptionsV3);
}

#[test]
fn data_only_precommit_partial_candidate_is_quarantined_only_when_stamped() {
    for keep_stamp in [true, false] {
        let fixture = Fixture::new();
        let first = activate_inert(&short_request(&fixture)).unwrap();
        let second_request = next_short_request(&fixture, &first, "partial-second", '2');
        let second = activate_inert(&second_request).unwrap();
        let third = next_short_request(&fixture, &second, "partial-third", '3');
        let offer = inspect_request(&third).unwrap().retention_offer.unwrap();
        let old = activation::read_active_record(third.installation_root(), None).unwrap();
        let journal = third.journal_path(); let session = journal.parent().unwrap();
        let result = activate_retention_inert(&third, Some(fixture_approval(&offer, false)), |slot, _, _| {
            fs::remove_file(slot.join(crate::manifest::RELEASE_MANIFEST)).unwrap();
            if !keep_stamp { fs::remove_file(session.join("retention-candidate.json")).unwrap(); }
            Err("fixture.partial_candidate".into())
        });
        assert_eq!(activation::read_active_record(third.installation_root(), None).unwrap(), old);
        assert!(offer.backup_session.join("old-data").is_dir());
        if keep_stamp {
            assert_eq!(result.unwrap().phase, MaintenancePhase::RolledBack);
            assert!(!third.data_root.join(PENDING_FILE).exists());
            assert!(session.join("retention-failed-candidate/yichen.exe").is_file());
            assert!(offer.inactive_slot.as_ref().unwrap().is_dir());
        } else {
            assert!(result.unwrap_err().contains("rollback_incomplete=maintenance.retention_reconciliation_required"));
            assert!(third.data_root.join(PENDING_FILE).is_file());
            assert!(session.join("retiring-slot/yichen.exe").is_file());
            assert!(!session.join("retention-failed-candidate").exists());
        }
    }
}

#[test]
fn data_only_p17_retirement_needs_separate_waiver_and_refuses_used_recovery() {
    let fixture = Fixture::new();
    let (prior, _) = p17_recovery_fixture(&fixture, true, false);
    let next = next_short_request(&fixture, &prior, "post-p17-next", '2');
    let offer = inspect_request(&next).unwrap().retention_offer.unwrap();
    assert!(offer.removes_p17_recovery);
    assert_eq!(activate_retention_inert(&next, Some(fixture_approval(&offer, false)), inert_inspection).unwrap_err(),
        "maintenance.retention_p17_waiver_required");
    assert!(!next.journal_path().exists());
    assert!(offer.backup_session.join("old-data").is_dir());
    let recovery = offer.backup_session.join("p17-recovery");
    let previous_scene = recovery.join("fixture-used-recovery");
    fs::write(&previous_scene, b"never retire a used recovery").unwrap();
    assert_eq!(inspect_request(&next).unwrap_err(), "maintenance.retention_prior_recovery_material_requires_preservation");
    fs::remove_file(&previous_scene).unwrap();
    let offer = inspect_request(&next).unwrap().retention_offer.unwrap();
    let updated = activate_retention_inert(&next, Some(fixture_approval(&offer, true)), inert_inspection).unwrap();
    let (retirement, _, detail) = prior_backup_retirement_status(&updated);
    assert_eq!(retirement, PriorBackupRetirement::Retired, "{detail:?}");
    assert!(!offer.backup_session.join("old-data").exists());
    assert!(!offer.inactive_slot.unwrap().exists());
    let intent: serde_json::Value = serde_json::from_slice(&fs::read(next.journal_path().with_file_name("retention-intent.json")).unwrap()).unwrap();
    assert_eq!(intent["human_explicit_waiver"], true);
    assert!(!updated.program_only_validation.unwrap().authenticated_owner_readback_performed);
}

#[test]
fn short_slot_preflight_blocks_unowned_controls_and_protocol_downgrade() {
    let fixture = Fixture::new();
    let mut request = short_request(&fixture);
    let installation = request.installation_root().to_path_buf();
    let unexpected = installation.join(".r");
    fs::create_dir(&unexpected).unwrap();
    assert_eq!(activation::resolve_startup(&installation.join("yichen.exe"), None).unwrap_err(),
        "maintenance.activation_descriptor_required");
    assert_eq!(inspect_request(&request).unwrap_err(), "maintenance.unowned_activation_material_requires_preservation");
    fs::remove_dir(&unexpected).unwrap();
    let old = PortableRelease::read(&installation).unwrap().build_id.unwrap();
    let downgraded = fixture.package("downgrade", b"inert v1", vec![old]);
    request.candidate_root = fixture.0.join("downgrade");
    request.expected_build_id = downgraded.build_id.unwrap();
    assert_eq!(inspect_request(&request).unwrap_err(), "maintenance.startup_protocol_transition_not_approved");
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert!(!installation.join(activation::ACTIVE_RELEASE_FILE).exists());

    let impostor = fixture.package("impostor", b"not archived a09", Vec::new());
    let not_admitted = fixture.short_package("v2-on-impostor", b"not a migration", vec![impostor.build_id.clone().unwrap()]);
    assert_eq!(not_admitted.classify_program_only_transition(&impostor),
        Err("maintenance.startup_protocol_transition_not_approved".into()));
}

#[test]
#[ignore = "requires the original local a07/a08/a09 sealed metadata and the reviewed target catalog pin"]
fn short_archived_a09_flat_and_managed_preview_uses_exact_original_metadata_only() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let manifest = crate::manifest::RELEASE_MANIFEST;
    let old_base = workspace.join("build/yichen-internal-0.1.0-20261101-a07").join(manifest);
    let old_previous = workspace.join("build/yichen-internal-0.1.1-20261103-a08").join(manifest);
    let old_current = workspace.join("build/yichen-internal-0.1.1-20261103-a09").join(manifest);
    let a09 = crate::manifest::short_reviewed::SOURCE_BUILD;
    let a08 = crate::manifest::a08_reviewed_20261104::SOURCE_BUILD;
    for managed in [false, true] {
        let fixture = Fixture::new();
        let root = fixture.0.join("old-install");
        fs::create_dir(&root).unwrap();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        let program = if managed {
            fs::copy(&old_base, root.join(manifest)).unwrap();
            let older = root.join("releases").join(a08);
            let current = root.join("releases").join(a09);
            fs::create_dir_all(&older).unwrap();
            fs::create_dir_all(&current).unwrap();
            fs::copy(&old_previous, older.join(manifest)).unwrap();
            fs::copy(&old_current, current.join(manifest)).unwrap();
            activation::write_active_release(&root, &ActiveRelease {
                schema_version: 1, installation_root: root.clone(), data_root: data.clone(),
                base_build_id: crate::manifest::A07_BUILD_ID.into(), active_build_id: Some(a09.into()),
                previous_build_id: Some(a08.into()), session_id: "a".repeat(64),
            }).unwrap();
            current
        } else {
            fs::copy(&old_current, root.join(manifest)).unwrap();
            root.clone()
        };
        let release = fixture.short_package("candidate", b"only synthetic target metadata", vec![a09.into()]);
        let request = MaintenanceRequest {
            program_root: program.clone(), installation_root: Some(root.clone()), data_root: data.clone(),
            backup_root: root.join(".yu"), candidate_root: fixture.0.join("candidate"), session_id: "d".repeat(64),
            expected_build_id: release.build_id.unwrap(),
        }.normalize().unwrap();
        let preview = inspect_request(&request).unwrap();
        assert_eq!(preview.current_release.build_id.as_deref(), Some(a09));
        assert_eq!(preview.candidate_release.classify_program_only_transition(&preview.current_release).unwrap(),
            ProgramOnlyTransition::ReviewedA09ShortSlots);
        assert!(preview.pending.is_none());
        assert!(!root.join(".r").exists());
        assert!(!root.join(".yu").exists());

        let mut changed = fs::read(program.join(manifest)).unwrap();
        changed.push(b'\n');
        fs::write(program.join(manifest), changed).unwrap();
        assert!(inspect_request(&request).is_err(), "same build id with different raw source manifest must be refused");
        assert!(!root.join(".r").exists());
        assert!(!data.join(PENDING_FILE).exists());
    }
}

#[test]
fn short_precommit_rollback_and_terminal_cleanup_require_the_owned_pending() {
    for fail_at in ["precommit", "foreign", "cleanup"] {
        let fixture = Fixture::new();
        let request = short_request(&fixture);
        let installation = request.installation_root();
        let executable = installation.join("yichen.exe");
        let result = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
            apply_cold_with_precommit(path, journal, timeout, PortableRelease::classify_program_only_transition, inert_inspection, |_| Ok(()), |request| {
                assert_eq!(activation::resolve_startup(&executable, None).unwrap_err(),
                    "maintenance.pending_startup_blocked_use_independent_helper");
                if fail_at == "foreign" {
                    let mut foreign: PendingUpdate = serde_json::from_slice(
                        &fs::read(request.data_root.join(PENDING_FILE)).unwrap()).unwrap();
                    foreign.session_id = "f".repeat(64);
                    tree::durable_write_json(&request.data_root.join(PENDING_FILE), &foreign).unwrap();
                }
                if fail_at != "cleanup" { return Err("maintenance.synthetic_short_failure".into()); }
                Ok(())
            }, |_| Err("maintenance.synthetic_cleanup_failure".into()), |_| panic!("fixture never launches"))
        });
        let path = request.journal_path();
        let slot = activation::slot_path(installation, 2, &request.expected_build_id).unwrap();
        assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
        match fail_at {
            "precommit" => {
                assert_eq!(result.unwrap().phase, MaintenancePhase::RolledBack);
                assert!(!slot.exists());
                assert!(path.parent().unwrap().join("retention-failed-candidate/yichen.exe").is_file());
                assert!(!request.data_root.join(PENDING_FILE).exists());
                assert!(activation::read_active_release(installation).unwrap().unwrap().active_build_id.is_none());
                assert_eq!(activation::resolve_startup(&executable, None).unwrap().resource_root, installation);
            }
            "foreign" => {
                assert!(slot.exists());
                assert!(result.unwrap_err().contains("rollback_incomplete=maintenance.pending_scope_mismatch"));
                assert!(request.data_root.join(PENDING_FILE).exists());
                assert_eq!(activation::read_active_release(installation).unwrap().unwrap().active_build_id.as_ref(),
                    Some(&request.expected_build_id));
            }
            "cleanup" => {
                assert!(slot.exists());
                assert!(result.unwrap_err().contains("maintenance.committed_pending_cleanup_failed"));
                assert_eq!(rollback_update(&path, Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
                let completed = complete_program_only_update(&path, Duration::ZERO).unwrap();
                assert_eq!(completed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
                assert!(!request.data_root.join(PENDING_FILE).exists());
                assert_eq!(activation::resolve_startup(&executable, None).unwrap().resource_root, slot);
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn short_handoff_protects_original_root_bytes_acl_and_selector_on_partial_failure() {
    for scenario in ["launcher", "after_selector", "unknown_file", "without_dependency_bats",
        "without_dependency_bats_partial", "without_dependency_bats_unknown"] {
        let fixture = Fixture::new();
        let base = fixture.package("old", b"inert legacy launcher", Vec::new());
        let scripts: &[&str] = if scenario.starts_with("without_dependency_bats") { &activation::REQUIRED_ROOT_SCRIPTS }
            else { &activation::ROOT_SCRIPTS };
        let candidate = fixture.short_package_with_scripts("next", b"inert protocol 2 launcher",
            vec![base.build_id.clone().unwrap()], "0.1.0", scripts);
        let root = fixture.0.join("install");
        crate::install_fresh(&crate::FreshInstallRequest { source_root: fixture.0.join("old"), target_root: root.clone() }).unwrap();
        let root = tree::canonical_root(&root).unwrap();
        let slot = activation::slot_path(&root, 2, candidate.build_id.as_ref().unwrap()).unwrap();
        fs::create_dir(slot.parent().unwrap()).unwrap();
        crate::install_fresh(&crate::FreshInstallRequest { source_root: fixture.0.join("next"), target_root: slot.clone() }).unwrap();
        let session = fixture.0.join("retained");
        fs::create_dir(&session).unwrap();
        let pointer = root.join(activation::ACTIVE_RELEASE_FILE);
        let original = b"original pointer bytes retained without reserialization\n";
        fs::write(&pointer, original).unwrap();
        let proof = handoff::stage(&root, &slot, &session, &base, &candidate, Some(original)).unwrap();
        assert_eq!(fs::read(session.join("old-root/yichen.exe")).unwrap(), b"inert legacy launcher");
        assert_eq!(fs::read(session.join("old-root/active-release.json")).unwrap(), original);
        let partial = matches!(scenario, "launcher" | "without_dependency_bats_partial");
        if partial { handoff::FAIL_AFTER_LAUNCHER.with(|flag| flag.set(true)); }
        let publication = handoff::publish(&root, &slot, &base, &candidate, &proof);
        if partial {
            assert_eq!(publication, Err("maintenance.synthetic_root_handoff_failure".into()));
        } else {
            publication.unwrap();
            candidate.verify_program(&slot).unwrap();
            assert!(activation::ROOT_SCRIPTS.iter().all(|name| root.join(name).exists() == scripts.contains(name)));
            tree::durable_write_bytes(&pointer, b"candidate pointer").unwrap();
        }
        if matches!(scenario, "unknown_file" | "without_dependency_bats_unknown") {
            let name = if scenario == "unknown_file" { "update.bat" } else { "update-deps.bat" };
            fs::write(root.join(name), b"user file not from the seal").unwrap();
            assert!(handoff::restore(&root, &slot, &session, &base, &candidate, &proof, || {
                panic!("unknown root entry must block before restoring the pointer")
            }).is_err());
            assert_eq!(fs::read(root.join(name)).unwrap(), b"user file not from the seal");
            assert_eq!(fs::read(pointer).unwrap(), b"candidate pointer");
            continue;
        }
        handoff::restore(&root, &slot, &session, &base, &candidate, &proof, || {
            assert_eq!(fs::read(root.join("yichen.exe")).unwrap(), b"inert protocol 2 launcher");
            tree::durable_write_bytes(&pointer, original)
        }).unwrap();
        assert_eq!(fs::read(pointer).unwrap(), original);
        assert_eq!(fs::read(root.join("yichen.exe")).unwrap(), b"inert legacy launcher");
        assert!(activation::ROOT_SCRIPTS.iter().all(|name| !root.join(name).exists()));
        assert!(slot.exists());
    }
}

#[test]
fn program_only_receipts_keep_their_wire_shape_and_cannot_claim_unchanged_owners_for_deferred_initialization() {
    let fixture = Fixture::new();
    let (_, mut journal) = fixture.request();
    journal.program_only_validation = Some(ProgramOnlyValidation { scope: PROGRAM_ONLY_SCOPE.into(),
        data_snapshot_unchanged: true, owner_contracts_unchanged: true, authenticated_owner_readback_performed: false,
        legacy_browser_cleanup: None });
    assert_eq!(serde_json::to_value(journal.program_only_validation.as_ref().unwrap()).unwrap().as_object().unwrap().len(), 4);
    validate_program_only_receipt(&journal, ProgramOnlyTransition::SameContract).unwrap();
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err());
    journal.program_only_validation.as_mut().unwrap().scope = DEFERRED_EMPTY_MEME_PROGRAM_SCOPE.into();
    journal.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = false;
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err(), "generic supported is not the narrow proof");
    journal.read_only_inspection = Some(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[],
        "deferred_empty_meme_initialization":{"schema_version":1,"scope":crate::manifest::DEFERRED_EMPTY_MEME_SCOPE,
            "source_build_id":crate::manifest::A07_BUILD_ID,"source_schema_version":0,"target_schema_version":1,
            "identity_catalog":{"path":"identities/catalog.json","size_bytes":32,"sha256":"a".repeat(64)},
            "libraries":[],"supported":true,"block_reasons":[]}}));
    // Shape/scope validation only. The real cold and cleanup paths separately verify actual backup SQLite and identities.
    validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).unwrap();
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::SameContract).is_err());
    journal.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = true;
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err());
}

#[test]
fn reviewed_a08_receipt_requires_readonly_inspection_and_unchanged_data_without_claiming_equal_catalogs() {
    let fixture = Fixture::new(); let (_, mut journal) = fixture.request();
    journal.program_only_validation = Some(ProgramOnlyValidation { scope: REVIEWED_A08_PROGRAM_SCOPE.into(),
        data_snapshot_unchanged: true, owner_contracts_unchanged: false, authenticated_owner_readback_performed: false,
        legacy_browser_cleanup: None });
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedA08CatalogDeclaration).is_err());
    journal.read_only_inspection = Some(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[]}));
    validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedA08CatalogDeclaration).unwrap();
    assert!(deferred_memes::inspect_evidence(journal.read_only_inspection.as_ref().unwrap(), ProgramOnlyTransition::ReviewedA08CatalogDeclaration).unwrap().is_none());
    for field in ["data", "owner", "readback", "scope", "inspection", "block"] {
        let mut changed = journal.clone();
        match field {
            "data" => changed.program_only_validation.as_mut().unwrap().data_snapshot_unchanged = false,
            "owner" => changed.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = true,
            "readback" => changed.program_only_validation.as_mut().unwrap().authenticated_owner_readback_performed = true,
            "scope" => changed.program_only_validation.as_mut().unwrap().scope = PROGRAM_ONLY_SCOPE.into(),
            "inspection" => changed.read_only_inspection.as_mut().unwrap()["read_only"] = serde_json::json!(false),
            "block" => changed.read_only_inspection.as_mut().unwrap()["block_reasons"] = serde_json::json!(["unproved owner"]),
            _ => unreachable!(),
        }
        assert!(validate_program_only_receipt(&changed, ProgramOnlyTransition::ReviewedA08CatalogDeclaration).is_err(), "{field}");
    }
}

#[test]
fn reviewed_managed_receipt_requires_its_own_scope_and_unchanged_data_without_equal_catalog_claim() {
    let fixture = Fixture::new(); let (_, mut journal) = fixture.request();
    journal.program_only_validation = Some(ProgramOnlyValidation { scope: REVIEWED_MANAGED_PROGRAM_SCOPE.into(),
        data_snapshot_unchanged: true, owner_contracts_unchanged: false, authenticated_owner_readback_performed: false,
        legacy_browser_cleanup: None });
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedManagedStateDeclaration).is_err());
    journal.read_only_inspection = Some(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[]}));
    validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedManagedStateDeclaration).unwrap();
    for field in ["data", "equal", "readback", "scope", "readonly", "blocked"] {
        let mut changed = journal.clone();
        match field {
            "data" => changed.program_only_validation.as_mut().unwrap().data_snapshot_unchanged = false,
            "equal" => changed.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = true,
            "readback" => changed.program_only_validation.as_mut().unwrap().authenticated_owner_readback_performed = true,
            "scope" => changed.program_only_validation.as_mut().unwrap().scope = REVIEWED_A08_PROGRAM_SCOPE.into(),
            "readonly" => changed.read_only_inspection.as_mut().unwrap()["read_only"] = false.into(),
            "blocked" => changed.read_only_inspection.as_mut().unwrap()["block_reasons"] = serde_json::json!(["unverified store"]),
            _ => unreachable!(),
        }
        assert!(validate_program_only_receipt(&changed, ProgramOnlyTransition::ReviewedManagedStateDeclaration).is_err(), "{field}");
    }
}

#[test]
fn reviewed_managed_sibling_state_is_not_read_backed_up_or_modified_by_program_activation() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let context = crate::managed::ManagedContext::open(request.installation_root()).unwrap();
    context.initialize().unwrap();
    for (folder, name, bytes) in [
        ("deps", "cpu.json", br#"{"schema_version":1,"active":null,"pending":null}"#.as_slice()),
        ("deps", "shared-gpu.next.json", b"retained pending pointer, not auto-promoted".as_slice()),
        ("deps/env/g-fixture", "pyvenv.cfg", b"retained virtual environment".as_slice()),
        ("deps/env/g-fixture/Scripts", "python.exe", b"never invoked during activation".as_slice()),
        ("deps/py/p-fixture", "python.exe", b"retained dependency-managed base interpreter".as_slice()),
        ("cache/fixture", "wheel.fixture.part", b"retained incomplete download".as_slice()),
        ("update/u-fixture", "prepared.json", b"retained prepared update responsibility".as_slice()),
    ] {
        fs::write(context.directory(folder).unwrap().join(name), bytes).unwrap();
    }
    fs::write(context.state_root.join("auth-refresh.json"), br#"{"schema_version":1,"started_at_ms":1}"#).unwrap();
    let before = hash_snapshot(&context.state_root, false).unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(context.state_root.join("owner.json")).unwrap();
    let held_environment = fs::OpenOptions::new().read(true).share_mode(0)
        .open(context.state_root.join("deps/env/g-fixture/pyvenv.cfg")).unwrap();
    apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO,
        inert_inspection, |_| Ok(()), |_| Ok(())).unwrap();
    drop((held_environment, held));
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(hash_snapshot(&context.state_root, false).unwrap().iter().map(|row| (&row.path, &row.sha256)).collect::<Vec<_>>(),
        before.iter().map(|row| (&row.path, &row.sha256)).collect::<Vec<_>>());
    assert!(context.state_root.starts_with(&fixture.0));
    assert!(!context.state_root.starts_with(&request.data_root));
    for snapshot in ["old-data", "old-program", "new-program"] {
        assert!(!request.journal_path().parent().unwrap().join(snapshot).join(context.state_root.file_name().unwrap()).exists());
    }
}

#[test]
fn resource_data_injected_candidate_and_fresh_target_are_rejected_without_writes() {
    let fixture = Fixture::new(); let release = fixture.package("candidate", b"inert payload", Vec::new());
    let source = fixture.0.join("candidate");
    for (name, file) in [("resource-data", false), ("ReSoUrCe-DaTa", true)] {
        let resource = source.join(name);
        if file { fs::write(&resource, b"ordinary user file").unwrap(); }
        else { fs::create_dir(&resource).unwrap(); }
        let target = fixture.0.join("fresh-target");
        assert_eq!(crate::install_fresh(&crate::FreshInstallRequest { source_root: source.clone(), target_root: target.clone() })
            .expect_err("fresh rejects protected payload before copying"), "maintenance.package_contains_user_resources");
        assert!(!target.exists());
        release.verify_installed_program(&source).expect("installed user resources are distinct from a pure candidate");
        if file { fs::remove_file(resource).unwrap(); } else { fs::remove_dir(resource).unwrap(); }
    }
    let resources = fixture.0.join(tree::RESOURCE_DATA_DIRECTORY);
    fs::create_dir(&resources).unwrap();
    fs::write(resources.join("ordinary.pdf"), b"keep exported content").unwrap();
    let target = resources.join("new-installation");
    assert_eq!(crate::install_fresh(&crate::FreshInstallRequest { source_root: source, target_root: target.clone() })
        .expect_err("fresh cannot install within a user-resource root"), "installer.data_target_not_allowed");
    assert!(!target.exists());
    assert_eq!(fs::read(resources.join("ordinary.pdf")).unwrap(), b"keep exported content");
}

#[test]
fn resource_data_update_payload_is_rejected_before_backup_or_activation() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    fs::create_dir(request.candidate_root.join("RESOURCE-DATA")).expect("injected empty resource root");
    assert_eq!(inspect_request(&request).expect_err("preview refuses ignored user-resource injection"),
        "maintenance.package_contains_user_resources");
    assert_eq!(apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO,
        |_, _, _| panic!("owner inspection must not start"), |_| panic!("dependencies must not start"),
        |_| panic!("application must not start")).expect_err("cold recheck also refuses post-preview injection"),
        "maintenance.package_contains_user_resources");
    assert_eq!(journal.phase, MaintenancePhase::Prepared);
    assert!(!request.installation_root().join("releases").exists());
    assert!(!request.journal_path().parent().unwrap().join("old-program").exists());
    assert!(!request.journal_path().parent().unwrap().join("new-program").exists());
    assert!(activation::read_active_release(request.installation_root()).unwrap().is_none());
}

#[test]
fn resource_data_is_not_snapshotted_or_touched_by_program_only_update() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let resources = request.installation_root().join(tree::RESOURCE_DATA_DIRECTORY);
    fs::create_dir_all(resources.join("empty")).expect("user resource directory");
    let export = resources.join("ordinary.xlsx");
    fs::write(&export, b"user workbook bytes, not a database").expect("ordinary resource file");
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&export)
        .expect("resource bytes must not even be read by program backup");
    apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO,
        inert_inspection, |_| Ok(()), |_| Ok(())).expect("real synthetic activation with locked user resource");
    drop(held);
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(fs::read(export).expect("resource unchanged"), b"user workbook bytes, not a database");
    assert!(resources.join("empty").is_dir());
    let session = request.journal_path().parent().unwrap().to_path_buf();
    for root in [session.join("old-program"), session.join("old-data"), session.join("new-program"),
        request.installation_root().join("releases").join(&request.expected_build_id)] {
        assert!(!root.join(tree::RESOURCE_DATA_DIRECTORY).exists(), "{} must not snapshot user resources", root.display());
    }
}

#[test]
fn internal_baseline_is_fresh_only_and_exact_probe_preserves_nonempty_owner_material() {
    let fixture = Fixture::new();
    let baseline = fixture.internal_package("program", b"internal baseline inert binary", Vec::new(), "baseline");
    let base_id = baseline.build_id.clone().expect("baseline build");
    let probe = fixture.internal_package("candidate", b"internal successor inert binary", vec![base_id], "upgrade_probe");
    assert_eq!(baseline.validate_program_only_transition(&probe).expect_err("baseline never adopts old data"),
        "maintenance.release_channel_not_supported");
    let installed = fixture.internal_package("older-baseline", b"inert installed binary", Vec::new(), "baseline");
    assert_eq!(baseline.validate_program_only_transition(&installed).expect_err("fresh-only target never has an eligible source"),
        "maintenance.compatible_combination_not_approved");
    let data = fixture.0.join("program/data");
    for (name, bytes) in [
        ("xingshi/formal-owner.bin", b"synthetic nonempty formal-memory owner bytes".as_slice()),
        ("beichen-sidecar/sequence-package.bin", b"synthetic pinned sequence package bytes".as_slice()),
        ("unknown-owner/retained.bin", b"unknown owner bytes must not be lost".as_slice()),
    ] {
        fs::create_dir_all(data.join(name).parent().unwrap()).expect("owner parent");
        fs::write(data.join(name), bytes).expect("synthetic opaque owner material");
    }
    fs::create_dir_all(data.join("system")).expect("system");
    fs::create_dir_all(data.join("unknown-owner/empty")).expect("empty retained directory");
    let before = hash_snapshot(&data, true).expect("cold nonempty snapshot");
    let request = MaintenanceRequest { program_root:fixture.0.join("program"), installation_root:None,
        data_root:data.clone(), candidate_root:fixture.0.join("candidate"), backup_root:fixture.0.join("backup"),
        session_id:"c".repeat(64), expected_build_id:probe.build_id.unwrap() };
    fs::create_dir(&request.backup_root).expect("backup parent");
    let result = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with(path, journal, timeout, inert_inspection, |_| Ok(()), |_| Ok(()))
    }).expect("real synthetic cold backup and atomic activation");
    assert_eq!(result.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(hash_snapshot(&data, true).unwrap().iter().map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>(),
        before.iter().map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>());
    assert_eq!(hash_snapshot(&request.journal_path().parent().unwrap().join("old-data"), true).unwrap().iter()
        .map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>(), before.iter().map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>());
    assert!(data.join("unknown-owner/empty").is_dir());
    assert!(rollback_update(&request.journal_path(), Duration::ZERO).is_err(), "committed data is never downgraded");
}

#[test]
fn internal_release_rejects_test_sources_probe_sources_and_schema_changes_even_if_allowlisted() {
    let fixture = Fixture::new();
    let old_test = fixture.package("old-test", b"old test", Vec::new());
    let baseline = fixture.internal_package("baseline", b"baseline", Vec::new(), "baseline");
    let candidate = fixture.internal_package("candidate", b"probe", vec![old_test.build_id.clone().unwrap(), baseline.build_id.clone().unwrap()], "upgrade_probe");
    assert_eq!(candidate.validate_program_only_transition(&old_test).unwrap_err(), "maintenance.release_channel_not_supported");
    candidate.validate_program_only_transition(&baseline).expect("only exact internal baseline");
    let mut changed = baseline.clone();
    changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[0].target_version += 1;
    assert_eq!(candidate.validate_program_only_transition(&changed).unwrap_err(), "maintenance.owner_migration_requires_supported_validator");
    let mut invalid = baseline.clone();
    invalid.activation.as_mut().unwrap().validated_from_build_ids.push("a".repeat(64));
    assert_eq!(invalid.validate_update_package().unwrap_err(), "maintenance.internal_release_role_invalid");
    let mut wrong_source = baseline;
    wrong_source.release_role = Some("upgrade_probe".into());
    assert_eq!(candidate.validate_program_only_transition(&wrong_source).unwrap_err(), "maintenance.release_channel_not_supported");
}

#[test]
fn internal_interrupted_activation_recovers_the_previous_pointer_without_restoring_or_erasing_data() {
    let fixture = Fixture::new(); let (mut request, mut journal) = fixture.request();
    let baseline = fixture.internal_package("program", b"internal baseline", Vec::new(), "baseline");
    let base_id = baseline.build_id.unwrap();
    let candidate = fixture.internal_package("candidate", b"dedicated successor", vec![base_id.clone()], "upgrade_probe");
    request.expected_build_id = candidate.build_id.unwrap();
    journal.request = request.clone();
    journal.previous_version = "0.3.0".into(); journal.candidate_version = "0.3.0".into();
    let before = sha256_file(&request.data_root.join("unknown-owner/material.bin")).unwrap();
    let descriptor = ActiveRelease { schema_version:1, installation_root:request.program_root.clone(),
        data_root:request.data_root.clone(), base_build_id:base_id, active_build_id:None,
        previous_build_id:None, session_id:request.session_id.clone() };
    activation::write_active_release(&request.program_root, &descriptor).unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new().read(true).share_mode(1)
        .open(request.program_root.join(activation::ACTIVE_RELEASE_FILE)).unwrap();
    let failure = apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection,
        |_| Ok(()), |_| panic!("interrupted update must not launch any owner")).unwrap_err();
    assert!(failure.starts_with("maintenance.journal_write_failed:atomic_replace:"));
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).is_err());
    drop(held);
    let recovered = rollback_update(&request.journal_path(), Duration::ZERO).expect("same-schema explicit interrupted recovery");
    assert_eq!(recovered.phase, MaintenancePhase::RolledBack);
    assert_eq!(activation::read_active_release(&request.program_root).unwrap(), Some(descriptor));
    assert_eq!(sha256_file(&request.data_root.join("unknown-owner/material.bin")).unwrap(), before);
    assert!(request.data_root.join("unknown-owner/empty").is_dir());
    assert!(request.journal_path().parent().unwrap().join("failed-next-activation.json").is_file());
}

#[test]
fn fresh_private_packages_with_atomically_rewritten_sealed_manifest_activate_with_exact_security() {
    use yichen_file_native::NativeDirectory;
    let fixture = Fixture::new();
    let previous = fixture.package("base-payload", b"inert stable release", Vec::new());
    let base_id = previous.build_id.expect("baseline build");
    fixture.package("next-payload", b"inert next release", vec![base_id.clone()]);
    for (source, target) in [("base-payload", "program"), ("next-payload", "candidate")] {
        crate::install_fresh(&crate::FreshInstallRequest { source_root: fixture.0.join(source), target_root: fixture.0.join(target) })
            .expect("real private fresh materialization, never execute inert payload");
    }
    let candidate_root = fixture.0.join("candidate");
    let manifest_path = candidate_root.join(crate::manifest::RELEASE_MANIFEST);
    let mut edited = PortableRelease::read(&candidate_root).expect("private candidate manifest");
    edited.version = "0.1.1-r13-test-next".into();
    tree::atomic_write_json(&manifest_path, &edited).expect("actual structured atomic editor replacement under private parent");
    let candidate = PortableRelease::seal_with_compatibility(&candidate_root, "2026-10-16T01:00:00Z".into(), None, vec![base_id])
        .expect("real seal preserves the editor-created manifest security");
    let native = NativeDirectory::open_trusted(&candidate_root).expect("candidate raw security anchor");
    let manifest_security = native.capture_child_copy_security(std::ffi::OsStr::new(crate::manifest::RELEASE_MANIFEST), false)
        .expect("raw atomic-manifest evidence").dacl_fingerprint();
    drop(native);
    let data_root = fixture.0.join("program/data");
    fs::create_dir_all(data_root.join("system")).expect("synthetic data system");
    fs::create_dir_all(data_root.join("unknown-owner/empty")).expect("unknown data directory");
    fs::write(data_root.join("unknown-owner/owner.bin"), b"synthetic retained data").expect("ordinary unprotected data");
    let data_digest = sha256_file(&data_root.join("unknown-owner/owner.bin")).expect("source data digest");
    fs::create_dir(fixture.0.join("backup")).expect("ordinary independent backup parent");
    let request = MaintenanceRequest { program_root: fixture.0.join("program"), installation_root: None, data_root,
        candidate_root, backup_root: fixture.0.join("backup"), session_id: "8".repeat(64),
        expected_build_id: candidate.build_id.expect("resealed next build") }.normalize().expect("real scope");
    let preview = inspect_request(&request).expect("same owner contracts and explicitly approved build");
    let mut journal = MaintenanceJournal { schema_version:2, request:request.clone(), phase:MaintenancePhase::Prepared,
        updated_at_ms:1, previous_version:preview.current_release.version, candidate_version:preview.candidate_release.version,
        inventory_sha256:None, read_only_inspection:None, owner_validation:None, error_code:None,
        activation:None, program_only_validation:None, root_handoff:None, p17_bootstrap:None, recovery_point:None,
        setup_archive_descriptor_sha256:None };
    fs::create_dir(request.journal_path().parent().expect("session")).expect("exclusive session");
    apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection, |_| Ok(()), |_| Ok(()))
        .expect("full real DAT plus exact S staging/backups/slot and pointer activation");
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.owner_validation.is_none(), "no real identity or authenticated owner was created");
    let slot = request.installation_root().join("releases").join(&request.expected_build_id);
    let native = NativeDirectory::open_trusted(&slot).expect("active raw security anchor");
    assert_eq!(native.capture_child_copy_security(std::ffi::OsStr::new(crate::manifest::RELEASE_MANIFEST), false)
        .expect("exact active manifest security").dacl_fingerprint(), manifest_security);
    assert_eq!(sha256_file(&request.data_root.join("unknown-owner/owner.bin")).expect("live data retained"), data_digest);
    assert!(request.data_root.join("unknown-owner/empty").is_dir());
    assert_eq!(fs::read(request.journal_path().parent().expect("session").join("old-data/unknown-owner/owner.bin"))
        .expect("real full cold data copy"), b"synthetic retained data");
}

#[test]
fn approved_program_only_activation_keeps_data_authority_and_stable_installation_without_owner_claims() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let baseline = PortableRelease::read(&request.program_root).expect("new baseline");
    let next = PortableRelease::read(&request.candidate_root).expect("same-schema next release");
    let support = baseline.maintenance.as_ref().expect("explicit owner contracts");
    assert_eq!(support.schema_version, 3);
    assert!(support.persistent_owner_catalog.is_some());
    let matrix = support.sidecar_schema_matrix.as_ref().expect("complete persistent families");
    assert_eq!(matrix.schema_version, 2);
    assert_eq!(matrix.families.len(), 9);
    for family in &matrix.families {
        assert_eq!(family.target_version, match family.owner.as_str() {
            "beichen.runtime_state" => 31,
            "yichen.component_instance_metadata" => 2,
            "yichen.notebook" => 2,
            "yichen.personal_pixel_room" => 6,
            "yichen.research_reader" | "yichen.transfer.conversation_submitted_media" => 3,
            "yichen.component_user_data.document" | "yichen.multimedia"
                | "yichen.transfer.conversation_receive_cache" => 1,
            _ => panic!("unexpected persistent family: {}", family.owner),
        }, "{}", family.owner);
    }
    assert_eq!(support.sidecar_schema_matrix, next.maintenance.as_ref().expect("next contracts").sidecar_schema_matrix);
    let original = fs::read(request.program_root.join("yichen.exe")).expect("original launcher");
    let owner = request.data_root.join("unknown-owner/material.bin");
    let owner_digest = sha256_file(&owner).expect("owner digest");
    let result = apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection, |_| Ok(()), |scope| {
        let launcher = activation::resolve_startup(&scope.installation_root().join("yichen.exe"), None)?;
        assert!(launcher.forward_to_active);
        assert_eq!(launcher.installation_root, scope.installation_root());
        assert_eq!(launcher.data_root, scope.data_root);
        let active = activation::resolve_startup(&launcher.resource_root.join("yichen.exe"), Some(&scope.data_root))?;
        assert!(!active.forward_to_active);
        assert_eq!(crate::installation_digest(&launcher.installation_root), crate::installation_digest(&active.installation_root));
        assert!(crate::DataWriterLease::acquire(&scope.data_root).is_ok(), "helper releases the original authority before launch");
        Ok(())
    });
    if result.as_ref().is_err_and(|error| error == "maintenance.available_space_unproved") {
        for (name, path) in [("installation", request.installation_root()), ("backup", request.backup_root.as_path())] {
            let capacity = yichen_file_native::NativeDirectory::open_trusted(path)
                .and_then(|directory| directory.available_to_caller_space());
            eprintln!("owned fixture {name} capacity proof: {capacity:?}");
        }
    }
    result.expect("real cold snapshot, slot and pointer activation; no process launched");
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.owner_validation.is_none());
    assert!(!journal.program_only_validation.as_ref().expect("scoped receipt").authenticated_owner_readback_performed);
    assert_eq!(sha256_file(&owner).expect("owner unchanged"), owner_digest);
    assert_eq!(fs::read(request.program_root.join("yichen.exe")).expect("stable launcher"), original);
    assert!(request.data_root.join("unknown-owner/empty").is_dir());
    assert!(request.journal_path().parent().expect("session").join("old-data/unknown-owner/material.bin").is_file());
    assert!(rollback_update(&request.journal_path(), Duration::ZERO).is_err(), "committed normal work is not rolled back to an old snapshot");
    tree::atomic_write_json(&request.data_root.join(PENDING_FILE), &PendingUpdate { schema_version:1,
        journal:request.journal_path(), session_id:request.session_id.clone(), build_id:request.expected_build_id.clone() })
        .expect("simulate committed journal with interrupted pending cleanup");
    assert!(rollback_update(&request.journal_path(), Duration::ZERO).is_err(), "residual pending cannot authorize a terminal downgrade");
    complete_program_only_update(&request.journal_path(), Duration::ZERO).expect("cold completion only clears this same committed pending");
    assert_eq!(sha256_file(&owner).expect("unchanged after cleanup completion"), owner_digest);
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).expect("same active version reopened").forward_to_active);
}

#[test]
fn interrupted_pointer_replacement_fences_all_startup_and_recovers_without_replacing_data() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let resources = request.installation_root().join(tree::RESOURCE_DATA_DIRECTORY);
    fs::create_dir_all(resources.join("empty")).expect("user resource directory");
    fs::write(resources.join("ordinary.pptx"), b"independent user resource").expect("user file");
    let base = PortableRelease::read(&request.program_root).expect("base").build_id.expect("sealed");
    let descriptor = ActiveRelease { schema_version:1, installation_root:request.program_root.clone(), data_root:request.data_root.clone(),
        base_build_id:base, active_build_id:None, previous_build_id:None, session_id:request.session_id.clone() };
    activation::write_active_release(&request.program_root, &descriptor).expect("prior pointer");
    use std::os::windows::fs::OpenOptionsExt;
    let held_pointer = fs::OpenOptions::new().read(true).share_mode(1)
        .open(request.program_root.join(activation::ACTIVE_RELEASE_FILE)).expect("deny pointer replacement but allow reads");
    let owner = request.data_root.join("unknown-owner/material.bin"); let before = sha256_file(&owner).expect("before");
    let error = apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection,
        |_| Ok(()), |_| panic!("interrupted update must not launch any program")).expect_err("OS sharing violation refuses pointer activation");
    assert!(error.starts_with("maintenance.journal_write_failed:atomic_replace:"), "{error}");
    assert_eq!(activation::read_active_release(&request.program_root).expect("old pointer"), Some(descriptor));
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).is_err());
    assert_eq!(sha256_file(&owner).expect("unchanged"), before);
    drop(held_pointer);
    let restored = rollback_update(&request.journal_path(), Duration::ZERO).expect("explicit offline recovery");
    assert_eq!(restored.phase, MaintenancePhase::RolledBack);
    let failed: ActiveRelease = serde_json::from_slice(&fs::read(request.journal_path().parent().expect("session")
        .join("failed-next-activation.json")).expect("failed pointer retained")).expect("complete candidate pointer");
    assert_eq!(failed.active_build_id.as_deref(), Some(request.expected_build_id.as_str()));
    assert_eq!(sha256_file(&owner).expect("unchanged after recovery"), before);
    assert_eq!(fs::read(resources.join("ordinary.pptx")).expect("resource survives failed activation and recovery"),
        b"independent user resource");
    assert!(resources.join("empty").is_dir());
    assert!(!request.journal_path().parent().unwrap().join("old-program/resource-data").exists());
    assert!(!activation::resolve_startup(&request.program_root.join("yichen.exe"), None).expect("old base restored").forward_to_active);
}

#[test]
fn unsupported_builds_schema_changes_and_manifest_compatibility_tampering_are_rejected() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let current = PortableRelease::read(&request.program_root).expect("current");
    let candidate = PortableRelease::read(&request.candidate_root).expect("candidate");
    let mut old = current.clone(); old.activation = None;
    assert_eq!(candidate.validate_program_only_transition(&old).expect_err("old flat has no dispatcher"),
        "maintenance.legacy_layout_requires_installer_conversion");
    let mut changed = candidate.clone();
    changed.activation.as_mut().expect("contract").validated_from_build_ids.clear();
    assert_eq!(changed.validate_update_package().expect_err("build binds compatibility declarations"), "maintenance.manifest_build_binding_changed");
    let mut old_schema = current;
    old_schema.maintenance.as_mut().expect("owner matrix").design_layout_version += 1;
    assert_eq!(candidate.validate_program_only_transition(&old_schema).expect_err("no migration path invented"),
        "maintenance.owner_migration_requires_supported_validator");
}

fn rebind_fixture_declaration(release: &mut PortableRelease) {
    release.build_id = None;
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&*release).expect("inert declaration"))));
}

#[test]
fn program_only_requires_the_exact_independent_sidecar_schema_after_build_approval() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let current = PortableRelease::read(&request.program_root).expect("new baseline");
    let candidate = PortableRelease::read(&request.candidate_root).expect("approved next release");
    candidate.validate_program_only_transition(&current).expect("same complete contract");
    for index in 0..candidate.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families.len() {
        let mut changed = candidate.clone();
        changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[index].target_version += 1;
        rebind_fixture_declaration(&mut changed);
        changed.validate_update_package().expect("well-formed future family, not supported transition");
        assert_eq!(changed.validate_program_only_transition(&current).unwrap_err(),
            "maintenance.owner_migration_requires_supported_validator", "family {index} cannot change without a real converter and recovery validator");
    }
    let mut legacy = current.clone();
    legacy.maintenance.as_mut().unwrap().schema_version = 1;
    legacy.maintenance.as_mut().unwrap().sidecar_schema_matrix = None;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    rebind_fixture_declaration(&mut legacy);
    let mut approved_legacy = candidate;
    approved_legacy.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut approved_legacy);
    assert_eq!(approved_legacy.validate_program_only_transition(&legacy).unwrap_err(),
        "maintenance.owner_migration_requires_supported_validator", "an exact approved build cannot fill an unknown family");
}

#[test]
fn historical_two_family_inventory_stays_verifiable_but_never_admits_a_program_only_update() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let mut legacy = PortableRelease::read(&request.program_root).unwrap();
    legacy.maintenance.as_mut().unwrap().schema_version = 2;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    let matrix = legacy.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap();
    matrix.schema_version = 1;
    matrix.families.retain(|family| matches!(family.owner.as_str(), "beichen.runtime_state" | "yichen.personal_pixel_room"));
    rebind_fixture_declaration(&mut legacy);
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let parsed: PortableRelease = serde_json::from_slice(&bytes).unwrap();
    parsed.validate_update_package().expect("unchanged historical sealed declaration is still readable");
    assert_eq!(serde_json::to_vec(&parsed).unwrap(), bytes);
    let mut current_candidate = PortableRelease::read(&request.candidate_root).unwrap();
    current_candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut current_candidate);
    assert_eq!(current_candidate.validate_program_only_transition(&legacy).unwrap_err(),
        "maintenance.owner_migration_requires_supported_validator", "v1 cannot be relabeled a complete baseline");
    let mut historical_candidate = legacy.clone();
    historical_candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut historical_candidate);
    assert_eq!(historical_candidate.validate_program_only_transition(&legacy).unwrap_err(),
        "maintenance.owner_migration_requires_supported_validator", "even equal incomplete v1 matrices are not a current no-migration contract");
}

#[test]
fn legacy_missing_sidecar_declaration_stays_absent_without_changing_its_sealed_binding() {
    let fixture = Fixture::new();
    let mut legacy = fixture.package("legacy", b"inert legacy payload", Vec::new());
    legacy.maintenance.as_mut().unwrap().schema_version = 1;
    legacy.maintenance.as_mut().unwrap().sidecar_schema_matrix = None;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    rebind_fixture_declaration(&mut legacy);
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(value["maintenance"].get("sidecar_schema_matrix").is_none());
    let parsed: PortableRelease = serde_json::from_slice(&bytes).unwrap();
    parsed.validate_update_package().expect("read-only legacy inventory binding remains verifiable");
    assert!(parsed.maintenance.as_ref().unwrap().sidecar_schema_matrix.is_none());
    assert_eq!(parsed.build_id, legacy.build_id);
    assert_eq!(serde_json::to_vec(&parsed).unwrap(), bytes, "no default29 or null is inserted into an old seal");
}

#[test]
fn sidecar_schema_declaration_rejects_unknown_duplicate_missing_and_malformed_families() {
    let fixture = Fixture::new();
    let original = fixture.package("new-contract", b"inert next payload", Vec::new());
    for mutation in ["unknown_owner", "engine", "schema_name", "duplicate", "missing", "zero",
        "missing_pixel", "pixel_engine", "pixel_zero", "reordered"] {
        let mut changed = original.clone();
        let matrix = changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap();
        match mutation {
            "unknown_owner" => matrix.families[0].owner = "unknown.runtime_state".into(),
            "engine" => matrix.families[0].engine = "postgresql".into(),
            "schema_name" => matrix.families[0].schema_name = "other".into(),
            "duplicate" => matrix.families.push(matrix.families[0].clone()),
            "missing" => matrix.families.clear(),
            "zero" => matrix.families[0].target_version = 0,
            "missing_pixel" => matrix.families.retain(|family| family.owner != "yichen.personal_pixel_room"),
            "pixel_engine" => matrix.families.iter_mut().find(|family| family.owner == "yichen.personal_pixel_room").unwrap().engine="postgresql".into(),
            "pixel_zero" => matrix.families.iter_mut().find(|family| family.owner == "yichen.personal_pixel_room").unwrap().target_version=0,
            "reordered" => matrix.families.reverse(),
            _ => unreachable!(),
        }
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "{mutation}");
    }
    for index in 0..original.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families.len() {
        if matches!(original.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families[index].owner.as_str(),
            "beichen.runtime_state" | "yichen.personal_pixel_room") { continue; }
        let mut changed = original.clone();
        changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families.remove(index);
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "missing new family {index}");
        if original.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families[index].owner == "yichen.component_instance_metadata" {
            assert_eq!(changed.validate_program_only_transition(&changed).unwrap_err(), "maintenance.package_support_declaration_invalid",
                "the unpublished eight-family draft cannot become a current contract even when both declarations are equal");
        }
    }
    let mut changed = original.clone();
    changed.maintenance.as_mut().unwrap().sidecar_schema_matrix = None;
    rebind_fixture_declaration(&mut changed);
    assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid");
    for mutation in ["boolean_version", "unknown_field", "unknown_family_field"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let matrix = &mut value["maintenance"]["sidecar_schema_matrix"];
        match mutation {
            "boolean_version" => matrix["families"][0]["target_version"] = serde_json::json!(true),
            "unknown_field" => matrix["unexpected"] = serde_json::json!(true),
            "unknown_family_field" => matrix["families"][0]["unexpected"] = serde_json::json!(true),
            _ => unreachable!(),
        }
        assert!(serde_json::from_value::<PortableRelease>(value).is_err(), "{mutation}");
    }
    let mut changed = original;
    changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[0].target_version = 30;
    assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.manifest_build_binding_changed",
        "the independent family is part of the sealed build binding");
}

#[test]
fn every_persistent_leaf_codec_is_part_of_the_original_program_only_gate() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let current = PortableRelease::read(&request.program_root).unwrap();
    let candidate = PortableRelease::read(&request.candidate_root).unwrap();
    candidate.validate_program_only_transition(&current).expect("same complete typed contract");
    let catalog = candidate.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap();
    for owner in &catalog.owners {
        for leaf in &owner.leaves {
            let mut changed = candidate.clone();
            let source_id = &leaf.codec_bindings[0];
            let source = changed.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
                .source_bindings.iter_mut().find(|source| &source.source_id == source_id).unwrap();
            source.sha256 = if source.sha256 == "a".repeat(64) { "b".repeat(64) } else { "a".repeat(64) };
            rebind_fixture_declaration(&mut changed);
            changed.validate_update_package().expect("well-formed reviewed-source change is not a converter");
            assert_eq!(changed.validate_program_only_transition(&current).unwrap_err(),
                "maintenance.owner_migration_requires_supported_validator", "{}/{}", owner.owner, leaf.leaf_id);
        }
    }
}

#[test]
fn incomplete_or_misbound_catalog_cannot_enter_even_an_equal_program_only_pair() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let original = PortableRelease::read(&request.candidate_root).unwrap();
    for mutation in ["missing_catalog", "missing_owner", "missing_leaf", "duplicate_leaf", "reordered", "parent",
        "root", "root_path", "physical_root_template", "physical_root_sources", "preservation", "missing_secret", "selector", "source_path", "typed_unversioned", "missing_transaction_21", "admission"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let catalog = &mut value["maintenance"]["persistent_owner_catalog"];
        match mutation {
            "missing_catalog" => { value["maintenance"].as_object_mut().unwrap().remove("persistent_owner_catalog"); }
            "missing_owner" => { catalog["owners"].as_array_mut().unwrap().pop(); }
            "missing_leaf" => { catalog["owners"][0]["leaves"].as_array_mut().unwrap().pop(); }
            "duplicate_leaf" => {
                let duplicate = catalog["owners"][0]["leaves"][0].clone();
                catalog["owners"][0]["leaves"].as_array_mut().unwrap().push(duplicate);
            }
            "reordered" => catalog["owners"].as_array_mut().unwrap().reverse(),
            "parent" => catalog["owners"][0]["leaves"][0]["parent"] = serde_json::json!("missing"),
            "root" => catalog["owners"][0]["leaves"][0]["root_binding"]["root_id"] = serde_json::json!("DATA"),
            "root_path" => catalog["owners"][0]["leaves"][0]["root_binding"]["paths"] = serde_json::json!(["other.json"]),
            "physical_root_template" => catalog["roots"][0]["path_template"] = serde_json::json!("other-controlled-root"),
            "physical_root_sources" => {
                let first = catalog["roots"][0]["construction_sources"].clone();
                let second = catalog["roots"][1]["construction_sources"].clone();
                assert_ne!(first, second);
                catalog["roots"][0]["construction_sources"] = second;
                catalog["roots"][1]["construction_sources"] = first;
            }
            "preservation" => catalog["owners"][0]["leaves"][0]["preservation"] = serde_json::json!("historical_readonly"),
            "missing_secret" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "yichen.identity").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "formal-package").unwrap();
                leaf["dependencies"] = serde_json::json!([]);
            }
            "selector" => catalog["source_bindings"][0]["selector"] = serde_json::json!("rust:guess:SCHEMA"),
            "source_path" => catalog["source_bindings"][0]["path"] = serde_json::json!("data/private.json"),
            "typed_unversioned" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "beichen.memes").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "catalog-and-json").unwrap();
                leaf["format_descriptor"] = serde_json::json!({"kind":"integer","read_versions":[1],"write_versions":[1],"source_bindings":leaf["codec_bindings"].clone()});
            }
            "missing_transaction_21" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "yichen.llm_workbench").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "transactions").unwrap();
                leaf["format_descriptor"]["read_versions"] = serde_json::json!(["2.0"]);
                leaf["format_descriptor"]["write_versions"] = serde_json::json!(["2.0"]);
            }
            "admission" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "beichen.settings").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "vision").unwrap();
                leaf["admission_status"] = serde_json::json!("same_contract_only");
            }
            _ => unreachable!(),
        }
        let mut changed: PortableRelease = serde_json::from_value(value).expect("structurally typed negative fixture");
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "{mutation}");
        assert!(changed.validate_program_only_transition(&changed).is_err(), "{mutation} cannot be accepted merely because both sides match");
    }
}

#[test]
fn catalog_rejects_cross_leaf_source_swaps_even_in_an_equal_program_only_pair() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let original = PortableRelease::read(&request.candidate_root).unwrap();
    for binding in ["writer_bindings", "reader_bindings", "codec_bindings", "probe_readers", "integer_format", "literal_format", "nested_format"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let catalog = &mut value["maintenance"]["persistent_owner_catalog"];
        let sources = catalog["source_bindings"].clone();
        let pointer = |owner: &str, identifier: &str, suffix: &str| {
            let owner_index = catalog["owners"].as_array().unwrap().iter().position(|entry| entry["owner"] == owner).unwrap();
            let leaf_index = catalog["owners"][owner_index]["leaves"].as_array().unwrap().iter()
                .position(|leaf| leaf["leaf_id"] == identifier).unwrap();
            format!("/owners/{owner_index}/leaves/{leaf_index}{suffix}")
        };
        let (first, second) = match binding {
            "literal_format" => (pointer("beichen.experience", "shutdown-proof", "/format_descriptor/source_bindings"),
                pointer("beichen.settings", "napcat", "/format_descriptor/source_bindings")),
            "nested_format" => (pointer("yichen.notebook", "body-codecs", "/format_descriptor/fields/0/descriptor/source_bindings"),
                pointer("beichen.formal_artifact", "tool-results", "/format_descriptor/source_bindings")),
            _ => {
                let suffix = match binding {
                    "probe_readers" => "/probe_binding/reader_bindings".into(),
                    "integer_format" => "/format_descriptor/source_bindings".into(),
                    _ => format!("/{binding}"),
                };
                (pointer("beichen.formal_artifact", "lifecycle", &suffix), pointer("beichen.formal_artifact", "tool-results", &suffix))
            }
        };
        let first_refs = catalog.pointer(&first).unwrap().clone();
        let second_refs = catalog.pointer(&second).unwrap().clone();
        assert_ne!(first_refs, second_refs, "{binding}");
        *catalog.pointer_mut(&first).unwrap() = second_refs;
        *catalog.pointer_mut(&second).unwrap() = first_refs;
        assert_eq!(catalog["source_bindings"], sources, "the source inventory is unchanged");
        let mut changed: PortableRelease = serde_json::from_value(value).expect("legal typed references with wrong leaf ownership");
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "{binding}");
        assert!(changed.validate_program_only_transition(&changed).is_err(), "{binding} cannot pass merely because both sides match");
    }
}

#[test]
fn typed_catalog_rejects_unknown_fields_wrong_scalar_types_and_malformed_nested_codecs() {
    let fixture = Fixture::new();
    let original = fixture.package("typed-catalog-negative", b"inert typed contract", Vec::new());
    for mutation in ["unknown_catalog", "unknown_leaf", "unknown_source", "boolean_schema", "integer_for_string", "unknown_kind", "missing_parent"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let catalog = &mut value["maintenance"]["persistent_owner_catalog"];
        match mutation {
            "unknown_catalog" => catalog["unexpected"] = serde_json::json!(true),
            "unknown_leaf" => catalog["owners"][0]["leaves"][0]["unexpected"] = serde_json::json!(true),
            "unknown_source" => catalog["source_bindings"][0]["unexpected"] = serde_json::json!(true),
            "boolean_schema" => catalog["schema_version"] = serde_json::json!(true),
            "integer_for_string" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "yichen.llm_workbench").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "transactions").unwrap();
                leaf["format_descriptor"]["read_versions"] = serde_json::json!([20, 21]);
            }
            "unknown_kind" => catalog["owners"][0]["leaves"][0]["format_descriptor"]["kind"] = serde_json::json!("guess_one"),
            "missing_parent" => { catalog["owners"][0]["leaves"][0].as_object_mut().unwrap().remove("parent"); }
            _ => unreachable!(),
        }
        assert!(serde_json::from_value::<PortableRelease>(value).is_err(), "{mutation}");
    }
}

#[test]
fn support_two_seal_is_read_only_and_never_inherits_the_catalog_or_new_admission() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let mut legacy = PortableRelease::read(&request.program_root).unwrap();
    legacy.maintenance.as_mut().unwrap().schema_version = 2;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    rebind_fixture_declaration(&mut legacy);
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let parsed: PortableRelease = serde_json::from_slice(&bytes).unwrap();
    parsed.validate_update_package().expect("historical inventory validation, not admission");
    assert_eq!(serde_json::to_vec(&parsed).unwrap(), bytes);
    assert!(parsed.maintenance.as_ref().unwrap().persistent_owner_catalog.is_none());
    let mut candidate = PortableRelease::read(&request.candidate_root).unwrap();
    candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut candidate);
    assert_eq!(candidate.validate_program_only_transition(&parsed).unwrap_err(), "maintenance.owner_migration_requires_supported_validator");
}

#[test]
fn support_three_catalog_refuses_tool_local_user_state_before_sealing_or_activation() {
    let fixture = Fixture::new();
    let original = fixture.package("uncomposed-vision", b"inert next payload", Vec::new());
    let root = fixture.0.join("uncomposed-vision");
    let directory = root.join("runtime/beichen-sidecar/_internal/beichen_hub/tools/vision_control/.runtime");
    fs::create_dir_all(&directory).unwrap();
    assert_eq!(original.verify_program(&root).unwrap_err(), "maintenance.unadmitted_tool_local_state", "even an empty prospective user-state root is not a program payload");
    fs::write(directory.join("settings.json"), b"synthetic original tool-local settings").unwrap();
    let before = fs::read(root.join(crate::manifest::RELEASE_MANIFEST)).unwrap();
    assert_eq!(PortableRelease::seal(&root, "2026-10-26T00:00:00Z".into(), None).unwrap_err(), "maintenance.unadmitted_tool_local_state");
    assert_eq!(fs::read(root.join(crate::manifest::RELEASE_MANIFEST)).unwrap(), before);
    assert_eq!(fs::read(directory.join("settings.json")).unwrap(), b"synthetic original tool-local settings");
    let mut old = original;
    old.maintenance.as_mut().unwrap().schema_version = 2;
    old.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    old.program_files.push(crate::manifest::ReleaseFile {
        path: "runtime/beichen-sidecar/_internal/beichen_hub/tools/vision_control/.runtime/settings.json".into(),
        size_bytes: fs::metadata(directory.join("settings.json")).unwrap().len(),
        sha256: sha256_file(&directory.join("settings.json")).unwrap(),
    });
    rebind_fixture_declaration(&mut old);
    old.validate_update_package().expect("old inventory declaration remains read-only; it is not a new upgrade source");
    old.verify_program(&root).expect("the original historical tree can still be verified without changing its files");
}

#[test]
fn internal_managed_environment_payload_is_refused_before_sealing_or_staging() {
    let fixture = Fixture::new();
    fixture.short_package_at_version("candidate", b"fixture only", Vec::new(), "0.2.1");
    let root = fixture.0.join("candidate");
    for path in ["runtime/maintenance/dependencies.json", "runtime/maintenance/wheels/example.whl",
        "runtime/command-sandbox/python/Lib/venv/__init__.py", "runtime/ocr/site-packages/cv2.pyd"] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, b"ordinary framework dependency").unwrap();
    }
    let before = PortableRelease::seal_with_startup_protocol(&root, "2026-10-26T00:00:00Z".into(), None,
        Vec::new(), activation::SHORT_STARTUP_PROTOCOL).unwrap();
    before.verify_program(&root).unwrap();
    let manifest = root.join(crate::manifest::RELEASE_MANIFEST);
    let original_manifest = fs::read(&manifest).unwrap();
    let error = "maintenance.unadmitted_managed_environment";
    for directory in ["runtime/.VENV", "DEPS", "runtime/maintenance/deps/py", "runtime/YC-aB0123456789"] {
        let directory = root.join(directory);
        fs::create_dir_all(&directory).unwrap();
        assert_eq!(before.verify_program(&root).unwrap_err(), error);
        assert_eq!(crate::manifest::fast_program::validate_layout(&before, &tree::program_shape(&root, false).unwrap(), false)
            .unwrap_err(), error);
        assert_eq!(PortableRelease::seal(&root, "2026-10-26T00:00:00Z".into(), None).unwrap_err(), error);
        fs::remove_dir(&directory).unwrap();
    }

    let path = "runtime/ocr/my-env/PYVENV.CFG";
    let config = root.join(path);
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(&config, b"fixture user environment settings").unwrap();
    assert_eq!(PortableRelease::seal(&root, "2026-10-26T00:00:00Z".into(), None).unwrap_err(), error);
    assert_eq!(fs::read(&manifest).unwrap(), original_manifest);
    assert_eq!(fs::read(&config).unwrap(), b"fixture user environment settings");

    let mut forbidden = before;
    forbidden.program_files.push(crate::manifest::ReleaseFile {
        path: path.into(), size_bytes: fs::metadata(&config).unwrap().len(), sha256: sha256_file(&config).unwrap(),
    });
    rebind_fixture_declaration(&mut forbidden);
    assert_eq!(forbidden.validate_update_package().unwrap_err(), error);
    let mut historical = forbidden;
    historical.version = "0.2.0".into();
    rebind_fixture_declaration(&mut historical);
    historical.validate_previous_package().expect("historical manifest policy is unchanged");
}

#[test]
fn malformed_descriptor_and_direct_inactive_release_never_fall_back_to_adjacent_data() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let slot = activation::prepare_release_slot(&request.program_root, 1, &request.expected_build_id).expect("inert slot");
    fs::write(slot.join("yichen.exe"), b"inert").expect("payload");
    assert_eq!(activation::resolve_startup(&slot.join("yichen.exe"), None).expect_err("direct version startup must be bound"),
        "maintenance.activation_descriptor_required");
    fs::write(request.program_root.join(activation::ACTIVE_RELEASE_FILE), b"{\"unexpected\":true}").expect("malformed descriptor");
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).is_err());
    assert!(!slot.join("data").exists());
}

fn outer_request(fixture: &Fixture) -> MaintenanceRequest {
    let (request, _) = fixture.request();
    fs::remove_dir(request.journal_path().parent().expect("empty session"))
        .expect("the real apply boundary creates its own exclusive session");
    request
}

#[test]
fn committed_pending_cleanup_failure_keeps_terminal_phase_and_allows_only_completion() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new();
    let request = outer_request(&fixture);
    let owner = request.data_root.join("unknown-owner/material.bin");
    let original = fs::read(&owner).expect("original synthetic owner bytes");
    let launches = std::cell::Cell::new(0);
    let error = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with_finalization(path, journal, timeout, inert_inspection, |_| Ok(()), |scope| {
            let held = fs::OpenOptions::new().read(true).share_mode(1)
                .open(scope.data_root.join(PENDING_FILE)).expect("deny delete after durable activation");
            let result = remove_pending_update(scope);
            drop(held);
            result
        }, |_| {
            launches.set(launches.get() + 1);
            Ok(())
        })
    }).expect_err("post-commit cleanup failure must remain explicit");
    assert_eq!(error, format!("maintenance.committed_pending_cleanup_failed:maintenance.pending_cleanup_failed; journal={}",
        request.journal_path().display()));
    let committed = read_journal(&request.journal_path()).expect("durable committed state");
    assert_eq!(committed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(committed.error_code.as_deref(),
        Some("maintenance.committed_pending_cleanup_failed:maintenance.pending_cleanup_failed"));
    assert_eq!(activation::read_active_release(request.installation_root()).expect("candidate pointer"),
        Some(committed.activation.as_ref().expect("activation receipt").candidate.clone()));
    assert!(read_pending(request.installation_root(), &request.data_root).expect("same committed pending").is_some());
    assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).expect_err("terminal cannot be rolled back"),
        "maintenance.rollback_not_available");
    assert_eq!(launches.get(), 0, "a pending fence must not dispatch launch");

    let completed = complete_program_only_update(&request.journal_path(), Duration::ZERO)
        .expect("explicit cold completion clears only the retained pending");
    assert_eq!(completed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(completed.error_code, None);
    assert_eq!(read_journal(&request.journal_path()).expect("same terminal persisted").error_code, None);
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert_eq!(launches.get(), 0, "completion must not replay launch");
    assert_eq!(fs::read(owner).expect("owner remains unchanged"), original);
    assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).expect_err("completion is still terminal"),
        "maintenance.rollback_not_available");
}

#[test]
fn committed_launch_failure_keeps_terminal_phase_without_replay_or_rollback() {
    let fixture = Fixture::new();
    let request = outer_request(&fixture);
    let launches = std::cell::Cell::new(0);
    let error = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with(path, journal, timeout, inert_inspection, |_| Ok(()), |_| {
            launches.set(launches.get() + 1);
            Err("maintenance.new_app_launch_failed".into())
        })
    }).expect_err("launch failed after commit, not before replacement");
    assert_eq!(error, format!("maintenance.committed_launch_failed:maintenance.new_app_launch_failed; journal={}",
        request.journal_path().display()));
    let committed = read_journal(&request.journal_path()).expect("committed status");
    assert_eq!(committed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(committed.error_code.as_deref(), Some("maintenance.committed_launch_failed:maintenance.new_app_launch_failed"));
    assert_eq!(activation::read_active_release(request.installation_root()).expect("committed candidate"),
        Some(committed.activation.as_ref().expect("receipt").candidate.clone()));
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).expect_err("no post-commit rollback"),
        "maintenance.rollback_not_available");
    assert_eq!(complete_program_only_update(&request.journal_path(), Duration::ZERO)
        .expect_err("no pending work and no implicit relaunch"), "maintenance.no_pending_update");
    assert_eq!(launches.get(), 1);
    assert_eq!(read_journal(&request.journal_path()).expect("launch warning retained").phase,
        MaintenancePhase::ActivatedWithoutDataMigration);
}

#[test]
fn precommit_failure_still_records_blocked_without_claiming_activation() {
    let fixture = Fixture::new();
    let request = outer_request(&fixture);
    let old_program = fs::read(request.program_root.join("yichen.exe")).expect("old inert program");
    let error = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with(path, journal, timeout, inert_inspection,
            |_| Err("maintenance.synthetic_dependency_failure".into()),
            |_| panic!("precommit failure must not launch"))
    }).expect_err("failure occurs before any activation");
    assert_eq!(error, format!("maintenance.synthetic_dependency_failure; journal={}", request.journal_path().display()));
    let blocked = read_journal(&request.journal_path()).expect("precommit failure journal");
    assert_eq!(blocked.phase, MaintenancePhase::Blocked);
    assert_eq!(blocked.error_code.as_deref(), Some("maintenance.synthetic_dependency_failure"));
    assert!(blocked.activation.is_none());
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert!(activation::read_active_release(request.installation_root()).expect("no activation written").is_none());
    assert_eq!(fs::read(request.program_root.join("yichen.exe")).expect("old program intact"), old_program);
}

#[test]
fn failed_terminal_journal_write_does_not_publish_an_in_memory_commit() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new();
    let (request, mut journal) = fixture.request();
    let path = request.journal_path();
    save_journal(&path, &mut journal, MaintenancePhase::Prepared).expect("durable precommit phase");
    let before = journal.updated_at_ms;
    let held = fs::OpenOptions::new().read(true).share_mode(1).open(&path)
        .expect("deny atomic terminal replacement, permit readback");
    let error = save_journal(&path, &mut journal, MaintenancePhase::ActivatedWithoutDataMigration)
        .expect_err("terminal persistence fails deterministically at the OS rename");
    assert!(error.starts_with("maintenance.journal_write_failed:atomic_replace:"), "{error}");
    assert_eq!(journal.phase, MaintenancePhase::Prepared);
    assert_eq!(journal.updated_at_ms, before);
    assert_eq!(read_journal(&path).expect("only the durable phase is recovered").phase, MaintenancePhase::Prepared);
    drop(held);
}
