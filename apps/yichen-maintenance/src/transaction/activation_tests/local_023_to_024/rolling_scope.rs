use super::*;
use std::os::windows::process::CommandExt;
use yichen_file_native::NativeDirectory;

fn deny_anonymous_read(path: &Path, inheritable: bool) {
    let ace = if inheritable { "*S-1-5-7:(OI)(CI)(RD)" } else { "*S-1-5-7:(RD)" };
    let icacls = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/icacls.exe");
    let output = std::process::Command::new(icacls).arg(tree::robocopy_path(path).unwrap())
        .args(["/deny", ace]).creation_flags(0x0800_0000).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn internal_rolling_upgrade_retries_a_torn_data_volume_stage_without_adopting_prior_bytes() {
    let fixture = Fixture::new();
    rolling_base(&fixture, "0.2.4", true);
    let mut request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    // Exercise the real Data-side fallback without a second physical drive.
    deny_anonymous_read(&request.data_root, true);
    let pending = request.data_root.join(PENDING_FILE);
    let root = request.data_root.join("maintenance-control-staging");
    let original = activation::read_active_record(request.installation_root(), None).unwrap();
    for (round, id) in ['7', '8'].into_iter().enumerate() {
        retention::INTERRUPT_CONTROL_WRITE.set(true);
        let failure = rolling_apply(&fixture, &request, None, |_| Ok(()), remove_pending_update).unwrap_err();
        assert!(failure.starts_with("fixture.interrupted_control_write"), "{failure}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), round + 1);
        assert!(!pending.exists() && !pending.with_extension("next.json").exists());
        assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), original);
        assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
        request.session_id = id.to_string().repeat(64);
    }
    let committed = rolling_apply(&fixture, &request, None, |_| Ok(()), remove_pending_update).unwrap();
    assert_eq!(committed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(!pending.exists() && !pending.with_extension("next.json").exists());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    for entry in fs::read_dir(&root).unwrap() {
        let member = entry.unwrap();
        let name = member.file_name();
        let digest = name.to_str().unwrap().strip_suffix(".next.json").unwrap();
        assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(fs::read(member.path()).unwrap(), b"{");
        let backup = request.journal_path().with_file_name("old-data/maintenance-control-staging").join(&name);
        assert_eq!(fs::read(backup).unwrap(), b"{");
    }
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
}

#[test]
fn internal_rolling_upgrade_refuses_substituted_data_staging_or_mismatched_security_before_writing() {
    for wrong_file in [true, false] {
        let fixture = Fixture::new();
        rolling_base(&fixture, "0.2.4", true);
        let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
        let pending = request.data_root.join(PENDING_FILE);
        let root = request.data_root.join("maintenance-control-staging");
        let original = activation::read_active_record(request.installation_root(), None).unwrap();
        if wrong_file {
            deny_anonymous_read(&request.data_root, true);
            fs::write(&root, b"foreign").unwrap();
        } else {
            deny_anonymous_read(pending.parent().unwrap(), true);
        }
        let failure = rolling_apply(&fixture, &request, None, |_| Ok(()), remove_pending_update).unwrap_err();
        if wrong_file {
            assert!(failure.starts_with("maintenance.retention_scope_invalid"), "{failure}");
            assert_eq!(fs::read(&root).unwrap(), b"foreign");
        } else {
            assert!(failure.starts_with("maintenance.release_slot_inheritance_mismatch"), "{failure}");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        }
        assert!(!pending.exists() && !pending.with_extension("next.json").exists());
        assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), original);
        assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
    }
}

#[test]
fn internal_rolling_upgrade_recovers_repeated_interruption_of_the_same_selector_restore() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new();
    let q1 = rolling_local_024(&fixture, false);
    let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let controls = protected_controls(&offer.backup_session);
    let installation = request.installation_root();
    let pointer = installation.join(activation::ACTIVE_RELEASE_FILE);
    let next = pointer.with_extension("next.json");
    let original = fs::read(&pointer).unwrap();
    let path = request.journal_path();
    let retained = path.with_file_name("failed-next-activation.json");
    let pending = request.data_root.join(PENDING_FILE);
    let mut lock = None;
    let failed = rolling_apply(&fixture, &request, Some(fixture_approval(&offer, false)), |_| {
        lock = Some(fs::OpenOptions::new().read(true).share_mode(1).open(&pointer).unwrap());
        Err("fixture.interrupted_at_commit".into())
    }, remove_pending_update).unwrap_err();
    assert!(failed.contains("rollback_incomplete=maintenance.journal_write_failed:atomic_replace:"), "{failed}");
    assert_eq!(read_journal(&path).unwrap().phase, MaintenancePhase::Restoring);
    assert_eq!(fs::read(&next).unwrap(), original);
    assert!(!retained.exists());
    let selected = fs::read(&pointer).unwrap();
    assert_ne!(selected, original);

    // Another recovery attempt hits the very same sharing violation.
    let failure = rollback_update(&path, Duration::ZERO).unwrap_err();
    assert!(failure.starts_with("maintenance.journal_write_failed:atomic_replace:"), "{failure}");
    drop(lock);
    assert!(pending.exists());
    assert_eq!(fs::read(&retained).unwrap(), original);
    assert_eq!(fs::read(&next).unwrap(), original);
    assert_eq!(fs::read(&pointer).unwrap(), selected);
    assert!(activation::resolve_startup(&installation.join("yichen.exe"), None).is_err());

    // Neither matching the candidate instead of the previous bytes nor a
    // second name for the same object is proof of a duplicate restore.
    fs::write(&next, &selected).unwrap();
    assert!(rollback_update(&path, Duration::ZERO).is_err());
    assert_eq!(fs::read(&retained).unwrap(), original);
    assert_eq!(fs::read(&next).unwrap(), selected);
    fs::write(&next, &original).unwrap();
    let alias = fixture.0.join("foreign-name");
    fs::hard_link(&next, &alias).unwrap();
    assert!(rollback_update(&path, Duration::ZERO).is_err());
    assert_eq!(fs::read(&alias).unwrap(), original);
    fs::remove_file(&alias).unwrap();
    let stream = next.with_file_name("active-release.next.json:fixture");
    fs::write(&stream, b"not a selector").unwrap();
    assert!(rollback_update(&path, Duration::ZERO).is_err());
    assert_eq!(fs::read(&stream).unwrap(), b"not a selector");
    fs::remove_file(&stream).unwrap();
    assert!(pending.exists());
    assert_eq!(fs::read(&next).unwrap(), original);
    assert_eq!(fs::read(&pointer).unwrap(), selected);
    let evidence = NativeDirectory::open_trusted(retained.parent().unwrap()).unwrap();
    let pinned = evidence.open_file(retained.file_name().unwrap(), false).unwrap();
    let stamp = pinned.snapshot().unwrap();
    let restored = rollback_update(&path, Duration::ZERO).unwrap();
    assert_eq!(restored.phase, MaintenancePhase::RolledBack);
    assert_eq!(pinned.snapshot().unwrap(), stamp);
    assert_eq!(fs::read(&retained).unwrap(), original);
    assert_eq!(fs::read(&pointer).unwrap(), original);
    assert!(!pending.exists() && !next.exists());
    assert_eq!(protected_controls(&offer.backup_session), controls);
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
    verify_snapshot(&offer.backup_session, &q1).unwrap();
    assert_two_live_slots(&request);
    assert!(activation::resolve_startup(&installation.join("yichen.exe"), None).is_ok());
}

#[test]
fn internal_rolling_upgrade_keeps_torn_restore_retries_inside_the_bound_session() {
    let fixture = Fixture::new();
    let q1 = rolling_local_024(&fixture, false);
    let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let controls = protected_controls(&offer.backup_session);
    let path = request.journal_path();
    let root = path.with_file_name("new-program");
    let pointer = request.installation_root().join(activation::ACTIVE_RELEASE_FILE);
    let previous = fs::read(&pointer).unwrap();
    let pending = request.data_root.join(PENDING_FILE);
    let interrupted = rolling_apply(&fixture, &request, Some(fixture_approval(&offer, false)), |_| {
        // A non-directory in the staging position is not permission to
        // fall back to writing an incomplete live selector.
        fs::write(&root, b"unproved").unwrap();
        Err("fixture.interrupted_before_commit".into())
    }, remove_pending_update);
    assert!(interrupted.is_err(), "a substituted stage must block publication");
    assert_eq!(read_journal(&path).unwrap().phase, MaintenancePhase::Restoring);
    assert_eq!(fs::read(&root).unwrap(), b"unproved");
    let selected = fs::read(&pointer).unwrap();
    assert_ne!(selected, previous);
    // Recreate a legitimate interrupted session stage, not a second install.
    fs::rename(&root, fixture.0.join("fixture-obstruction")).unwrap();
    fs::create_dir(&root).unwrap();
    let original = root.join("active-release.next.json");
    fs::write(&original, b"{\"partial").unwrap();
    for round in 1..=2 {
        retention::INTERRUPT_CONTROL_WRITE.set(true);
        assert_eq!(rollback_update(&path, Duration::ZERO).unwrap_err(), "fixture.interrupted_control_write");
        assert!(pending.exists());
        assert_eq!(fs::read(&pointer).unwrap(), selected);
        assert!(!pointer.with_extension("next.json").exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1 + round);
        assert_eq!(fs::read(&original).unwrap(), b"{\"partial");
    }
    assert_eq!(rollback_update(&path, Duration::ZERO).unwrap().phase, MaintenancePhase::RolledBack);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
    assert_eq!(fs::read(&original).unwrap(), b"{\"partial");
    assert_eq!(fs::read(&pointer).unwrap(), previous);
    assert!(!pending.exists() && !pointer.with_extension("next.json").exists());
    assert_eq!(protected_controls(&offer.backup_session), controls);
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
    verify_snapshot(&offer.backup_session, &q1).unwrap();
    assert_two_live_slots(&request);
}

#[test]
fn internal_rolling_upgrade_rejects_orphan_pending_stage_before_backup() {
    let fixture = Fixture::new();
    rolling_base(&fixture, "0.2.4", false);
    let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    let pending = request.data_root.join(PENDING_FILE);
    let stage = pending.with_extension("next.json");
    assert!(inspect_request(&request).unwrap().pending.is_none());
    fs::write(&stage, b"{").unwrap();
    let failure = inspect_request(&request).err();
    assert_eq!(failure.as_deref(), Some("maintenance.retention_reconciliation_required"));
    assert_eq!(activate_inert(&request).unwrap_err(), "maintenance.retention_reconciliation_required");
    assert!(!request.journal_path().parent().unwrap().exists() && !pending.exists());
    assert_eq!(fs::read(&stage).unwrap(), b"{");
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
    assert!(activation::read_active_record(request.installation_root(), None).unwrap().is_none());
}

#[test]
fn internal_rolling_upgrade_isolates_unfinished_selector_bytes_from_live_installation() {
    let fixture = Fixture::new();
    rolling_base(&fixture, "0.2.5", true);
    let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
    let installation = request.installation_root();
    let previous = activation::read_active_record(installation, None).unwrap().unwrap();
    let stage = request.journal_path().parent().unwrap().join("new-program/active-release.next.json");
    let target = installation.join(activation::ACTIVE_RELEASE_FILE);
    let result = activate_retention_inert(&request, None, |program, data, transition| {
        // Inject a partial session-only stage at the final pre-publication boundary.
        // The transaction must not replace, bless, or move those bytes.
        fs::create_dir(stage.parent().unwrap()).unwrap();
        fs::write(&stage, b"{").unwrap();
        inert_inspection(program, data, transition)
    }).unwrap();
    assert_eq!(result.phase, MaintenancePhase::RolledBack);
    assert_eq!(fs::read(&stage).unwrap(), b"{");
    assert_eq!(activation::read_active_record(installation, None).unwrap(), Some(previous));
    assert!(!target.with_extension("next.json").exists() && !request.data_root.join(PENDING_FILE).exists());
    assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
    let retry = rolling_request(&fixture, "retry-0216", "0.2.16", 'a');
    assert_eq!(activate_inert(&retry).unwrap().phase, MaintenancePhase::ActivatedWithoutDataMigration);
}

#[test]
fn internal_rolling_upgrade_uses_new_slot_inheritance_not_parent_acl_equality() {
    for inheritable in [false, true] {
        let fixture = Fixture::new();
        rolling_base(&fixture, "0.2.5", true);
        let request = rolling_request(&fixture, "release-0216", "0.2.16", '6');
        let installation = request.installation_root();
        let name = std::ffi::OsStr::new(activation::SHORT_RELEASES_DIRECTORY);
        let slots = installation.join(name);
        // Establish access before the first slot. Reapplying even a parent-only
        // ACL later can change NTFS stamps of certified children.
        fs::create_dir(&slots).unwrap();
        let parent = NativeDirectory::open_trusted(installation).unwrap();
        let prior_acl = parent.capture_child_copy_security(name, true).unwrap().dacl_fingerprint();
        // Only deny anonymous read in the fixture. icacls needs a resolvable
        // SID; the directory-only form must not affect new children.
        deny_anonymous_read(&slots, inheritable);
        let changed_acl = parent.capture_child_copy_security(name, true).unwrap().dacl_fingerprint();
        assert_ne!(changed_acl, prior_acl);

        let before = activation::read_active_record(installation, None).unwrap();
        let result = rolling_apply(&fixture, &request, None, |_| Ok(()), remove_pending_update);
        if inheritable {
            let failure = result.unwrap_err();
            assert!(failure.starts_with("maintenance.release_slot_inheritance_mismatch;"), "{failure}");
            assert_eq!(activation::read_active_record(installation, None).unwrap(), before);
            assert_eq!(fs::read_dir(&slots).unwrap().count(), 0);
        } else {
            assert_eq!(result.unwrap().phase, MaintenancePhase::ActivatedWithoutDataMigration);
            let second = rolling_request(&fixture, "release-0217", "0.2.17", '7');
            rolling_apply(&fixture, &second, None, |_| Ok(()), remove_pending_update).unwrap();
            let third = rolling_request(&fixture, "release-0218", "0.2.18", '8');
            let offer = inspect_request(&third).unwrap().retention_offer.unwrap();
            let updated = rolling_apply(&fixture, &third, Some(fixture_approval(&offer, false)),
                |_| Ok(()), remove_pending_update).unwrap();
            assert_eq!(updated.phase, MaintenancePhase::ActivatedWithoutDataMigration);
            assert_eq!(prior_backup_retirement(&updated), (PriorBackupRetirement::Retired, None));
            assert_two_live_slots(&third);
        }
        assert_eq!(parent.capture_child_copy_security(name, true).unwrap().dacl_fingerprint(), changed_acl);
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), OLD);
    }
}

#[test]
fn internal_rolling_upgrade_rereads_bound_data_before_resolving_a_changed_locator() {
    let fixture = Fixture::new();
    rolling_base(&fixture, "0.2.4", true);
    let installation = fixture.0.join("program");
    let mut selected = activation::read_active_release(&installation).unwrap().unwrap();
    assert_ne!(selected.data_root, installation.join("data"));
    let external_data = selected.data_root.clone();
    assert_eq!(activation::verify_resource_scope(&installation, &installation, &external_data).unwrap(),
        Some(selected.clone()));
    let default_data = installation.join("data");
    assert_eq!(activation::read_active_record_in_scope(&installation, Some(&default_data)).unwrap_err(),
        "installer.bound_installation_changed");

    // A pure selector change introduces an unavailable *synthetic* locator.
    // Unscoped code sees its filesystem error; a bound reread must not do so.
    selected.data_root = fixture.0.join("unavailable-other-data");
    tree::durable_write_json(&installation.join(activation::ACTIVE_RELEASE_FILE), &selected).unwrap();
    assert_ne!(activation::read_active_record(&installation, None).unwrap_err(), "maintenance.activation_scope_mismatch");
    assert_eq!(activation::read_active_record_for_data(&installation, &external_data).unwrap_err(),
        "maintenance.activation_scope_mismatch");
    assert_eq!(activation::verify_resource_scope(&installation, &installation, &external_data).unwrap_err(),
        "maintenance.activation_scope_mismatch");
    assert_eq!(activation::read_active_record_in_scope(&installation, Some(&default_data)).unwrap_err(),
        "installer.bound_installation_changed");
    assert!(!default_data.exists() && !selected.data_root.exists());
    assert_eq!(fs::read(external_data.join(STATE)).unwrap(), OLD);
}
