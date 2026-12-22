use super::*;
use crate::data_scope::tests::DenyFixtureRead;
use crate::manifest::{HELPER_PATH, RELEASE_MANIFEST};
use crate::transaction::p17_recovery::{RecoveryCheckpoint, recover_local_024_with};
use std::io::Write;

mod rolling_scope;
mod setup_resume;
mod rolling_setup_fixture;
pub(crate) use rolling_setup_fixture::{seal_rolling_program, with_protected_026_setup};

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

        let (selected, candidate_pointer) = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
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
        let (restored, raw) = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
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

// 0.2.6 is reserved for the two real manifest pins. The synthetic ordinary
// rotation uses 0.2.16+ so it cannot accidentally exercise that exception.
fn rolling_candidate(fixture: &Fixture, name: &str, version: &str, source: String) -> PortableRelease {
    fixture.short_package_at_version(name, name.as_bytes(), vec![source.clone()], version);
    let root = fixture.0.join(name);
    fs::write(root.join(crate::managed::deps::LOCK_FILE), b"inert fixture lock").unwrap();
    PortableRelease::seal_with_startup_protocol(&root, "2026-12-14T00:00:00Z".into(), None,
        vec![source], activation::SHORT_STARTUP_PROTOCOL).unwrap()
}

fn rolling_request(fixture: &Fixture, name: &str, version: &str, session: char) -> MaintenanceRequest {
    let installation = fixture.0.join("program");
    let active = activation::read_active_release(&installation).unwrap();
    let resource = activation::resource_for(&installation, active.as_ref()).unwrap();
    let data_root = active.map_or_else(|| installation.join("data"), |value| value.data_root);
    let previous = PortableRelease::read(&resource).unwrap().build_id.unwrap();
    let target = rolling_candidate(fixture, name, version, previous);
    MaintenanceRequest { program_root: resource, installation_root: Some(installation.clone()),
        data_root, candidate_root: fixture.0.join(name), backup_root: installation.join(".yu"),
        session_id: session.to_string().repeat(64), expected_build_id: target.build_id.unwrap() }.normalize().unwrap()
}

fn rolling_base(fixture: &Fixture, version: &str, external_data: bool) {
    let base = fixture.short_package_at_version("program", b"inert stable launcher", Vec::new(), version);
    let installation = fixture.0.join("program");
    let data = if external_data { fixture.0.join("external-data") } else { installation.join("data") };
    fs::create_dir_all(data.join("system")).unwrap();
    fs::create_dir_all(data.join("postgres/cluster")).unwrap();
    fs::write(data.join("postgres/cluster/PG_VERSION"), b"17\n").unwrap();
    fs::write(data.join(STATE), OLD).unwrap();
    fs::create_dir_all(installation.join("resource-data")).unwrap();
    fs::write(installation.join("resource-data/sample"), b"external owner data").unwrap();
    if external_data {
        // A managed installation already persisted the external Data authority.
        activation::write_active_release(&installation, &ActiveRelease {
            schema_version: activation::SHORT_STARTUP_PROTOCOL, installation_root: installation.clone(),
            data_root: data, base_build_id: base.build_id.unwrap(), active_build_id: None,
            previous_build_id: None, session_id: "b".repeat(64),
        }).unwrap();
    }
}

fn rolling_local_024(fixture: &Fixture, external_data: bool) -> MaintenanceJournal {
    rolling_base(fixture, "0.2.2", external_data);
    let first = rolling_request(fixture, "previous", "0.2.3", '3');
    activate_inert(&first).unwrap();
    let q1 = rolling_request(fixture, "candidate", "0.2.4", '4');
    let active = activation::read_active_release(q1.installation_root()).unwrap().unwrap();
    let mut archive = fixture_archive(fixture, &q1.candidate_root);
    // Only the 023-to-024 historical publisher review and unavailable business
    // executables are substituted. The actual Windows transaction writes all
    // protected controls, archives, inventory and selectors, not fixture JSON.
    let prior = apply_fixture(&q1, Some(&active), Some(&mut archive)).unwrap();
    assert_eq!(prior.schema_version, SHORT_JOURNAL);
    assert!(prior.retains_deferred_owner_backup() && prior.p17_bootstrap.is_none());
    assert_two_live_slots(&q1);
    prior
}

fn rolling_apply(fixture: &Fixture, request: &MaintenanceRequest, approval: Option<BackupRetentionApproval<'_>>,
    before_commit: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    cleanup: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    let active = activation::read_active_release(request.installation_root())?;
    let source = PortableRelease::read(&request.program_root)?.build_id.unwrap();
    let mut archive = fixture_archive(fixture, &request.candidate_root);
    apply_update_with_approval(request, approval, Duration::ZERO, UpdateEntry::Generic, |path, journal, timeout, format| {
        apply_cold_with_precommit_approval(path, journal, timeout, Some(format), approval, Some((active.as_ref(), &source)),
            Some(&mut archive), PortableRelease::classify_program_only_transition, inert_inspection, |_| Ok(()),
            before_commit, cleanup, |_| Ok(()))
    })
}

fn assert_two_live_slots(request: &MaintenanceRequest) {
    assert_eq!(fs::read_dir(request.installation_root().join(activation::SHORT_RELEASES_DIRECTORY)).unwrap().count(), 2);
}

fn flat_recovery_controls(session: &Path) -> Vec<Vec<u8>> {
    ["owner.json", JOURNAL_FILE, INVENTORY_FILE, "owned-old-data.json",
        retention::CANDIDATE_MANIFEST, "local-023-to-024-recovery/yichen-updater.exe", "old-data/postgres/cluster/PG_VERSION"]
        .iter().map(|name| fs::read(session.join(name)).unwrap()).collect()
}

fn protected_controls(session: &Path) -> Vec<Vec<u8>> {
    let mut controls = flat_recovery_controls(session);
    controls.push(fs::read(session.join("owned-previous-program.json")).unwrap());
    controls
}

#[test]
fn internal_rolling_upgrade_preserves_local_024_recovery_and_continues() {
    let fixture = Fixture::new();
    let q1 = rolling_local_024(&fixture, false);
    let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    let active = activation::read_active_record(request.installation_root(), None).unwrap();
    let live_data = request.data_root.join(STATE);
    fs::write(&live_data, NEW).unwrap();
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    assert!(offer.preserves_local_023_to_024_recovery && !offer.removes_p17_recovery);
    assert_eq!(offer.backup_session, q1.request.journal_path().parent().unwrap());
    assert_eq!(offer.inactive_slot.as_ref(), Some(&q1.request.program_root));
    let archived = offer.preserved_program_path().unwrap();
    assert_eq!(archived, offer.backup_session.join("old-program/.r").join(q1.request.program_root.file_name().unwrap()));
    let controls = protected_controls(&offer.backup_session);
    assert_eq!(crate::automatic_backup::cleanup_payloads(&q1.request).unwrap_err(), "maintenance.p17_cold_backup_must_be_retained");
    let bad = BackupRetentionApproval { confirmation_sha256: &"f".repeat(64), waive_p17_recovery: false };
    assert_eq!(activate_inert(&request).unwrap_err(), "maintenance.retention_confirmation_required");
    assert_eq!(activate_retention_inert(&request, Some(bad), inert_inspection).unwrap_err(), "maintenance.retention_approval_changed");
    assert_eq!(activate_retention_inert(&request, Some(fixture_approval(&offer, true)), inert_inspection).unwrap_err(),
        "maintenance.retention_p17_waiver_unexpected");
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), active);
    assert!(!request.journal_path().exists() && !request.data_root.join(PENDING_FILE).exists() && !archived.exists());
    assert_eq!(protected_controls(&offer.backup_session), controls);

    let updated = rolling_apply(&fixture, &request, Some(fixture_approval(&offer, false)), |_| Ok(()), remove_pending_update).unwrap();
    assert_eq!(updated.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(prior_backup_retirement(&updated), (PriorBackupRetirement::RetainedProtected, None));
    assert_two_live_slots(&request);
    assert!(!q1.request.program_root.exists() && !request.data_root.join(PENDING_FILE).exists());
    assert_eq!(fs::read(archived.join("yichen.exe")).unwrap(), b"previous");
    assert_eq!(activation::resolve_startup(&archived.join("yichen.exe"), Some(&request.data_root)).unwrap_err(),
        "maintenance.activation_descriptor_required");
    assert_eq!(fs::read(offer.backup_session.join("old-data").join(STATE)).unwrap(), OLD);
    assert_eq!(fs::read(request.journal_path().with_file_name("old-data").join(STATE)).unwrap(), NEW);
    assert_eq!(fs::read(&live_data).unwrap(), NEW);
    assert_eq!(protected_controls(&offer.backup_session), controls);

    let mut prior = updated;
    for (name, version, id) in [("release-0217", "0.2.17", '7'), ("release-0218", "0.2.18", '8')] {
        let next = rolling_request(&fixture, name, version, id);
        let next_offer = inspect_request(&next).unwrap().retention_offer.unwrap();
        assert_eq!(next_offer.backup_session, prior.request.journal_path().parent().unwrap());
        assert!(!next_offer.preserves_local_023_to_024_recovery && !next_offer.removes_p17_recovery);
        assert_eq!(activate_retention_inert(&next, Some(fixture_approval(&offer, false)), inert_inspection).unwrap_err(),
            "maintenance.retention_approval_changed");
        prior = rolling_apply(&fixture, &next, Some(fixture_approval(&next_offer, false)), |_| Ok(()), remove_pending_update).unwrap();
        assert_eq!(prior_backup_retirement(&prior), (PriorBackupRetirement::Retired, None));
        assert!(!next_offer.backup_session.join("old-data").exists());
        assert_two_live_slots(&next);
    }
    assert_eq!(fs::read(&live_data).unwrap(), NEW);
    assert_eq!(fs::read(archived.join("yichen.exe")).unwrap(), b"previous");
    assert_eq!(fs::read(offer.backup_session.join("old-data").join(STATE)).unwrap(), OLD);
    assert_eq!(protected_controls(&offer.backup_session), controls);
    assert_eq!(fs::read(request.installation_root().join("resource-data/sample")).unwrap(), b"external owner data");
}

#[test]
fn internal_rolling_upgrade_reserves_candidate_before_parking_the_previous_slot() {
    let fixture = Fixture::new();
    let prior = rolling_local_024(&fixture, false);
    let mut request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    let active = activation::read_active_release(request.installation_root()).unwrap();
    let source = PortableRelease::read(&request.program_root).unwrap().build_id.unwrap();
    let mut archive = fixture_archive(&fixture, &request.candidate_root);
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let approval = Some(fixture_approval(&offer, false));
    let controls = protected_controls(&offer.backup_session);
    let unknown = request.journal_path().with_file_name("retention-candidate.next.json");
    let failure = apply_update_with_approval(&request, approval, Duration::ZERO, UpdateEntry::Generic,
        |path, journal, timeout, format| {
            fs::write(&unknown, b"unowned staging").unwrap();
            apply_cold_with_precommit_approval(path, journal, timeout, Some(format), approval,
                Some((active.as_ref(), &source)), Some(&mut archive), PortableRelease::classify_program_only_transition,
                inert_inspection, |_| Ok(()), |_| Ok(()), remove_pending_update, |_| Ok(()))
        }).unwrap_err();
    drop(archive);
    assert!(!failure.contains("rollback_incomplete"), "{failure}");
    assert_eq!(read_journal(&request.journal_path()).unwrap().phase, MaintenancePhase::Blocked);
    assert_eq!(fs::read(unknown).unwrap(), b"unowned staging");
    assert_eq!(activation::read_active_release(request.installation_root()).unwrap(), active);
    assert!(!request.data_root.join(PENDING_FILE).exists() && !offer.preserved_program_path().unwrap().exists());
    assert!(prior.request.program_root.join("yichen.exe").is_file());
    assert_eq!(protected_controls(&offer.backup_session), controls);
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
    assert_two_live_slots(&request);
    request.session_id = "a".repeat(64);
    let next = inspect_request(&request).unwrap().retention_offer.unwrap();
    let committed = rolling_apply(&fixture, &request, Some(fixture_approval(&next, false)), |_| Ok(()), remove_pending_update).unwrap();
    assert_eq!(prior_backup_retirement(&committed), (PriorBackupRetirement::RetainedProtected, None));
}

#[test]
fn internal_rolling_upgrade_recovers_after_publishing_pending_before_slot_or_selector() {
    for full in [false, true] {
        let fixture = Fixture::new();
        if full { rolling_local_024(&fixture, false); } else { rolling_base(&fixture, "0.2.4", false); }
        let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
        let active = activation::read_active_release(request.installation_root()).unwrap();
        let source = PortableRelease::read(&request.program_root).unwrap().build_id.unwrap();
        let mut archive = fixture_archive(&fixture, &request.candidate_root);
        let offer = inspect_request(&request).unwrap().retention_offer;
        assert_eq!(offer.is_some(), full);
        let approval = offer.as_ref().map(|offer| fixture_approval(offer, false));
        let restored = apply_update_with_approval(&request, approval, Duration::ZERO, UpdateEntry::Generic,
            |path, journal, timeout, format| {
                // Pause at the real reservation boundary using a fixture-owned collision.
                let session = path.parent().unwrap();
                let reserved = session.join("retention-failed-candidate");
                let collision = session.join("retention-candidate.next.json");
                fs::write(&collision, b"fixture").unwrap();
                let stopped = apply_cold_with_precommit_approval(path, journal, timeout, Some(format), approval,
                    Some((active.as_ref(), &source)), Some(&mut archive), PortableRelease::classify_program_only_transition,
                    inert_inspection, |_| Ok(()), |_| Ok(()), remove_pending_update, |_| Ok(())).unwrap_err();
                assert_eq!(stopped, "maintenance.p17_recovery_record_create_failed");
                assert_eq!(journal.phase, MaintenancePhase::BackupComplete);
                assert_eq!(fs::read(&collision).unwrap(), b"fixture");
                fs::remove_file(&collision).unwrap();
                fs::remove_dir(&reserved).unwrap();
                let pending = PendingUpdate { schema_version: 1, journal: path.to_owned(),
                    session_id: request.session_id.clone(), build_id: request.expected_build_id.clone() };
                let storage = retention::prepare_pending_storage(&request)?;
                let reservation = retention::reserve_candidate(session, journal, false, &pending, storage)?;
                let live = request.data_root.join(PENDING_FILE);
                let staged = reserved.join(live.file_name().unwrap());
                assert_eq!(fs::read(&staged).unwrap(), serde_json::to_vec_pretty(&pending).unwrap());
                assert!(!live.exists() && !live.with_extension("next.json").exists());
                save_journal(path, journal, MaintenancePhase::ReplacingProgram)?;
                reservation.publish_pending(session, journal, &pending)?;
                assert!(live.is_file() && !staged.exists());
                Err("fixture.published_before_selector".into())
            }).unwrap();
        assert_eq!(restored.phase, MaintenancePhase::RolledBack);
        assert_eq!(restored.error_code.as_deref(), Some("fixture.published_before_selector"));
        assert_eq!(activation::read_active_release(request.installation_root()).unwrap(), active);
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
        if full { assert_two_live_slots(&request); }
    }
}

#[test]
fn internal_rolling_upgrade_keeps_committed_ordinary_slots_after_cleanup_interruption() {
    for removed in [false, true] {
        let fixture = Fixture::new();
        rolling_local_024(&fixture, removed);
        let jump = rolling_request(&fixture, "release-0216", "0.2.16", '6');
        fs::write(jump.data_root.join(STATE), NEW).unwrap();
        let protected = inspect_request(&jump).unwrap().retention_offer.unwrap();
        let archived = protected.preserved_program_path().unwrap();
        let controls = protected_controls(&protected.backup_session);
        rolling_apply(&fixture, &jump, Some(fixture_approval(&protected, false)), |_| Ok(()), remove_pending_update).unwrap();

        let ordinary = rolling_request(&fixture, "release-0217", "0.2.17", '7');
        let offer = inspect_request(&ordinary).unwrap().retention_offer.unwrap();
        assert!(!offer.preserves_local_023_to_024_recovery && !offer.removes_p17_recovery);
        let err = rolling_apply(&fixture, &ordinary, Some(fixture_approval(&offer, false)), |_| Ok(()), |request| {
            if removed { remove_pending_update(request)?; }
            Err("fixture.stop_before_finish".into())
        }).unwrap_err();
        assert!(err.starts_with("maintenance.committed_pending_cleanup_failed:fixture.stop_before_finish"), "{err}");
        let path = ordinary.journal_path();
        let parked = path.with_file_name("retiring-slot").join("yichen.exe");
        let refinement = path.with_file_name("retention-result.next.json");
        if removed { fs::write(&refinement, b"{\"schema_version\":").unwrap(); }
        let pending = ordinary.data_root.join(PENDING_FILE);
        let old_data = offer.backup_session.join("old-data").join(STATE);
        assert_eq!(pending.exists(), !removed);
        let committed = if removed { read_journal(&path).unwrap() }
            else { complete_program_only_update(&path, Duration::ZERO).unwrap() };
        assert_eq!(committed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        assert!(!pending.exists());
        assert_eq!(prior_backup_retirement(&committed), (PriorBackupRetirement::RetainedWarning,
            Some("maintenance.retention_prior_cleanup_incomplete".into())));
        let parked_bytes = fs::read(&parked).unwrap();
        let next = rolling_request(&fixture, "release-0218", "0.2.18", '8');
        if removed {
            // An uncommitted refinement cannot provide a missing decision, even
            // when it happens to contain a complete and plausible JSON record.
            let primary = path.with_file_name("retention-result.json");
            let checkpoint = fs::read(&primary).unwrap();
            fs::write(&refinement, &checkpoint).unwrap();
            fs::remove_file(&primary).unwrap();
            assert_eq!(inspect_request(&next).unwrap_err(), "maintenance.retention_reconciliation_required");
            fs::write(&primary, &checkpoint).unwrap();
            fs::write(&refinement, b"{\"schema_version\":").unwrap();
        }
        let next_offer = inspect_request(&next).unwrap().retention_offer.unwrap();
        assert_eq!(next_offer.backup_session, path.parent().unwrap());
        assert!(next_offer.preserves_unresolved_cleanup);
        let isolated = next_offer.preserved_program_path().unwrap();
        let program = fs::read(ordinary.program_root.join("yichen.exe")).unwrap();
        assert_eq!(activate_inert(&next).unwrap_err(), "maintenance.retention_confirmation_required");
        if removed {
            fs::write(&refinement, b"").unwrap();
            assert_eq!(activate_retention_inert(&next, Some(fixture_approval(&next_offer, false)), inert_inspection).unwrap_err(),
                "maintenance.retention_approval_changed");
            assert!(!next.journal_path().exists() && !isolated.exists());
            fs::write(&refinement, b"{\"schema_version\":").unwrap();
        }
        let continued = rolling_apply(&fixture, &next, Some(fixture_approval(&next_offer, false)), |_| Ok(()), remove_pending_update).unwrap();
        assert_eq!(continued.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        assert_eq!(prior_backup_retirement(&continued), (PriorBackupRetirement::RetainedProtected, None));
        assert_eq!(fs::read(isolated.join("yichen.exe")).unwrap(), program);
        assert_two_live_slots(&next);
        let following = rolling_request(&fixture, "release-0219", "0.2.19", '9');
        let fresh = inspect_request(&following).unwrap().retention_offer.unwrap();
        assert!(!fresh.preserves_unresolved_cleanup && !fresh.preserves_local_023_to_024_recovery);
        assert_eq!(fresh.backup_session, next.journal_path().parent().unwrap());
        let rotated = rolling_apply(&fixture, &following, Some(fixture_approval(&fresh, false)), |_| Ok(()), remove_pending_update).unwrap();
        assert_eq!(prior_backup_retirement(&rotated), (PriorBackupRetirement::Retired, None));
        assert!(!fresh.backup_session.join("old-data").exists());
        assert_two_live_slots(&following);
        assert_eq!(fs::read(isolated.join("yichen.exe")).unwrap(), program);
        assert_eq!(fs::read(&parked).unwrap(), parked_bytes);
        if removed { assert_eq!(fs::read(&refinement).unwrap(), b"{\"schema_version\":"); }
        assert_eq!(fs::read(old_data).unwrap(), NEW);
        assert_eq!(fs::read(next.data_root.join(STATE)).unwrap(), NEW);
        assert_eq!(fs::read(archived.join("yichen.exe")).unwrap(), b"previous");
        assert_eq!(protected_controls(&protected.backup_session), controls);
        assert_eq!(fs::read(protected.backup_session.join("old-data").join(STATE)).unwrap(), OLD);
    }
}

#[test]
fn internal_rolling_upgrade_never_retires_against_a_substituted_result() {
    let fixture = Fixture::new();
    rolling_base(&fixture, "0.2.4", false);
    for (name, version, id) in [("release-025", "0.2.5", '5'), ("release-0216", "0.2.16", '6')] {
        let request = rolling_request(&fixture, name, version, id);
        rolling_apply(&fixture, &request, None, |_| Ok(()), remove_pending_update).unwrap();
    }
    let request = rolling_request(&fixture, "release-0217", "0.2.17", '7');
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let result = request.journal_path().with_file_name("retention-result.json");
    let journal = rolling_apply(&fixture, &request, Some(fixture_approval(&offer, false)), |_| Ok(()), |request| {
        remove_pending_update(request)?;
        fs::write(&result, b"foreign control").unwrap();
        Ok(())
    }).unwrap();
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(fs::read(result).unwrap(), b"foreign control");
    assert!(offer.backup_session.join("old-data").join(STATE).is_file());
    assert!(request.journal_path().with_file_name("retiring-slot").join("yichen.exe").is_file());
    let next = rolling_request(&fixture, "release-0218", "0.2.18", '8');
    assert_eq!(inspect_request(&next).unwrap_err(), "maintenance.retention_reconciliation_required");
}

#[test]
fn internal_rolling_upgrade_restores_protected_slots_after_failure() {
    let fixture = Fixture::new();
    let q1 = rolling_local_024(&fixture, true);
    let mut request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    assert_eq!(request.data_root, fixture.0.join("external-data"));
    assert!(!request.installation_root().join("data").exists());
    fs::write(request.data_root.join(STATE), NEW).unwrap();
    let old = activation::read_active_record(request.installation_root(), None).unwrap();
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let archived = offer.preserved_program_path().unwrap();
    let controls = protected_controls(&offer.backup_session);
    let original_identity = p17_recovery::directory_identity(&yichen_file_native::NativeDirectory::open_trusted(&q1.request.program_root).unwrap()).unwrap();
    let failed = rolling_apply(&fixture, &request, Some(fixture_approval(&offer, false)), |request| {
        let selected = activation::read_active_release(request.installation_root())?.unwrap();
        assert_eq!(selected.active_build_id.as_deref(), Some(request.expected_build_id.as_str()));
        assert!(archived.join("yichen.exe").is_file() && !q1.request.program_root.exists());
        assert!(request.data_root.join(PENDING_FILE).exists());
        Err("fixture.rolling_precommit_interrupted".into())
    }, remove_pending_update).unwrap();
    assert_eq!(failed.phase, MaintenancePhase::RolledBack);
    assert_eq!(failed.error_code.as_deref(), Some("fixture.rolling_precommit_interrupted"));
    assert_eq!(prior_backup_retirement(&failed), (PriorBackupRetirement::NotRequested, None));
    assert!(!archived.exists() && !request.data_root.join(PENDING_FILE).exists());
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), old);
    assert_eq!(p17_recovery::directory_identity(&yichen_file_native::NativeDirectory::open_trusted(&q1.request.program_root).unwrap()).unwrap(), original_identity);
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), NEW);
    assert_eq!(protected_controls(&offer.backup_session), controls);
    verify_snapshot(&offer.backup_session, &q1).unwrap();
    assert_two_live_slots(&request);

    request.session_id = "a".repeat(64);
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let err = rolling_apply(&fixture, &request, Some(fixture_approval(&offer, false)), |_| Ok(()),
        |_| Err("fixture.pending_cleanup_interrupted".into())).unwrap_err();
    assert!(err.starts_with("maintenance.committed_pending_cleanup_failed:fixture.pending_cleanup_interrupted"), "{err}");
    let committed = read_journal(&request.journal_path()).unwrap();
    assert_eq!(committed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(prior_backup_retirement(&committed), (PriorBackupRetirement::RetainedProtected, None));
    assert!(request.data_root.join(PENDING_FILE).exists());
    assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
    let settled = complete_program_only_update(&request.journal_path(), Duration::ZERO).unwrap();
    assert_eq!(prior_backup_retirement(&settled), (PriorBackupRetirement::RetainedProtected, None));
    assert!(settled.error_code.is_none() && !request.data_root.join(PENDING_FILE).exists());
    assert_eq!(protected_controls(&offer.backup_session), controls);
    assert!(archived.join("yichen.exe").is_file());
    let startup = activation::resolve_startup(&request.installation_root().join("yichen.exe"), None).unwrap();
    assert_eq!(startup.data_root, request.data_root);
    assert!(startup.use_explicit_data_root && !request.installation_root().join("data").exists());
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), NEW);
}

#[test]
fn internal_rolling_upgrade_rejects_unproved_protected_material() {
    let fixture = Fixture::new();
    let prior = rolling_local_024(&fixture, false);
    let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let original = activation::read_active_record(request.installation_root(), None).unwrap();
    let recovery = offer.backup_session.join(RECOVERY);
    let extra = recovery.join("preserved.json");
    fs::write(&extra, b"unresolved former recovery").unwrap();
    assert_eq!(inspect_request(&request).unwrap_err(), "maintenance.retention_prior_recovery_material_requires_preservation");
    assert!(!request.journal_path().exists());
    fs::remove_file(&extra).unwrap();

    let archive = offer.backup_session.join("old-program");
    fs::create_dir(&archive).unwrap();
    let fake = archive.join(activation::ACTIVE_RELEASE_FILE);
    fs::write(&fake, b"unexpected activation").unwrap();
    assert_eq!(inspect_request(&request).unwrap_err(), "maintenance.retention_prior_recovery_material_requires_preservation");
    assert_eq!(fs::read(&fake).unwrap(), b"unexpected activation");
    assert!(!request.journal_path().exists() && prior.request.program_root.is_dir());
    fs::remove_file(&fake).unwrap();

    let snapshot = offer.backup_session.join("old-data").join(STATE);
    let changed = vec![b'x'; OLD.len()];
    fs::write(&snapshot, &changed).unwrap();
    let failure = rolling_apply(&fixture, &request, Some(fixture_approval(&offer, false)), |_| Ok(()), remove_pending_update).unwrap_err();
    assert!(failure.starts_with("maintenance.backup_file_changed"), "{failure}");
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), original);
    assert!(prior.request.program_root.join("yichen.exe").is_file());
    assert!(!offer.preserved_program_path().unwrap().exists() && !request.data_root.join(PENDING_FILE).exists());
    assert_eq!(fs::read(snapshot).unwrap(), changed);
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
}

#[test]
fn internal_rolling_upgrade_accepts_fresh_and_a25_predecessors() {
    for from in ["fresh-024", "fresh-025", "updated-025"] {
        let fixture = Fixture::new();
        rolling_base(&fixture, if from == "fresh-025" { "0.2.5" } else { "0.2.4" }, false);
        if from == "updated-025" {
            let a25 = rolling_request(&fixture, "release-025", "0.2.5", '5');
            let prior = rolling_apply(&fixture, &a25, None, |_| Ok(()), remove_pending_update).unwrap();
            assert_eq!(prior.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        }
        let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
        assert!(inspect_request(&request).unwrap().retention_offer.is_none(), "{from}");
        let prepared = rolling_apply(&fixture, &request, None, |_| Ok(()), remove_pending_update).unwrap();
        assert_eq!(prepared.phase, MaintenancePhase::ActivatedWithoutDataMigration, "{from}");
        assert_eq!(prior_backup_retirement(&prepared), (PriorBackupRetirement::NotRequested, None));
        assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
        assert_eq!(fs::read(request.journal_path().with_file_name("old-data").join(STATE)).unwrap(), OLD);
        let startup = activation::resolve_startup(&request.installation_root().join("yichen.exe"), None).unwrap();
        assert!(startup.forward_to_active);
        assert_eq!(PortableRelease::read(&startup.resource_root).unwrap().version, "0.2.16");
    }
}

#[test]
fn internal_rolling_upgrade_rotates_full_a25_without_touching_flat_local_recovery() {
    use crate::managed::ManagedContext;
    use crate::updates::network::{self, NetworkPolicy};

    // With a flat W23 the first switch has no inactive short slot. A25 can have
    // been installed normally, unlike the W22 -> W23 -> Q1 protected full case.
    let fixture = Fixture::new();
    rolling_base(&fixture, "0.2.3", false);
    let q1 = rolling_request(&fixture, "release-024", "0.2.4", '4');
    let mut archive = fixture_archive(&fixture, &q1.candidate_root);
    let local = apply_fixture(&q1, None, Some(&mut archive)).unwrap();
    drop(archive);
    assert!(local.retains_deferred_owner_backup());
    assert!(local.activation.unwrap().candidate.previous_build_id.is_none());
    let session = q1.journal_path().parent().unwrap().to_owned();
    let preserved = flat_recovery_controls(&session);
    let live = q1.data_root.join(STATE);
    fs::write(&live, NEW).unwrap();
    let a25 = rolling_request(&fixture, "release-025", "0.2.5", '5');
    let result = rolling_apply(&fixture, &a25, None, |_| Ok(()), remove_pending_update).unwrap();
    assert_eq!(result.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_two_live_slots(&a25);

    let policy = NetworkPolicy::Manual { proxy_url: "http://127.0.0.1:18080".into() };
    for (name, version, id) in [("release-0216", "0.2.16", '6'), ("release-0217", "0.2.17", '7')] {
        let next = rolling_request(&fixture, name, version, id);
        let offer = inspect_request(&next).unwrap().retention_offer.unwrap();
        assert_ne!(offer.backup_session, session);
        assert!(!offer.preserves_local_023_to_024_recovery && !offer.removes_p17_recovery);
        let inactive = offer.inactive_slot.as_ref().unwrap();
        let identity = activation::read_active_record(next.installation_root(), None).unwrap();
        assert_eq!(activate_inert(&next).unwrap_err(), "maintenance.retention_confirmation_required");
        assert_eq!(activation::read_active_record(next.installation_root(), None).unwrap(), identity);
        assert!(inactive.is_dir() && !next.journal_path().exists() && !next.data_root.join(PENDING_FILE).exists());
        let committed = rolling_apply(&fixture, &next, Some(fixture_approval(&offer, false)), |_| Ok(()), remove_pending_update).unwrap();
        assert_eq!(prior_backup_retirement(&committed), (PriorBackupRetirement::Retired, None));
        assert!(!inactive.exists());
        assert_two_live_slots(&next);
        let context = ManagedContext::open(next.installation_root()).unwrap();
        assert_eq!(context.version, version);
        assert_eq!(fs::read(&live).unwrap(), NEW);
        assert_eq!(fs::read(session.join("old-data").join(STATE)).unwrap(), OLD);
        assert_eq!(flat_recovery_controls(&session), preserved);
        assert_eq!(fs::read(next.installation_root().join("resource-data/sample")).unwrap(), b"external owner data");
        if id == '6' {
            let writer = crate::DataWriterLease::acquire(&next.data_root).unwrap();
            network::set(&context, &writer, network::get(&context).unwrap(), policy.clone()).unwrap();
        } else {
            assert!(network::get(&context).unwrap() == policy);
            let current = next.data_root.join("update-network-v1.json");
            assert_eq!(fs::read(next.journal_path().with_file_name("old-data").join("update-network-v1.json")).unwrap(),
                fs::read(current).unwrap());
        }
    }
}
