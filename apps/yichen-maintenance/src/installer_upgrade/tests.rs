use super::*;
use crate::{ActivationReceipt, ProgramOnlyValidation};
use std::fs;

fn automatic_fixture(flat: bool) -> Fixture {
    let mut fixture = if flat { Fixture::flat() } else { Fixture::new() };
    fixture.selection.backup_root = PathBuf::new();
    fixture
}

fn execute_automatic(fixture: &Fixture, launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> InstallerUpgradeResult {
    execute_with(fixture.prepared(), Duration::ZERO, |request, expected, current, timeout| {
        crate::transaction::apply_installer_update_with(request, expected, current, timeout,
            |_, _, _| Ok(serde_json::json!({"read_only":true,"schema_version":1,"supported":true})), |_| Ok(()), launch)
    })
}

#[test]
fn automatic_backup_preview_is_read_only_and_only_the_verified_namespace_is_excluded() {
    for flat in [true, false] {
        let fixture = automatic_fixture(flat);
        let plan = fixture.plan();
        assert_eq!(plan.backup_mode, InstallerBackupMode::InstallationTemporary);
        assert_eq!(plan.backup_root, plan.installation_root.join(crate::automatic_backup::DIRECTORY));
        assert!(!plan.backup_root.exists(), "preview must not create automatic backup material");
        fs::create_dir(&plan.backup_root).unwrap();
        fs::write(plan.backup_root.join("user-file.txt"), b"not an owned backup").unwrap();
        assert!(preview_with_executable(&fixture.selection, &fixture.helper()).is_err());
        assert_eq!(fs::read(plan.backup_root.join("user-file.txt")).unwrap(), b"not an owned backup");
    }
}

#[test]
fn automatic_backup_flat_and_managed_commit_remove_only_owned_payloads_and_keep_logs() {
    for flat in [true, false] {
        let fixture = automatic_fixture(flat);
        let data = fixture.plan().data_root;
        let owner = data.join("automatic-owner-sentinel.bin");
        fs::write(&owner, b"synthetic unchanged owner bytes").unwrap();
        let deep = data.join("owned-long-path-0001").join("owned-long-path-0002")
            .join("owned-long-path-0003").join("owned-long-path-0004").join("owned-long-path-0005")
            .join("owned-long-path-0006").join("owned-long-path-0007").join("owned-long-path-0008");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("preserved.bin"), b"long-path owner bytes").unwrap();
        let before = fs::read(&owner).unwrap();
        let report = execute_automatic(&fixture, |_| Ok(()));
        assert_eq!(report.outcome, InstallerUpgradeOutcome::Committed, "{:?}", report.error);
        assert_eq!(report.backup_cleanup, "cleaned");
        assert_eq!(report.recovery_status, "committed");
        assert!(report.application_started);
        let receipt = report.retained_result_path.as_ref().unwrap();
        let retained: InstallerUpgradeResult = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
        assert_eq!(retained.backup_cleanup, "cleaned");
        let session = receipt.parent().unwrap();
        assert!(session.join("maintenance-journal.json").exists());
        for label in ["new-program", "old-program", "old-data"] { assert!(!session.join(label).exists()); }
        for name in ["owned-new-program.json", "owned-old-program.json", "owned-old-data.json", "backup-inventory.json"] {
            assert!(!session.join(name).exists(), "large per-file recovery indexes are not small terminal logs");
        }
        assert_eq!(fs::read(&owner).unwrap(), before);
        assert_eq!(fs::read(deep.join("preserved.bin")).unwrap(), b"long-path owner bytes");
        PortableRelease::read(&fixture.selection.installation_root).unwrap()
            .verify_installed_program(&fixture.selection.installation_root).unwrap();
    }
}

#[test]
fn automatic_backup_unknown_or_replaced_entry_is_retained_with_committed_warning() {
    for change in ["file", "replaced", "session"] {
        let fixture = automatic_fixture(true);
        let report = execute_automatic(&fixture, |request| {
            let data = request.journal_path().parent().unwrap().join("old-data");
            if change == "replaced" {
                let path = data.join("unknown-owner.bin");
                let bytes = fs::read(&path).unwrap(); fs::remove_file(&path).unwrap(); fs::write(path, bytes).unwrap();
            } else if change == "session" {
                fs::write(request.journal_path().parent().unwrap().join("user-owned-note.bin"), b"unknown session entry must survive").unwrap();
            } else { fs::write(data.join("new-user-entry.txt"), b"must not delete unknown entries").unwrap(); }
            Ok(())
        });
        assert_eq!(report.outcome, InstallerUpgradeOutcome::CommittedWarning);
        assert_eq!(report.backup_cleanup, "cleanup_failed");
        assert_eq!(report.recovery_status, "committed");
        assert!(report.application_started);
        let session = report.retained_result_path.unwrap().parent().unwrap().to_path_buf();
        assert!(session.join("old-data").exists());
        assert!(session.join("old-program").exists(), "all allowlists must validate before the first delete");
        assert!(!fixture.root.join("program/data/new-user-entry.txt").exists());
    }
}

#[test]
fn automatic_backup_launch_failure_is_committed_not_rolled_back_and_retains_material() {
    let fixture = automatic_fixture(true);
    let report = execute_automatic(&fixture, |_| Err("maintenance.new_app_launch_failed".into()));
    assert_eq!(report.outcome, InstallerUpgradeOutcome::CommittedWarning);
    assert_eq!(report.error_code.as_deref(), Some("maintenance.committed_launch_failed"));
    assert!(!report.application_started);
    assert_eq!(report.backup_cleanup, "retained");
    assert_eq!(report.recovery_status, "committed");
    assert!(report.retained_result_path.unwrap().parent().unwrap().join("old-data").exists());
}

#[test]
fn automatic_backup_cold_refusal_never_stops_the_writer_or_claims_rollback() {
    let fixture = automatic_fixture(true);
    let prepared = fixture.prepared();
    let _writer = crate::DataWriterLease::acquire(&prepared.request.data_root).unwrap();
    let report = execute_installer_upgrade(prepared, Duration::ZERO);
    assert_eq!(report.outcome, InstallerUpgradeOutcome::Blocked);
    assert_eq!(report.recovery_status, "original_not_replaced");
    assert_eq!(report.backup_cleanup, "retained");
    assert!(report.retained_result_path.as_ref().is_some_and(|path| path.exists()));
    assert!(activation::read_active_release(&fixture.selection.installation_root).unwrap().is_none());
}

#[test]
fn automatic_backup_incomplete_pending_cleanup_never_reports_completed_rollback() {
    let fixture = Fixture::new();
    let data = fixture.plan().data_root;
    let result = classified_with_pending(&fixture, MaintenancePhase::RolledBack,
        Some("maintenance.pending_cleanup_failed"), true);
    assert_eq!(result.outcome, InstallerUpgradeOutcome::Uncertain);
    assert_eq!(result.recovery_status, "incomplete");
    assert_eq!(result.exit_code(), 30);
    assert!(data.join(crate::PENDING_FILE).exists());
}

#[test]
fn automatic_backup_blocked_projection_cannot_claim_original_state_for_a_retargeted_data_authority() {
    let fixture = Fixture::flat();
    let prepared = fixture.prepared();
    let report = execute_with(prepared, Duration::ZERO, |request, _, _, _| {
        let foreign = fixture.root.join("foreign-data"); fs::create_dir(&foreign).unwrap();
        activation::write_active_release(request.installation_root(), &ActiveRelease { schema_version: 1,
            installation_root: request.installation_root().to_owned(), data_root: tree::canonical_root(&foreign).unwrap(),
            base_build_id: fixture.current.clone(), active_build_id: None, previous_build_id: None, session_id: request.session_id.clone() }).unwrap();
        fs::create_dir(request.journal_path().parent().unwrap()).unwrap();
        let journal = MaintenanceJournal { schema_version: 2, request: request.clone(), phase: MaintenancePhase::Blocked,
            updated_at_ms: 1, previous_version: "0.1.0".into(), candidate_version: "0.1.0".into(), inventory_sha256: None,
            read_only_inspection: None, owner_validation: None, error_code: Some("maintenance.synthetic_block".into()),
            activation: None, program_only_validation: None, root_handoff: None };
        tree::write_json(&request.journal_path(), &journal).unwrap(); Ok(journal)
    });
    assert_eq!(report.recovery_status, "incomplete");
    assert!(!report.application_started);
}

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) selection: InstallerUpgradeSelection,
    pub(super) current: String,
}

impl Fixture {
    fn fresh_root() -> PathBuf {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let root = boundary.join(format!(
            ".installer-upgrade-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        root
    }

    pub(super) fn new() -> Self {
        let root = Self::fresh_root();
        let base = Self::package(&root.join("program"), b"inert base", Vec::new());
        let active = Self::package(
            &root.join("active"),
            b"inert current active",
            vec![base.clone()],
        );
        fs::create_dir(root.join("program/releases")).unwrap();
        fs::rename(
            root.join("active"),
            root.join("program/releases").join(&active),
        )
        .unwrap();
        fs::create_dir_all(root.join("authority/system")).unwrap();
        fs::write(
            root.join("authority/unknown-owner.bin"),
            b"synthetic owner bytes, not identity data",
        )
        .unwrap();
        fs::create_dir(root.join("backup")).unwrap();
        fs::create_dir(root.join("nsis")).unwrap();
        Self::package(
            &root.join("nsis/payload"),
            b"inert candidate",
            vec![active.clone()],
        );
        let selection = InstallerUpgradeSelection {
            installation_root: root.join("program"),
            candidate_root: root.join("nsis/payload"),
            backup_root: root.join("backup"),
        };
        let descriptor = ActiveRelease {
            schema_version: 1,
            installation_root: tree::canonical_root(&selection.installation_root).unwrap(),
            data_root: tree::canonical_root(&root.join("authority")).unwrap(),
            base_build_id: base,
            active_build_id: Some(active.clone()),
            previous_build_id: None,
            session_id: "1".repeat(64),
        };
        activation::write_active_release(&selection.installation_root, &descriptor).unwrap();
        Self {
            root,
            selection,
            current: active,
        }
    }

    pub(super) fn flat() -> Self {
        let root = Self::fresh_root();
        let current = Self::package(&root.join("program"), b"inert flat base", Vec::new());
        fs::create_dir_all(root.join("program/data/system")).unwrap();
        fs::write(root.join("program/data/unknown-owner.bin"), b"synthetic flat owner bytes").unwrap();
        fs::create_dir(root.join("program/data/empty-owner-directory")).unwrap();
        fs::create_dir(root.join("backup")).unwrap();
        Self::package(&root.join("nsis/payload"), b"inert flat candidate", vec![current.clone()]);
        Self {
            selection: InstallerUpgradeSelection {
                installation_root: root.join("program"),
                candidate_root: root.join("nsis/payload"),
                backup_root: root.join("backup"),
            },
            root,
            current,
        }
    }

    fn package(root: &Path, bytes: &[u8], from: Vec<String>) -> String {
        for member in [
            "yichen.exe",
            HELPER_PATH,
            "runtime/beichen-sidecar/beichen-sidecar.exe",
            "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
            "runtime/file-worker/yichen-file-worker.exe",
            "runtime/postgresql/bin/postgres.exe",
        ] {
            let path = root.join(member);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &serde_json::json!({
            "schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.0","platform":"windows-x86_64",
            "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate"
        })).unwrap();
        PortableRelease::seal_with_compatibility(root, "2026-10-17T00:00:00Z".into(), None, from)
            .unwrap()
            .build_id
            .unwrap()
    }

    pub(super) fn helper(&self) -> PathBuf {
        self.selection.candidate_root.join(HELPER_PATH)
    }
    pub(super) fn plan(&self) -> InstallerUpgradePlan {
        preview_with_executable(&self.selection, &self.helper()).unwrap()
    }
    fn plan_error(&self) -> String {
        preview_with_executable(&self.selection, &self.helper()).unwrap_err()
    }
    fn prepared(&self) -> PreparedInstallerUpgrade {
        prepare_with_executable(&self.selection, &self.plan(), &self.helper()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert!(self.root.starts_with(boundary));
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn selection_rejects_caller_data_session_and_person_authority() {
    let base = serde_json::json!({"installation_root":"I:/program","candidate_root":"I:/payload","backup_root":"I:/backup"});
    for forbidden in ["data_root", "session_id", "person_id", "authorized"] {
        let mut value = base.clone();
        value[forbidden] = serde_json::json!("forged");
        assert!(serde_json::from_value::<InstallerUpgradeSelection>(value).is_err());
    }
}

#[test]
fn preview_derives_the_active_resource_and_only_descriptor_data_authority() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    assert_eq!(plan.current_build_id, fixture.current);
    assert_eq!(
        plan.resource_root,
        plan.installation_root
            .join("releases")
            .join(&fixture.current)
    );
    assert_eq!(
        plan.data_root,
        tree::canonical_root(&fixture.root.join("authority")).unwrap()
    );
    assert!(!fixture.selection.installation_root.join("data").exists());
    assert!(plan.ready);
    assert_eq!(plan.installation_layout, InstallerInstallationLayout::ManagedActivation);
    assert!(plan.activation.is_some());
    assert_eq!(plan.scope, INSTALLER_UPGRADE_SCOPE);
    let prepared = fixture.prepared();
    assert_eq!(prepared.request.data_root, plan.data_root);
    assert!(crate::manifest::lower_hex(&prepared.request.session_id, 64));
    assert_eq!(
        prepared.initial_receipt().outcome,
        InstallerUpgradeOutcome::Uncertain
    );
}

#[test]
fn flat_default_preview_captures_real_absence_and_requires_explicit_finite_layout() {
    let fixture = Fixture::flat();
    let plan = fixture.plan();
    assert_eq!(plan.installation_layout, InstallerInstallationLayout::FlatDefaultData);
    assert!(plan.activation.is_none());
    assert_eq!(plan.resource_root, plan.installation_root);
    assert_eq!(plan.data_root, plan.installation_root.join("data"));
    assert_eq!(plan.current_build_id, fixture.current);
    assert!(!plan.installation_root.join(activation::ACTIVE_RELEASE_FILE).exists());
    assert!(!plan.installation_root.join(activation::RELEASES_DIRECTORY).exists());
    let wire = serde_json::to_value(&plan).unwrap();
    assert_eq!(wire["activation"], serde_json::Value::Null);
    assert_eq!(wire["installation_layout"], "flat_default_data");
    assert_eq!(serde_json::from_value::<InstallerUpgradePlan>(wire.clone()).unwrap(), plan);
    for field in ["activation", "installation_layout"] {
        let mut missing = wire.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<InstallerUpgradePlan>(missing).is_err());
    }
    let mut unknown = wire;
    unknown["installation_layout"] = serde_json::json!("external_data_from_caller");
    assert!(serde_json::from_value::<InstallerUpgradePlan>(unknown).is_err());
    let mut changed = plan.clone();
    changed.installation_layout = InstallerInstallationLayout::ManagedActivation;
    assert_eq!(
        prepare_with_executable(&fixture.selection, &changed, &fixture.helper()).err().unwrap(),
        "installer.upgrade_plan_changed"
    );
}

#[test]
fn flat_default_never_creates_missing_data_or_uses_an_environment_locator() {
    let fixture = Fixture::flat();
    let installation = tree::canonical_root(&fixture.selection.installation_root).unwrap();
    let selected = installation.join("data");
    for explicit in [std::ffi::OsStr::new(""), std::ffi::OsStr::new("I:/unknown-external-data"), selected.as_os_str()] {
        assert_eq!(
            flat_default_data_with_override(&installation, Some(explicit)).unwrap_err(),
            "installer.external_data_locator_required"
        );
    }
    assert_eq!(flat_default_data_with_override(&installation, None).unwrap(), selected);
    fs::rename(&selected, fixture.root.join("retained-default-data")).unwrap();
    assert_eq!(fixture.plan_error(), "installer.default_data_required");
    assert!(!selected.exists());
    assert!(!installation.join(activation::ACTIVE_RELEASE_FILE).exists());
}

#[test]
fn flat_default_rejects_corrupt_linked_or_leftover_activation_and_bad_data() {
    for control in [activation::RELEASES_DIRECTORY, "active-release.next.json"] {
        let fixture = Fixture::flat();
        fs::create_dir(fixture.selection.installation_root.join(control)).unwrap();
        assert_eq!(fixture.plan_error(), "maintenance.unowned_activation_material_requires_preservation");
    }
    let corrupt = Fixture::flat();
    fs::write(corrupt.selection.installation_root.join(activation::ACTIVE_RELEASE_FILE), b"{broken").unwrap();
    assert_eq!(corrupt.plan_error(), "maintenance.activation_invalid");
    let linked = Fixture::flat();
    let original = linked.root.join("backup/retained-descriptor.json");
    fs::write(&original, b"{}").unwrap();
    fs::hard_link(&original, linked.selection.installation_root.join(activation::ACTIVE_RELEASE_FILE)).unwrap();
    assert_eq!(linked.plan_error(), "maintenance.hard_link_not_supported");
    let bad_data = Fixture::flat();
    let data = bad_data.selection.installation_root.join("data");
    fs::rename(&data, bad_data.root.join("retained-default-data")).unwrap();
    fs::write(&data, b"not a directory").unwrap();
    assert_eq!(bad_data.plan_error(), "maintenance.directory_expected");
    let pending = Fixture::flat();
    fs::write(pending.selection.installation_root.join("data").join(crate::PENDING_FILE), b"{}").unwrap();
    assert_eq!(pending.plan_error(), "maintenance.pending_invalid");
}

#[test]
fn flat_default_runs_the_original_cold_backup_and_first_adoption_transaction_once() {
    use std::cell::Cell;
    let fixture = Fixture::flat();
    let prepared = fixture.prepared();
    let before = fs::read(prepared.request.data_root.join("unknown-owner.bin")).unwrap();
    let inspected = Cell::new(0);
    let dependencies = Cell::new(0);
    let launches = Cell::new(0);
    let report = execute_with(prepared, Duration::ZERO, |request, previous, current, timeout| {
        assert!(previous.is_none());
        assert_eq!(current, fixture.current);
        crate::transaction::apply_installer_update_with(request, previous, current, timeout,
            |_, _, _| {
                inspected.set(inspected.get() + 1);
                Ok(serde_json::json!({"supported":true,"read_only":true}))
            },
            |_| { dependencies.set(dependencies.get() + 1); Ok(()) },
            |_| { launches.set(launches.get() + 1); Ok(()) })
    });
    assert_eq!(report.outcome, InstallerUpgradeOutcome::Committed);
    assert_eq!(report.phase, Some(MaintenancePhase::ActivatedWithoutDataMigration));
    assert_eq!((inspected.get(), dependencies.get(), launches.get()), (1, 1, 1));
    assert!(!report.authenticated_owner_readback_performed);
    let journal = read_journal(report.journal_path.as_ref().unwrap()).unwrap();
    let receipt = journal.activation.as_ref().unwrap();
    assert_eq!(receipt.previous.base_build_id, fixture.current);
    assert_eq!(receipt.previous.active_build_id, None);
    assert_eq!(receipt.candidate.base_build_id, fixture.current);
    assert_eq!(receipt.candidate.active_build_id, report.candidate_build_id);
    assert_eq!(receipt.candidate.previous_build_id, None);
    assert_eq!(activation::read_active_release(&fixture.selection.installation_root).unwrap(), Some(receipt.candidate.clone()));
    let session = report.journal_path.as_ref().unwrap().parent().unwrap();
    assert_eq!(fs::read(session.join("old-data/unknown-owner.bin")).unwrap(), before);
    assert_eq!(fs::read(journal.request.data_root.join("unknown-owner.bin")).unwrap(), before);
    assert!(session.join("old-data/empty-owner-directory").is_dir());
    assert!(journal.request.data_root.join("empty-owner-directory").is_dir());
    assert_eq!(PortableRelease::read(&session.join("old-program")).unwrap().build_id, Some(fixture.current.clone()));
    assert_eq!(journal.inventory_sha256, Some(crate::manifest::sha256_file(&session.join("backup-inventory.json")).unwrap()));
    assert!(journal.program_only_validation.as_ref().unwrap().data_snapshot_unchanged);
    assert!(journal.owner_validation.is_none());
    assert!(!journal.request.data_root.join(crate::PENDING_FILE).exists());
}

#[test]
fn flat_default_cold_guard_rejects_new_descriptor_build_and_unresolved_material_before_owner_read() {
    use std::cell::Cell;
    for change in ["descriptor", "build", "release", "pending"] {
        let fixture = Fixture::flat();
        let prepared = fixture.prepared();
        let request = prepared.request.clone();
        let inspected = Cell::new(0);
        let launched = Cell::new(0);
        let result = crate::transaction::apply_installer_update_with(
            &request, None, &fixture.current, Duration::ZERO,
            |_, _, _| { inspected.set(inspected.get() + 1); Ok(serde_json::json!({"supported":true})) },
            |_| {
                match change {
                    "descriptor" => activation::write_active_release(request.installation_root(), &ActiveRelease {
                        schema_version: 1, installation_root: request.installation_root().to_path_buf(),
                        data_root: request.data_root.clone(), base_build_id: fixture.current.clone(),
                        active_build_id: None, previous_build_id: None, session_id: "5".repeat(64),
                    })?,
                    "build" => { Fixture::package(request.installation_root(), b"changed inert flat base", Vec::new()); }
                    "release" => fs::create_dir(request.installation_root().join(activation::RELEASES_DIRECTORY)).unwrap(),
                    "pending" => fs::write(request.data_root.join(crate::PENDING_FILE), b"{}").unwrap(),
                    _ => unreachable!(),
                }
                Ok(())
            },
            |_| { launched.set(launched.get() + 1); Ok(()) },
        );
        let error = result.unwrap_err();
        let expected = match change {
            "descriptor" | "build" => "installer.upgrade_plan_changed;",
            "release" => "maintenance.unowned_activation_material_requires_preservation;",
            "pending" => "maintenance.pending_invalid;",
            _ => unreachable!(),
        };
        assert!(error.starts_with(expected), "{change}: {error}");
        assert_eq!((inspected.get(), launched.get()), (0, 0));
        let session = request.journal_path().parent().unwrap().to_path_buf();
        assert!(!session.join("old-data").exists());
        assert!(!session.join("old-program").exists());
        assert_eq!(read_journal(&request.journal_path()).unwrap().phase, MaintenancePhase::Blocked);
    }
}

#[test]
fn flat_default_held_writer_is_not_stopped_or_adopted() {
    let fixture = Fixture::flat();
    let prepared = fixture.prepared();
    let data = prepared.request.data_root.clone();
    let _writer = crate::DataWriterLease::acquire(&data).unwrap();
    let report = execute_installer_upgrade(prepared, Duration::ZERO);
    assert_eq!(report.outcome, InstallerUpgradeOutcome::Blocked);
    assert_eq!(report.error_code.as_deref(), Some("maintenance.cold_stop_not_proved"));
    assert!(crate::DataWriterLease::acquire(&data).is_err());
    assert!(activation::read_active_release(&fixture.selection.installation_root).unwrap().is_none());
}

#[test]
fn unowned_release_slots_and_a_helper_outside_the_sealed_candidate_are_rejected() {
    let fixture = Fixture::new();
    assert_eq!(
        preview_with_executable(
            &fixture.selection,
            &fixture.selection.installation_root.join(HELPER_PATH)
        )
        .unwrap_err(),
        "installer.candidate_helper_required"
    );
    fs::remove_file(
        fixture
            .selection
            .installation_root
            .join(activation::ACTIVE_RELEASE_FILE),
    )
    .unwrap();
    assert_eq!(
        preview_with_executable(&fixture.selection, &fixture.helper()).unwrap_err(),
        "maintenance.unowned_activation_material_requires_preservation"
    );
}

#[test]
fn changed_data_or_descriptor_confirmation_is_not_retargeted() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let mut forged = plan.clone();
    forged.data_root = fixture.root.join("different-data");
    assert_eq!(
        prepare_with_executable(&fixture.selection, &forged, &fixture.helper())
            .err()
            .unwrap(),
        "installer.upgrade_plan_changed"
    );
    let mut descriptor = plan.activation.clone().unwrap();
    descriptor.session_id = "2".repeat(64);
    activation::write_active_release(&fixture.selection.installation_root, &descriptor).unwrap();
    assert_eq!(
        prepare_with_executable(&fixture.selection, &plan, &fixture.helper())
            .err()
            .unwrap(),
        "installer.upgrade_plan_changed"
    );
    fs::create_dir(fixture.root.join("new-authority")).unwrap();
    descriptor.data_root = tree::canonical_root(&fixture.root.join("new-authority")).unwrap();
    activation::write_active_release(&fixture.selection.installation_root, &descriptor).unwrap();
    assert_eq!(
        prepare_with_executable(&fixture.selection, &plan, &fixture.helper())
            .err()
            .unwrap(),
        "installer.upgrade_plan_changed"
    );
}

#[test]
fn candidate_changes_and_unapproved_exact_from_are_rejected() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    fs::write(fixture.helper(), b"different inert candidate helper").unwrap();
    PortableRelease::seal_with_compatibility(
        &fixture.selection.candidate_root,
        "2026-10-17T00:01:00Z".into(),
        None,
        vec![fixture.current.clone()],
    )
    .unwrap();
    assert_eq!(
        prepare_with_executable(&fixture.selection, &plan, &fixture.helper())
            .err()
            .unwrap(),
        "installer.upgrade_plan_changed"
    );
    PortableRelease::seal_with_compatibility(
        &fixture.selection.candidate_root,
        "2026-10-17T00:02:00Z".into(),
        None,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(
        preview_with_executable(&fixture.selection, &fixture.helper()).unwrap_err(),
        "maintenance.compatible_combination_not_approved"
    );
}

#[test]
fn pending_and_overlapping_roots_are_refused_before_preparation() {
    let fixture = Fixture::new();
    let mut selection = fixture.selection.clone();
    selection.backup_root = fixture.root.join("authority");
    assert_eq!(
        preview_with_executable(&selection, &fixture.helper()).unwrap_err(),
        "maintenance.roots_overlap"
    );
    fs::write(
        fixture.root.join("authority").join(crate::PENDING_FILE),
        b"{}",
    )
    .unwrap();
    assert_eq!(
        preview_with_executable(&fixture.selection, &fixture.helper()).unwrap_err(),
        "maintenance.pending_invalid"
    );
}

#[test]
fn live_writer_blocks_the_real_installer_transaction_without_stopping_it() {
    let fixture = Fixture::new();
    let prepared = fixture.prepared();
    let data = prepared.plan.data_root.clone();
    let before = activation::read_active_release(&prepared.plan.installation_root).unwrap();
    let writer = crate::DataWriterLease::acquire(&data).unwrap();
    let report = execute_installer_upgrade(prepared, Duration::ZERO);
    assert_eq!(report.outcome, InstallerUpgradeOutcome::Blocked);
    assert_eq!(
        report.error_code.as_deref(),
        Some("maintenance.cold_stop_not_proved")
    );
    assert_eq!(report.phase, Some(MaintenancePhase::Blocked));
    assert!(
        crate::DataWriterLease::acquire(&data).is_err(),
        "the selected writer lease was not killed or bypassed"
    );
    assert_eq!(
        activation::read_active_release(&fixture.selection.installation_root).unwrap(),
        before
    );
    drop(writer);
}

#[test]
fn real_cold_transaction_rechecks_the_complete_descriptor_before_data_inspection_or_backup() {
    use std::cell::Cell;
    let fixture = Fixture::new();
    let prepared = fixture.prepared();
    let request = prepared.request.clone();
    let expected = prepared.plan.activation.clone();
    let mut changed = expected.clone().unwrap();
    changed.session_id = "3".repeat(64);
    let data_before = fs::read(request.data_root.join("unknown-owner.bin")).unwrap();
    let inspected = Cell::new(false);
    let launched = Cell::new(false);
    let error = crate::transaction::apply_installer_update_with(
        &request,
        expected.as_ref(),
        &prepared.plan.current_build_id,
        Duration::ZERO,
        |_, _, _| {
            inspected.set(true);
            Ok(serde_json::json!({"supported":true}))
        },
        |_| {
            // This hook is inside ColdLease, after staging but before the
            // production descriptor guard. It does not execute inert payloads.
            activation::write_active_release(request.installation_root(), &changed)
        },
        |_| {
            launched.set(true);
            Ok(())
        },
    )
    .unwrap_err();
    assert!(
        error.starts_with("installer.upgrade_plan_changed;"),
        "{error}"
    );
    assert!(!inspected.get());
    assert!(!launched.get());
    let session = request.journal_path().parent().unwrap().to_path_buf();
    assert!(!session.join("old-data").exists());
    assert!(!session.join("old-program").exists());
    assert_eq!(
        read_journal(&request.journal_path()).unwrap().phase,
        MaintenancePhase::Blocked
    );
    assert_eq!(
        activation::read_active_release(request.installation_root()).unwrap(),
        Some(changed)
    );
    assert_eq!(
        fs::read(request.data_root.join("unknown-owner.bin")).unwrap(),
        data_before
    );
}

fn classified(
    fixture: &Fixture,
    phase: MaintenancePhase,
    error: Option<&str>,
) -> InstallerUpgradeResult {
    classified_with_pending(fixture, phase, error, false)
}

fn classified_with_pending(
    fixture: &Fixture,
    phase: MaintenancePhase,
    error: Option<&str>,
    pending: bool,
) -> InstallerUpgradeResult {
    let prepared = fixture.prepared();
    execute_with(prepared, Duration::ZERO, |request, previous, _, _| {
        let previous = previous.unwrap();
        let mut candidate = previous.clone();
        candidate.active_build_id = Some(request.expected_build_id.clone());
        candidate.previous_build_id = previous.active_build_id.clone();
        candidate.session_id = request.session_id.clone();
        let committed = phase == MaintenancePhase::ActivatedWithoutDataMigration;
        if committed {
            activation::write_active_release(request.installation_root(), &candidate).unwrap();
        }
        let journal = MaintenanceJournal {
            schema_version: 2,
            request: request.clone(),
            phase,
            updated_at_ms: 1,
            previous_version: "0.1.0".into(),
            candidate_version: "0.1.0".into(),
            inventory_sha256: None,
            read_only_inspection: None,
            owner_validation: None,
            error_code: error.map(str::to_owned),
            activation: Some(ActivationReceipt {
                previous: previous.clone(),
                candidate,
            }),
            program_only_validation: committed.then(|| ProgramOnlyValidation {
                scope: "whole_release_program_only_no_data_migration".into(),
                data_snapshot_unchanged: true,
                owner_contracts_unchanged: true,
                authenticated_owner_readback_performed: false,
            }),
            root_handoff: None,
        };
        fs::create_dir(request.journal_path().parent().unwrap()).unwrap();
        tree::write_json(&request.journal_path(), &journal).unwrap();
        if pending { fs::write(request.data_root.join(crate::PENDING_FILE), b"retained incomplete pending fence").unwrap(); }
        match error {
            Some(error) => Err(error.into()),
            None => Ok(journal),
        }
    })
}

#[test]
fn durable_committed_warnings_and_rollback_never_become_plain_success() {
    for error in [
        "maintenance.committed_pending_cleanup_failed:maintenance.pending_cleanup_failed",
        "maintenance.committed_launch_failed:maintenance.new_app_launch_failed",
    ] {
        let fixture = Fixture::new();
        let report = classified(
            &fixture,
            MaintenancePhase::ActivatedWithoutDataMigration,
            Some(error),
        );
        assert_eq!(report.outcome, InstallerUpgradeOutcome::CommittedWarning);
        assert_eq!(report.exit_code(), 10);
        assert_eq!(report.active_build_id, report.candidate_build_id);
        assert!(!report.authenticated_owner_readback_performed);
    }
    let fixture = Fixture::new();
    let rolled_back = classified(&fixture, MaintenancePhase::RolledBack, None);
    assert_eq!(rolled_back.outcome, InstallerUpgradeOutcome::RolledBack);
    assert_eq!(rolled_back.exit_code(), 20);
    assert_eq!(
        rolled_back.active_build_id.as_deref(),
        Some(fixture.current.as_str())
    );
}

#[test]
fn unresolved_replacement_is_uncertain_not_an_unchanged_old_version() {
    let fixture = Fixture::new();
    let result = classified(
        &fixture,
        MaintenancePhase::ReplacingProgram,
        Some("maintenance.synthetic_unresolved"),
    );
    assert_eq!(result.outcome, InstallerUpgradeOutcome::Uncertain);
    assert_eq!(result.exit_code(), 30);
    assert_eq!(result.phase, Some(MaintenancePhase::ReplacingProgram));
}
