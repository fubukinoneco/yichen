use super::*;
use crate::data_scope::tests::DenyFixtureRead;
use crate::manifest::{HELPER_PATH, RELEASE_MANIFEST};
use crate::transaction::p17_recovery::{RecoveryCheckpoint, recover_local_024_with};
use std::io::Write;

const TRANSITION: ProgramOnlyTransition = ProgramOnlyTransition::ReviewedLocal023To024;
const RECOVERY: &str = "local-023-to-024-recovery";
const STATE: &str = "postgres/cluster/fixture-revision";
const OLD: &[u8] = b"opaque former workspace revision 6";
const NEW: &[u8] = b"opaque new workspace revision 8";

fn setup_fixture(fixture: &Fixture, managed: bool) -> (MaintenanceRequest, Option<ActiveRelease>, Option<Vec<u8>>) {
    let install = fixture.0.join("program");
    let data = install.join("data");
    let previous = fixture.short_package_at_version(if managed { "previous" } else { "program" },
        b"inert 0.2.3 program", Vec::new(), "0.2.3");
    let previous_build = previous.build_id.unwrap();
    fixture.short_package_at_version("candidate", b"inert 0.2.4 program", vec![previous_build.clone()], "0.2.4");
    let candidate = fixture.0.join("candidate");
    fs::write(candidate.join(crate::managed::deps::LOCK_FILE), b"fixture lock").unwrap();
    let selected = PortableRelease::seal_with_startup_protocol(&candidate, "2026-12-14T00:00:00Z".into(), None,
        vec![previous_build.clone()], activation::SHORT_STARTUP_PROTOCOL).unwrap();
    let mut request = short_request_for_build(fixture, selected.build_id.unwrap());
    fs::create_dir_all(data.join("postgres/cluster")).unwrap();
    fs::write(data.join("postgres/cluster/PG_VERSION"), b"17\n").unwrap();
    fs::write(data.join(STATE), OLD).unwrap();

    if !managed { return (request, None, None); }
    let base = fixture.short_package("base", b"inert stable launcher", Vec::new());
    tree::copy_payload_tree(&fixture.0.join("base"), &install).unwrap();
    let old_slot = activation::slot_path(&install, activation::SHORT_STARTUP_PROTOCOL, &previous_build).unwrap();
    fs::create_dir_all(&old_slot).unwrap();
    tree::copy_tree(&fixture.0.join("previous"), &old_slot, false).unwrap();
    request.program_root = old_slot;
    let active = ActiveRelease { schema_version: activation::SHORT_STARTUP_PROTOCOL, installation_root: install.clone(),
        data_root: data, base_build_id: base.build_id.unwrap(), active_build_id: Some(previous_build), previous_build_id: None,
        session_id: "d".repeat(64) };
    let bytes = serde_json::to_vec(&active).unwrap();
    tree::durable_write_bytes(&install.join(activation::ACTIVE_RELEASE_FILE), &bytes).unwrap();
    (request, Some(active), Some(bytes))
}

fn fixture_archive(fixture: &Fixture, candidate: &Path) -> VerifiedProgramArchive {
    let release = PortableRelease::read(candidate).unwrap();
    let archive = fixture.0.join("fixture.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    for name in release.program_files.iter().map(|file| file.path.as_str()).chain([RELEASE_MANIFEST]) {
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(&fs::read(candidate.join(name)).unwrap()).unwrap();
    }
    writer.finish().unwrap();
    VerifiedProgramArchive::open(&archive, fs::metadata(&archive).unwrap().len(), 32 * 1024 * 1024,
        &sha256_file(&archive).unwrap(), &sha256_file(&candidate.join(RELEASE_MANIFEST)).unwrap(),
        &sha256_file(&candidate.join(crate::managed::deps::LOCK_FILE)).unwrap()).unwrap()
}

fn synthetic_review(candidate: &PortableRelease, previous: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
    assert_eq!(candidate.version, "0.2.4");
    assert_eq!(previous.version, "0.2.3");
    Ok(TRANSITION)
}

fn apply_fixture(request: &MaintenanceRequest, previous: Option<&ActiveRelease>, archive: Option<&mut VerifiedProgramArchive>)
    -> MaintenanceResult<MaintenanceJournal> {
    let current = PortableRelease::read(&request.program_root).unwrap().build_id.unwrap();
    // Substitute only the manifest review and executable callbacks. Keep the
    // same archive, cold lease, snapshot, activation and pending operations.
    apply_update_with_approval(request, None, Duration::ZERO, UpdateEntry::Generic, |path, journal, timeout, format| {
        assert_eq!(format.format, BackupFormat::DataOnlyV2);
        let plan = UpdateBackupPlan::for_transition(format.format, TRANSITION);
        apply_cold_with_precommit_approval(path, journal, timeout, Some(plan), None, Some((previous, &current)), archive,
            synthetic_review, |_, data, edge| {
                assert_eq!(edge, TRANSITION);
                assert!(data.join(PENDING_FILE).exists());
                Ok(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[],
                    "supported_design_layout":5,"database_validation":"authenticated_owner_startup",
                    "custom_sql_schema_matching_required":false}))
            }, |_| Ok(()), |_| Ok(()), remove_pending_update, |_| Ok(()))
    })
}

fn installed_fixture(fixture: &Fixture, managed: bool) -> (MaintenanceJournal, Option<Vec<u8>>) {
    let (request, previous, original) = setup_fixture(fixture, managed);
    let mut archive = fixture_archive(fixture, &request.candidate_root);
    (apply_fixture(&request, previous.as_ref(), Some(&mut archive)).unwrap(), original)
}

#[test]
fn local_024_recovery_matches_cold_data_to_old_program_and_preserves_new_scene() {
    for managed in [false, true] {
        let fixture = Fixture::new();
        let (request, previous, original_pointer) = setup_fixture(&fixture, managed);
        let data = &request.data_root;
        let (component, registration) = if managed {
            let (profile, [registration, _]) = component_webview::registered_profile(data);
            let cache = format!("{profile}/EBWebView");
            fs::create_dir_all(data.join(&cache).join("opaque")).unwrap();
            fs::write(data.join(&cache).join("opaque/cache.bin"), b"retained WebView cache").unwrap();
            (Some(cache), Some(registration))
        } else { (None, None) };
        let opaque = component.as_ref().map(|cache| data.join(cache).join("opaque"));
        let fence = opaque.as_ref().map(|path| DenyFixtureRead::new(path, false));
        if let Some(path) = &opaque { assert_eq!(fs::read_dir(path).unwrap_err().raw_os_error(), Some(5)); }
        let stamp = |name: &str| {
            let path = data.join(name);
            yichen_file_native::NativeDirectory::open_trusted(path.parent().unwrap()).unwrap()
                .metadata(path.file_name().unwrap()).unwrap().identity
        };
        let registration_id = registration.as_deref().map(stamp);
        let mut archive = fixture_archive(&fixture, &request.candidate_root);
        let journal = apply_fixture(&request, previous.as_ref(), Some(&mut archive)).unwrap();
        let path = journal.request.journal_path();
        let session = path.parent().unwrap();
        let recovery = session.join(RECOVERY);
        let old_snapshot = session.join("old-data");
        let digest = sha256_file(&path).unwrap();
        assert!(journal.retains_deferred_owner_backup() && journal.p17_bootstrap.is_none());
        assert_eq!(journal.program_only_validation.as_ref().unwrap().scope, LOCAL_024_PROGRAM_SCOPE);
        assert_eq!(fs::read(recovery.join("yichen-updater.exe")).unwrap(), fs::read(request.candidate_root.join(HELPER_PATH)).unwrap());
        assert_eq!(fs::read(old_snapshot.join(STATE)).unwrap(), OLD);
        assert!(!session.join("old-program").exists() && !data.join(PENDING_FILE).exists());

        let (selected, candidate_pointer) = activation::read_active_record(request.installation_root()).unwrap().unwrap();
        let new_program = activation::resource_for(request.installation_root(), Some(&selected)).unwrap();
        fs::write(data.join(STATE), NEW).unwrap();
        fs::write(data.join("new-only.txt"), b"newly committed owner state").unwrap();
        // Real model snapshots have nested read-only directories, including empty roots.
        let snapshot = PathBuf::from("sidecars/beichen-control").join("a".repeat(64))
            .join("generations/normal-source/runtime_state/llm_core/ocr_model_credentials/snapshots")
            .join("b".repeat(64));
        let roots = data.join(&snapshot);
        fs::create_dir_all(roots.join("root-0")).unwrap();
        fs::create_dir(roots.join("root-1")).unwrap();
        fs::write(roots.join("root-1/model.bin"), b"new model").unwrap();
        for directory in [roots.join("root-0"), roots.join("root-1"), roots.clone()] {
            let mut permissions = fs::metadata(&directory).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(directory, permissions).unwrap();
        }
        assert_eq!(rollback_update(&path, Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
        assert!(recover_p17_bootstrap(&path, &digest, Duration::ZERO).is_err());
        assert!(recover_local_023_to_024(&path, &digest, Duration::ZERO).is_err(), "inert manifests cannot pass real review");
        let result = recover_local_024_with(&path, &digest, Duration::ZERO, synthetic_review, |_| Ok(())).unwrap();
        let receipt = serde_json::to_value(result).unwrap();
        assert_eq!(receipt["operation"], "restore_local_023_to_024_pre_upgrade_snapshot");
        assert_eq!(receipt["application_started"], false);
        assert_eq!(receipt["authenticated_owner_readback_performed"], false);
        assert_eq!(receipt["restored_build_id"], PortableRelease::read(&request.program_root).unwrap().build_id.unwrap());
        assert_eq!(fs::read(data.join(STATE)).unwrap(), OLD);
        assert!(!data.join("new-only.txt").exists() && !data.join(PENDING_FILE).exists());
        assert_eq!(fs::read(recovery.join("failed-data").join(STATE)).unwrap(), NEW);
        assert_eq!(fs::read(recovery.join("failed-data/new-only.txt")).unwrap(), b"newly committed owner state");
        let preserved = recovery.join("failed-data").join(&snapshot);
        assert!(!roots.exists() && preserved.join("root-0").is_dir());
        assert_eq!(fs::read(preserved.join("root-1/model.bin")).unwrap(), b"new model");
        assert_eq!(fs::read(recovery.join("failed-active-release.json")).unwrap(), candidate_pointer);
        let (restored, raw) = activation::read_active_record(request.installation_root()).unwrap().unwrap();
        assert_eq!(activation::resource_for(request.installation_root(), Some(&restored)).unwrap(), request.program_root);
        if let Some(original) = original_pointer { assert_eq!(raw, original); }
        let root = request.installation_root();
        assert_eq!(activation::resolve_startup(&root.join("yichen.exe"), None).unwrap().resource_root, request.program_root);
        assert!(activation::resolve_startup(&new_program.join("yichen.exe"), None).is_err());
        assert_eq!(fs::read(new_program.join("yichen.exe")).unwrap(), b"inert 0.2.4 program");
        assert_eq!(fs::read(root.join("resource-data/opaque.bin")).unwrap(), b"original external library");
        verify_snapshot(session, &journal).unwrap();
        if let Some(cache) = component {
            assert_eq!(fs::read_dir(opaque.unwrap()).unwrap_err().raw_os_error(), Some(5));
            drop(fence);
            assert_eq!(fs::read(data.join(&cache).join("opaque/cache.bin")).unwrap(), b"retained WebView cache");
            assert!(!old_snapshot.join(&cache).exists() && !recovery.join("failed-data").join(&cache).exists());
            assert_eq!(registration.as_deref().map(stamp), registration_id);
        }
    }
}

#[test]
fn local_024_requires_verified_archive_and_rejects_changed_backup_before_live_writes() {
    let fixture = Fixture::new();
    let (request, previous, _) = setup_fixture(&fixture, false);
    assert!(apply_fixture(&request, previous.as_ref(), None).unwrap_err()
        .starts_with("maintenance.local_023_to_024_verified_setup_required"));
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert!(!request.journal_path().with_file_name("old-data").exists());

    let fixture = Fixture::new();
    let (journal, _) = installed_fixture(&fixture, false);
    let path = journal.request.journal_path();
    let data = &journal.request.data_root;
    fs::write(data.join(STATE), NEW).unwrap();
    fs::write(path.with_file_name("old-data").join(STATE), vec![b'x'; OLD.len()]).unwrap();
    let digest = sha256_file(&path).unwrap();
    let recover = |digest: &str| recover_local_024_with(&path, digest, Duration::ZERO, synthetic_review, |_| Ok(()));
    assert_eq!(recover(&"f".repeat(64)).unwrap_err(), "maintenance.local_023_to_024_recovery_journal_changed");
    assert_eq!(recover(&digest).unwrap_err(), "maintenance.backup_file_changed");
    assert!(!data.join(PENDING_FILE).exists() && !path.with_file_name(RECOVERY).join("failed-data").exists());
    assert_eq!(fs::read(data.join(STATE)).unwrap(), NEW);
}

#[test]
fn local_024_cold_restore_reuses_proved_scene_but_never_replays_an_uncertain_copy() {
    for checkpoint in [RecoveryCheckpoint::FailedScenePreserved, RecoveryCheckpoint::DataRestoreStarted,
        RecoveryCheckpoint::ActivationPublished] {
        let fixture = Fixture::new();
        let (journal, _) = installed_fixture(&fixture, false);
        let request = &journal.request;
        let path = request.journal_path();
        let digest = sha256_file(&path).unwrap();
        let pending = request.data_root.join(PENDING_FILE);
        fs::write(request.data_root.join(STATE), NEW).unwrap();
        assert_eq!(recover_local_024_with(&path, &digest, Duration::ZERO, synthetic_review, |point| {
            if point == checkpoint { Err("fixture.interrupted".into()) } else { Ok(()) }
        }).unwrap_err(), "fixture.interrupted");
        let recovery = path.with_file_name(RECOVERY);
        assert_eq!(fs::read(recovery.join("failed-data").join(STATE)).unwrap(), NEW);
        let preserved = fs::read(recovery.join("preserved.json")).unwrap();
        if checkpoint != RecoveryCheckpoint::FailedScenePreserved {
            assert!(pending.exists());
            assert!(activation::resolve_startup(&request.installation_root().join("yichen.exe"), None).is_err());
        }
        let result = recover_local_024_with(&path, &digest, Duration::ZERO, synthetic_review, |_| Ok(()));
        if checkpoint == RecoveryCheckpoint::DataRestoreStarted {
            assert!(result.unwrap_err().starts_with("maintenance.local_023_to_024_recovery_copy_outcome_unproved:"));
            assert!(!request.data_root.join(STATE).exists() && pending.exists());
            assert!(!recovery.join("restored.json").exists());
        } else {
            result.unwrap();
            assert!(!pending.exists());
            assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
            assert!(recovery.join("restored.json").exists());
        }
        assert_eq!(fs::read(recovery.join("preserved.json")).unwrap(), preserved);
        assert_eq!(fs::read(recovery.join("failed-data").join(STATE)).unwrap(), NEW);
    }
}
