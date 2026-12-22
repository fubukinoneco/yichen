//! Literal precursor versions, one identical full Setup, and no issuer state at upgrade time.
use super::*;
use crate::managed::ManagedContext;

#[test]
fn internal_rolling_setup_q1_direct_to_026_without_a25() {
    let fresh = direct_setup(&["0.2.4"]);
    assert_eq!(direct_setup_at_root(&["0.2.4"], true), fresh);
    assert_eq!(direct_setup(&["0.2.3", "0.2.4"]), fresh);
    with_protected_026_setup(None, false, |scene| {
        assert_eq!(scene.request.expected_build_id, fresh);
        let (journal, parked) = scene.commit();
        assert!(parked.is_dir());
        verify_direct(&journal, "0.2.4");
    });
}

#[test]
fn internal_rolling_setup_a07_root_retires_022_then_q1_direct_to_026() {
    handed_off_q1_direct(false);
}

#[test]
fn internal_rolling_setup_q1_retains_022_warning_and_023_recovery_together() {
    handed_off_q1_direct(true);
}

#[test]
fn internal_rolling_setup_q1_warning_never_waives_recovery_helper_verification() {
    with_protected_026_setup(None, true, |scene| {
        let request = &scene.request;
        let pointer = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
        let (staging, assets, digest, proof) = scene.media();
        let offer = inspect_installer_request(request, proof).unwrap().retention_offer.unwrap();
        let backup = &offer.backup_session;
        let warning = fs::read(backup.join("retention-result.json")).unwrap();
        let helper = backup.join(RECOVERY).join("yichen-updater.exe");
        let mut bytes = fs::read(&helper).unwrap();
        bytes[0] ^= 1;
        fs::write(&helper, &bytes).unwrap();
        let mut archive = open_installer_archive(staging, assets, digest).unwrap();
        let error = apply_installer_update_with_approval(request, Some(&pointer.0),
            pointer.0.active_build_id.as_deref().unwrap(), Some(proof), Some(fixture_approval(&offer, false)),
            Duration::ZERO, Some(&mut archive), inspect_delayed_owner, |_| Ok(()), |_| panic!("corrupt recovery helper"))
            .unwrap_err();
        assert!(error.starts_with("maintenance.local_023_to_024_recovery_helper_unproved"), "{error}");
        assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap().unwrap(), pointer);
        assert_eq!(fs::read(backup.join("retention-result.json")).unwrap(), warning);
        assert_eq!(fs::read(helper).unwrap(), bytes);
        assert!(!offer.preserved_program_path().unwrap().exists() && !request.data_root.join(PENDING_FILE).exists());
        assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), NEW);
        assert_eq!(fs::read(backup.join("old-data").join(STATE)).unwrap(), OLD);
        assert_two_live_slots(request);
    });
}

fn handed_off_q1_direct(interrupted_cleanup: bool) {
    use crate::manifest::{A07_BUILD_ID, A07_MANIFEST_SHA256};
    with_q1_history(None, Q1Root::HandedOffA07, interrupted_cleanup, |scene| {
        let root = scene.request.installation_root();
        let pointer = activation::read_active_record(root, None).unwrap().unwrap();
        let (active, _) = &pointer;
        assert_eq!(active.base_build_id, A07_BUILD_ID);
        assert_eq!(active, &scene.q1.activation.as_ref().unwrap().candidate);
        let expected = if interrupted_cleanup { (PriorBackupRetirement::RetainedWarning,
            Some("maintenance.retention_prior_cleanup_incomplete".into())) } else { (PriorBackupRetirement::Retired, None) };
        assert_eq!(prior_backup_retirement(&scene.q1), expected);
        let session = scene.q1.request.journal_path().parent().unwrap().to_owned();
        let protected = || {
            let mut controls = protected_controls(&session);
            for name in ["retention-intent.json", "retention-result.json", "retention-candidate.json"] {
                controls.push(fs::read(session.join(name)).unwrap());
            }
            if interrupted_cleanup {
                controls.push(fs::read(session.join("retiring-slot/yichen.exe")).unwrap());
                let older = &scene.q1.activation.as_ref().unwrap().previous.session_id;
                controls.push(fs::read(scene.request.backup_root.join(format!("u-{older}/old-data")).join(STATE)).unwrap());
            }
            controls
        };
        let original = protected();
        let (staging, assets, digest, proof) = scene.media();
        let offer = inspect_installer_request(&scene.request, proof).unwrap().retention_offer.unwrap();
        assert!(offer.preserves_local_023_to_024_recovery && !offer.removes_p17_recovery);
        assert_eq!(offer.preserves_unresolved_cleanup, interrupted_cleanup);
        assert_eq!(offer.backup_session, session);
        assert_eq!(offer.inactive_slot.as_ref(), Some(&scene.q1.request.program_root));
        let mut archive = open_installer_archive(staging, assets, digest).unwrap();
        let source = active.active_build_id.as_deref().unwrap();
        let rejected = apply_installer_update_with_approval(&scene.request, Some(active), source, Some(proof),
            None, Duration::ZERO, Some(&mut archive), inspect_delayed_owner, |_| Ok(()), |_| panic!("no consent"));
        assert_eq!(rejected.unwrap_err(), "maintenance.retention_confirmation_required");
        drop(archive);
        if interrupted_cleanup {
            let warning = session.join("retention-result.json");
            let bytes = fs::read(&warning).unwrap();
            let mut changed = bytes.clone();
            changed.push(b'\n');
            fs::write(&warning, changed).unwrap();
            let mut archive = open_installer_archive(staging, assets, digest).unwrap();
            let stale = apply_installer_update_with_approval(&scene.request, Some(active), source, Some(proof),
                Some(fixture_approval(&offer, false)), Duration::ZERO, Some(&mut archive), inspect_delayed_owner,
                |_| panic!("stale approval"), |_| panic!("stale approval"));
            assert_eq!(stale.unwrap_err(), "maintenance.retention_approval_changed");
            fs::write(&warning, bytes).unwrap();
        }
        assert_eq!(activation::read_active_record(root, None).unwrap().unwrap(), pointer);
        assert!(!scene.request.journal_path().exists());
        assert_eq!(protected(), original);
        let (journal, parked) = scene.commit();
        verify_direct(&journal, "0.2.4");
        let selected = activation::read_active_release(root).unwrap().unwrap();
        assert_eq!(selected.base_build_id, A07_BUILD_ID);
        assert_eq!(selected.previous_build_id, active.active_build_id);
        assert_eq!(sha256_file(&root.join(RELEASE_MANIFEST)).unwrap(), A07_MANIFEST_SHA256);
        assert_eq!(fs::read(root.join("yichen.exe")).unwrap(), b"inert handoff marker");
        assert_eq!(PortableRelease::read(&parked).unwrap().build_id, active.previous_build_id);
        assert_eq!(protected(), original);
        assert_eq!(fs::read(session.join("old-data").join(STATE)).unwrap(), OLD);
        if interrupted_cleanup {
            let warning = session.join("retention-result.json");
            let bytes = fs::read(&warning).unwrap();
            fs::write(&warning, b"{}").unwrap();
            assert_eq!(prior_backup_retirement(&journal).1.as_deref(), Some("maintenance.retention_reconciliation_required"));
            fs::write(&warning, bytes).unwrap();
            assert_eq!(prior_backup_retirement(&journal), (PriorBackupRetirement::RetainedProtected, None));
        }
    });
}

#[test]
fn internal_rolling_setup_a25_direct_to_026() {
    let fresh = direct_setup(&["0.2.5"]);
    assert_eq!(direct_setup(&["0.2.4", "0.2.5"]), fresh);
    assert_eq!(direct_setup(&["0.2.3", "0.2.4", "0.2.5"]), fresh);
}

#[test]
fn manual_backup_archive_receipts_distinguish_expired_from_current_after_026() {
    archive_backup_case(false);
}

#[test]
fn manual_backup_rejects_survivor_damage_before_the_program_certificate() {
    archive_backup_case(true);
}

fn archive_backup_case(damage_survivor: bool) {
    use crate::upgrade_backups::{self as backups, BackupProtection};
    let issuer = Fixture::new();
    let q1_root = issuer.0.join("build-q1");
    let a25_root = issuer.0.join("setup-a25/payload");
    let predecessor = historical_package(&issuer.0.join("build-w23"), "0.2.3", Vec::new(), None);
    let q1 = historical_package(&q1_root, "0.2.4", vec![predecessor.build_id.unwrap()], None);
    let a25 = historical_package(&a25_root, "0.2.5", vec![q1.build_id.clone().unwrap()], None);
    let client = Fixture::new();
    let installation = client.0.join("program");
    let data = installation.join("data");
    seed_installation(&installation, &data, &q1_root, &q1);
    let commit = |update: &MaintenanceRequest, media: &Media| {
        let selection = InstallerUpgradeSelection { installation_root: installation.clone(),
            candidate_root: update.candidate_root.clone(), backup_root: PathBuf::new() };
        crate::installer_upgrade::run_ordinary_archive_fixture(&selection, &media.staging, &media.assets,
            &media.digest, |request| run_setup(request, media, None))
    };
    let old = request(&installation, &a25_root, &a25);
    let first = commit(&old, &verify_setup(&old));
    fs::write(data.join(STATE), NEW).unwrap();
    if damage_survivor {
        let path = ManagedContext::open(&installation).unwrap().resource_root.join("900-kept.bin");
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 1;
        fs::write(path, bytes).unwrap();
    }
    let target = client.0.join("setup-026/payload");
    with_only_setup_026(issuer, &installation, &target, &q1, &a25, None, |request, media| {
        let latest = commit(&request, &media);
        verify_direct(&latest, "0.2.5");
        let context = ManagedContext::open(&installation).unwrap();
        let catalog = backups::list(&context).unwrap();
        assert_eq!(catalog.rows.len(), 2);
        assert_eq!(catalog.rows.iter().filter(|row| row.backup_id.is_some()).count(), 1, "{catalog:?}");
        let older = catalog.rows.iter().find(|row| row.version.as_deref() == Some("0.2.4")).unwrap();
        assert_eq!(older.protection, BackupProtection::Deletable);
        let preview = backups::preview(&context, older.backup_id.as_ref().unwrap());
        if damage_survivor {
            assert!(matches!(preview, Err(ref code) if code == "maintenance.backup_delete_evidence_changed"));
            assert!(first.request.journal_path().with_file_name("old-data").is_dir());
            assert!(!first.request.journal_path().with_file_name("manual-backup-removal").exists());
            return;
        }
        let preview = preview.unwrap();
        let writer = crate::DataWriterLease::acquire(&context.data_root).unwrap();
        backups::delete(&context, &writer, preview.permit, || Ok(())).unwrap();
        assert!(!first.request.journal_path().with_file_name("old-data").exists());
        assert!(first.request.journal_path().with_file_name("installer-result.json").is_file());
        assert_eq!(fs::read(latest.request.journal_path().with_file_name("old-data").join(STATE)).unwrap(), NEW);
        assert_eq!(fs::read(data.join(STATE)).unwrap(), NEW);
    });
}

fn direct_setup(history: &[&str]) -> String {
    direct_setup_at_root(history, false)
}

fn direct_setup_at_root(history: &[&str], protected_root: bool) -> String {
    let issuer = Fixture::new();
    let w23_root = issuer.0.join("build-w23");
    let q1_root = issuer.0.join("build-q1");
    let a25_root = issuer.0.join("setup-a25/payload");
    let base = historical_package(&issuer.0.join("base-build"), "0.2.2", Vec::new(), None);
    let w23 = historical_package(&w23_root, "0.2.3", vec![base.build_id.unwrap()], None);
    let q1 = historical_package(&q1_root, "0.2.4", vec![w23.build_id.clone().unwrap()], None);
    let a25 = historical_package(&a25_root, "0.2.5", vec![q1.build_id.clone().unwrap()], None);

    let client = Fixture::new();
    let installation = client.0.join("program");
    let data = installation.join("data");
    if protected_root {
        // Q1 Setup can leave a protected root with inheritable ACEs but no
        // auto-inheritance bit. Its ordinary children must not acquire that bit.
        let root = tree::create_private_copy_target(&installation).unwrap();
        root.verify_for_inheritance().unwrap();
    }
    let (base, release) = match history[0] {
        "0.2.3" => (&w23_root, &w23),
        "0.2.4" => (&q1_root, &q1),
        "0.2.5" => (&a25_root, &a25),
        _ => unreachable!(),
    };
    seed_installation(&installation, &data, base, release);
    let mut protected = None;
    for step in &history[1..] {
        match *step {
            "0.2.4" => {
                let old = historical_q1(&issuer, &installation, &q1_root, &q1, false);
                crate::automatic_backup::verify_retained_session(&old.request).unwrap();
                let session = old.request.journal_path().parent().unwrap().to_owned();
                protected = Some((flat_recovery_controls(&session), session, old.request));
            }
            "0.2.5" => {
                let update = request(&installation, &a25_root, &a25);
                run_setup(&update, &verify_setup(&update), None);
            }
            _ => unreachable!(),
        }
    }
    let source = *history.last().unwrap();
    let current = ManagedContext::open(&installation).unwrap();
    assert_eq!(current.version, source);
    let slots = installation.join(activation::SHORT_RELEASES_DIRECTORY);
    if history.len() == 1 {
        assert!(!slots.exists());
    } else {
        assert_eq!(fs::read_dir(&slots).unwrap().count(), history.len() - 1);
    }
    fs::write(data.join(STATE), NEW).unwrap();
    let target = client.0.join("setup-026/payload");
    with_only_setup_026(issuer, &installation, &target, &q1, &a25, None, |request, media| {
        let preview = inspect_installer_request(&request, &media.proof).unwrap();
        assert_eq!(preview.current_release.version, source);
        assert_eq!(preview.candidate_release.version, "0.2.6");
        assert_eq!(preview.retention_offer.is_some(), history.len() == 3);
        let approval = preview.retention_offer.as_ref().map(|offer| {
            assert!(!offer.preserves_local_023_to_024_recovery && !offer.removes_p17_recovery);
            assert_ne!(offer.backup_session, protected.as_ref().unwrap().1);
            fixture_approval(offer, false)
        });
        let journal = run_setup(&request, &media, approval);
        verify_direct(&journal, source);
        let active = activation::read_active_release(&installation).unwrap().unwrap();
        assert_eq!(active.previous_build_id, (history.len() > 1).then_some(current.build_id));
        if protected_root {
            assert_eq!(fs::read_dir(&slots).unwrap().count(), 1);
            assert!(!data.join("maintenance-control-staging").exists());
            assert!(!data.join(PENDING_FILE).with_extension("next.json").exists());
            assert!(!installation.join("active-release.next.json").exists());
        }
        if let Some((before, session, previous)) = protected {
            crate::automatic_backup::verify_retained_session(&previous).unwrap();
            assert_eq!(flat_recovery_controls(&session), before);
            assert_eq!(fs::read(session.join("old-data").join(STATE)).unwrap(), OLD);
        }
        request.expected_build_id
    })
}

fn verify_direct(journal: &MaintenanceJournal, source: &str) {
    assert_eq!(journal.previous_version, source);
    assert_eq!(journal.candidate_version, "0.2.6");
    let request = &journal.request;
    let root = request.installation_root();
    let installed = ManagedContext::open(root).unwrap();
    let startup = activation::resolve_startup(&root.join("yichen.exe"), None).unwrap();
    assert!(startup.forward_to_active);
    assert_eq!(startup.resource_root, installed.resource_root);
    assert_eq!(startup.data_root, request.data_root);
    assert_eq!(installed.version, "0.2.6");
    assert_eq!(installed.build_id, request.expected_build_id);
    let executable = startup.resource_root.join("yichen.exe");
    let child = activation::resolve_startup(&executable, Some(&startup.data_root)).unwrap();
    assert!(!child.forward_to_active);
    assert_eq!(child.committed_upgrade().unwrap().session_id, request.session_id);
    child.verify_running_upgrade_executable(&executable).unwrap();
    crate::automatic_backup::verify_retained_session(request).unwrap();
    assert_eq!(fs::read(request.journal_path().with_file_name("old-data").join(STATE)).unwrap(), NEW);
    assert_eq!(fs::read(installed.data_root.join(STATE)).unwrap(), NEW);
    assert_eq!(fs::read(root.join("resource-data/sample")).unwrap(), b"external owner data");
    assert!(!request.data_root.join(PENDING_FILE).exists());
}
