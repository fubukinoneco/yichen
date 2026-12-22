use super::super::tests::Fixture;
use super::*;

#[test]
fn automatic_backup_cli_omits_external_selection_and_progress_never_aliases_outputs() {
    let mut values = args("installer-preview");
    let index = values.iter().position(|value| value == "--backup-root").unwrap();
    values.drain(index..index + 2);
    let parsed = parse(&values).unwrap();
    assert!(parsed.selection.backup_root.as_os_str().is_empty());
    values.extend([OsString::from("--progress-output"), OsString::from("I:/control/progress.ini")]);
    assert_eq!(parse(&values).unwrap().progress, Some(PathBuf::from("I:/control/progress.ini")));
    let path = PathBuf::from("I:/control/result.json");
    assert!(unique_outputs(&[&path, &path]).is_err());
}

#[test]
fn automatic_backup_progress_is_fixed_utf16_real_phase_and_existing_file_is_not_overwritten() {
    let fixture = Fixture::flat();
    let path = fixture.selection.candidate_root.parent().unwrap().join("progress.ini");
    {
        use crate::installer_upgrade::progress;
        let _scope = progress::begin(Some(&path));
        progress::range(64, 70);
        progress::stage("backing_up");
        progress::activity("system_copy");
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 4096);
        let units = bytes.chunks_exact(2).map(|part| u16::from_le_bytes([part[0], part[1]])).collect::<Vec<_>>();
        assert_eq!(units[0], 0xfeff);
        let text = String::from_utf16(&units[1..]).unwrap();
        assert!(text.contains("stage=backing_up\r\n"));
        assert!(text.contains("activity=system_copy\r\n"));
        assert!(!text.contains("files_done="), "an unobserved in-flight copy must not claim current completion counts");
        assert!(!text.contains("eta_seconds="));
        progress::work(3, 17);
        let bytes = fs::read(&path).unwrap();
        let units = bytes[2..].chunks_exact(2).map(|part| u16::from_le_bytes([part[0], part[1]])).collect::<Vec<_>>();
        let text = String::from_utf16(&units).unwrap();
        for line in ["files_done=0", "files_total=3", "files_left=3", "bytes_total=17", "estimate=64"] {
            assert!(text.lines().any(|value| value == line), "{line}");
        }
        progress::advance(3, 17);
        let bytes = fs::read(&path).unwrap();
        let units = bytes[2..].chunks_exact(2).map(|part| u16::from_le_bytes([part[0], part[1]])).collect::<Vec<_>>();
        assert!(String::from_utf16(&units).unwrap().contains("estimate=70\r\n"));
    }
    let before = fs::read(&path).unwrap();
    let _scope = crate::installer_upgrade::progress::begin(Some(&path));
    crate::installer_upgrade::progress::stage("completed");
    assert_eq!(fs::read(path).unwrap(), before);
}

fn args(command: &str) -> Vec<OsString> {
    [
        command,
        "--installation-root",
        "I:/program",
        "--candidate-root",
        "I:/payload",
        "--backup-root",
        "I:/backup",
        "--receipt",
        "I:/backup/preview.json",
        "--ui-output",
        "I:/control/ui.ini",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

#[test]
fn cli_accepts_only_the_installer_selection_not_data_session_or_request_json() {
    assert!(!parse(&args("installer-preview")).unwrap().update);
    let mut update = args("installer-update");
    assert!(parse(&update).is_err());
    update.extend([
        OsString::from("--result"),
        OsString::from("I:/backup/result.json"),
    ]);
    assert!(parse(&update).unwrap().update);
    for forbidden in [
        "--data-root",
        "--session",
        "--request",
        "--person",
        "--installation-root",
    ] {
        let mut values = args("installer-preview");
        values.extend([OsString::from(forbidden), OsString::from("I:/forged")]);
        assert!(parse(&values).is_err());
    }
}

#[test]
fn a_bound_invocation_only_restricts_the_selected_archive_and_never_grants_consent() {
    for operation in ["installer-preview", "installer-update"] {
        let mut values = args(operation);
        if operation == "installer-update" {
            values.extend([OsString::from("--result"), OsString::from("I:/control/result.json")]);
        }
        values.extend([OsString::from("--bound-installation"), OsString::from("I:/program")]);
        assert!(parse(&values).is_err());
        values.extend([OsString::from("--archive-staging-root"), OsString::from("I:/stage"),
            OsString::from("--archive-asset-root"), OsString::from("I:/assets"),
            OsString::from("--archive-descriptor-sha256"), OsString::from("b".repeat(64))]);
        assert!(parse(&values).is_err(), "cannot redirect backup");
        let index = values.iter().position(|value| value == "--backup-root").unwrap();
        values.drain(index..index + 2);
        let parsed = parse(&values).unwrap();
        assert_eq!(parsed.bound_installation.as_ref(), Some(&parsed.selection.installation_root));
        assert!(parsed.approval().unwrap().is_none());
        values[2] = OsString::from("I:/different");
        assert_eq!(parse(&values).err().as_deref(), Some("installer.bound_installation_changed"));
    }
}

#[test]
fn archive_scope_and_p17_waiver_require_complete_distinct_arguments() {
    let mut values = args("installer-update");
    values.extend([OsString::from("--result"), OsString::from("I:/control/result.json"),
        OsString::from("--archive-staging-root"), OsString::from("I:/stage")]);
    assert!(parse(&values).is_err());
    let digest = "a".repeat(64);
    values.extend([OsString::from("--archive-asset-root"), OsString::from("I:/assets"),
        OsString::from("--archive-descriptor-sha256"), OsString::from(&digest),
        OsString::from("--replace-retained-backup"), OsString::from(&digest)]);
    let parsed = parse(&values).unwrap();
    assert_eq!(parsed.archive_source.unwrap().descriptor_sha256, digest);
    assert!(!parse(&values).unwrap().approval().unwrap().unwrap().waive_p17_recovery);
    values.extend([OsString::from("--waive-p17-recovery"), OsString::from("b".repeat(64))]);
    assert_eq!(parse(&values).unwrap().approval().unwrap_err(), "maintenance.retention_approval_changed");
    *values.last_mut().unwrap() = OsString::from(digest);
    assert!(parse(&values).unwrap().approval().unwrap().unwrap().waive_p17_recovery);
}

#[test]
fn control_outputs_are_new_siblings_never_payload_data_or_backup_snapshots() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    assert!(control_path(&plan, &plan.backup_root.join("preview.json"), true).is_ok());
    assert!(
        control_path(
            &plan,
            &plan.candidate_root.parent().unwrap().join("preview.ini"),
            true
        )
        .is_ok()
    );
    let drive_root = fixture.root.ancestors().last().unwrap();
    for path in [
        fixture.root.join("receipt.json"),
        drive_root.join("receipt.json"),
        plan.installation_root.join("receipt.json"),
        plan.candidate_root.join("receipt.json"),
        plan.data_root.join("receipt.json"),
    ] {
        assert_eq!(
            control_path(&plan, &path, true).unwrap_err(),
            "installer.output_scope_invalid"
        );
    }
    let snapshot = plan.backup_root.join("yichen-upgrade-existing");
    fs::create_dir(&snapshot).unwrap();
    assert_eq!(
        control_path(&plan, &snapshot.join("receipt.json"), true).unwrap_err(),
        "installer.output_scope_invalid"
    );
    let existing = plan.backup_root.join("existing.json");
    fs::write(&existing, b"retained output").unwrap();
    assert_eq!(
        control_path(&plan, &existing, true).unwrap_err(),
        "installer.output_exists"
    );
    assert_eq!(fs::read(existing).unwrap(), b"retained output");
}

#[test]
fn silent_control_outputs_use_sibling_evidence_before_automatic_backup_exists() {
    let mut fixture = Fixture::flat();
    fixture.selection.backup_root = PathBuf::new();
    let plan = fixture.plan();
    assert_eq!(plan.backup_mode, InstallerBackupMode::InstallationTemporary);
    assert!(!plan.backup_root.exists());

    let evidence = fixture.root.join("evidence");
    fs::create_dir(&evidence).unwrap();
    let receipt = control_path(&plan, &evidence.join("preview.json"), true).unwrap();
    write_new_json(&receipt, &plan).unwrap();
    assert_eq!(control_path(&plan, &receipt, false).unwrap(), receipt);
    assert_eq!(
        control_path(&plan, &receipt, true).unwrap_err(),
        "installer.output_exists"
    );

    let result = control_path(&plan, &evidence.join("result.json"), true).unwrap();
    let started = control_path(&plan, &result.with_extension("started.json"), true).unwrap();
    unique_outputs(&[&receipt, &result, &started]).unwrap();
    assert!(!plan.backup_root.exists());
}

#[test]
fn independent_control_outputs_exclude_archive_trees_and_their_ancestors() {
    let fixture = Fixture::new();
    let mut plan = fixture.plan();
    let staging = plan.candidate_root.parent().unwrap().to_path_buf();
    let staged_files = staging.join("staged-files");
    let distribution = fixture.root.join("distribution");
    let assets = distribution.join("setup");
    let volumes = assets.join("payload");
    fs::create_dir(&staged_files).unwrap();
    fs::create_dir_all(&volumes).unwrap();
    plan.archive_source = Some(ArchiveSelection {
        staging_root: staging.clone(),
        asset_root: tree::canonical_root(&assets).unwrap(),
        descriptor_sha256: "a".repeat(64),
    });

    // The legacy NSIS control directory remains valid, not its descendants.
    assert!(control_path(&plan, &staging.join("preview.ini"), true).is_ok());
    for parent in [
        staged_files,
        distribution.clone(),
        assets,
        volumes,
        distribution.join("SETUP"),
    ] {
        assert_eq!(
            control_path(&plan, &parent.join("receipt.json"), true).unwrap_err(),
            "installer.output_scope_invalid"
        );
    }
    let evidence = distribution.join("setup-evidence");
    fs::create_dir(&evidence).unwrap();
    assert!(control_path(&plan, &evidence.join("preview.json"), true).is_ok());
}

#[test]
fn outputs_reject_case_aliases_and_started_receipt_collisions() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let result = plan.backup_root.join("result.json");
    let started = result.with_extension("started.json");
    assert!(unique_outputs(&[&result, &started]).is_ok());
    let alias = plan.backup_root.join("RESULT.JSON");
    assert_eq!(
        unique_outputs(&[&result, &alias]).unwrap_err(),
        "installer.output_paths_overlap"
    );
    assert_eq!(
        unique_outputs(&[&started, &started]).unwrap_err(),
        "installer.output_paths_overlap"
    );
}

#[test]
fn preview_input_rejects_hardlinks() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let original = plan.backup_root.join("original.json");
    let linked = plan.backup_root.join("linked.json");
    fs::write(&original, b"{}").unwrap();
    fs::hard_link(&original, &linked).unwrap();
    assert_eq!(
        control_path(&plan, &linked, false).unwrap_err(),
        "maintenance.hard_link_not_supported"
    );
}

#[test]
fn unicode_ini_is_bounded_and_cannot_inject_a_section_or_key() {
    let bytes = ini(
        "preview",
        &[("data_root", "I:/\u{6613}\u{8fb0}/[data]".into())],
    )
    .unwrap();
    assert_eq!(&bytes[..2], &[0xff, 0xfe]);
    let words = bytes[2..]
        .chunks_exact(2)
        .map(|part| u16::from_le_bytes([part[0], part[1]]))
        .collect::<Vec<_>>();
    assert!(
        String::from_utf16(&words)
            .unwrap()
            .contains("data_root=I:/\u{6613}\u{8fb0}/[data]\r\n")
    );
    for value in [
        "path\r\n[result]\r\noutcome=committed".to_owned(),
        "nul\0value".into(),
        "a".repeat(769),
    ] {
        assert_eq!(
            ini("preview", &[("data_root", value)]).unwrap_err(),
            "installer.ui_projection_invalid"
        );
    }
}

#[test]
fn preview_ini_exposes_only_the_finite_layout_and_the_real_derived_data() {
    for fixture in [Fixture::new(), Fixture::flat()] {
        let plan = fixture.plan();
        let bytes = preview_ini(&plan, ProgramOnlyTransition::SameContract).unwrap();
        let words = bytes[2..].chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>();
        let text = String::from_utf16(&words).unwrap();
        assert!(text.contains("schema_version=1\r\n"));
        assert!(text.contains(&format!("installation_layout={}\r\n", plan.installation_layout.as_str())));
        assert!(text.contains(&format!("data_root={}\r\n", plan.data_root.display())));
        assert!(text.contains("browser_data_disposition=legacy\r\n"));
        assert!(!text.contains("person_id="));
        assert!(!text.contains("session_id="));
    }
}

#[test]
fn preview_ini_distinguishes_first_switch_from_retention_for_either_backup_format() {
    let fixture = Fixture::new();
    let mut plan = fixture.plan();
    for format in [BackupFormat::DataOnlyV2, BackupFormat::FullTreeV1] {
        plan.backup_format = format;
        for (transition, disposition) in [
            (ProgramOnlyTransition::ReviewedBrowserModuleV2, "first_switch_v2"),
            (ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward, "first_switch_v2_owner_forward"),
            (ProgramOnlyTransition::SameBrowserModuleV2Contract, "retain_v2"),
        ] {
            let bytes = preview_ini(&plan, transition).unwrap();
            let words = bytes[2..].chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>();
            let text = String::from_utf16(&words).unwrap();
            assert!(text.contains(&format!("browser_data_disposition={disposition}\r\n")));
        }
    }
    let receipt = serde_json::to_value(&plan).unwrap();
    assert!(receipt.get("browser_data_disposition").is_none());
}

#[test]
fn protected_retention_ini_keeps_ordinary_backup_transport_compatible() {
    let fixture = Fixture::new();
    let mut plan = fixture.plan();
    let offer = BackupRetentionOffer { backup_session: plan.backup_root.join("older"), backup_version: "0.2.3".into(),
        backup_build_id: "b".repeat(64), inactive_slot: Some(plan.installation_root.join(".r").join("b".repeat(16))),
        removes_p17_recovery: false, preserves_local_023_to_024_recovery: false, preserves_unresolved_cleanup: false,
        confirmation_sha256: "d".repeat(64) };
    let decode = |bytes: Vec<u8>| String::from_utf16(&bytes[2..].chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>()).unwrap();
    assert!(serde_json::to_value(&offer).unwrap().get("preserves_local_023_to_024_recovery").is_none());
    assert!(serde_json::to_value(&offer).unwrap().get("preserves_unresolved_cleanup").is_none());
    let path = offer.backup_session.join("old-program").join(".r").join("b".repeat(16));
    plan.retention_offer = Some(offer);
    for (local, warning) in [(false, false), (true, false), (false, true), (true, true)] {
        let offer = plan.retention_offer.as_mut().unwrap();
        offer.preserves_local_023_to_024_recovery = local;
        offer.preserves_unresolved_cleanup = warning;
        let text = decode(preview_ini(&plan, ProgramOnlyTransition::SameContract).unwrap());
        let destination = if local || warning { path.display().to_string() } else { String::new() };
        for field in [
            format!("retention_preserves_local_023_to_024_recovery={}", u8::from(local)),
            format!("retention_preserves_unresolved_cleanup={}", u8::from(warning)),
            format!("retention_preserved_program_path={destination}"),
            format!("retention_confirmation_sha256={}", "d".repeat(64)),
        ] {
            assert!(text.lines().any(|line| line == field.as_str()), "missing {field}");
        }
        assert!(text.lines().any(|line| line == "retention_removes_p17_recovery=0"));
    }
    let mut report = InstallerUpgradeResult::rejected("maintenance.fixture".into());
    report.prior_backup_retirement = PriorBackupRetirement::RetainedProtected;
    let text = decode(result_ini(&report).unwrap());
    assert!(text.lines().any(|line| line == "prior_backup_retirement=retained_protected"));
    assert!(text.lines().any(|line| line == "prior_backup_retirement_error_code="));
}

#[test]
fn immutable_attempt_receipt_locates_the_internal_session_without_claiming_commit() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let prepared = fixture.prepared();
    let initial = prepared.initial_receipt();
    let path = plan.backup_root.join("result.started.json");
    write_new_json(&path, &initial).unwrap();
    assert!(write_new_json(&path, &initial).is_err());
    let bytes = fs::read(path).unwrap();
    let legacy: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for key in ["backup_cleanup_error", "result_preservation_error", "result_output_error"] {
        assert!(legacy.get(key).is_none(), "new optional diagnostics must not change the legacy attempt shape");
    }
    let readback: InstallerUpgradeResult = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(readback.outcome, InstallerUpgradeOutcome::Uncertain);
    assert!(readback.phase.is_none());
    assert!(crate::manifest::lower_hex(
        readback.session_id.as_deref().unwrap(),
        64
    ));
    assert_eq!(readback.journal_path, initial.journal_path);
    assert_eq!(readback.current_build_id, initial.current_build_id);
    assert_eq!(readback.candidate_build_id, initial.candidate_build_id);
}

#[test]
fn result_ini_keeps_primary_and_automatic_backup_errors_separate() {
    let mut report = InstallerUpgradeResult::rejected("maintenance.original_failure; detail".into());
    report.backup_cleanup_error = Some("maintenance.cleanup_fixture; detail".into());
    report.result_preservation_error = Some("maintenance.preservation_fixture; detail".into());
    let bytes = result_ini(&report).unwrap();
    let words = bytes[2..].chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>();
    let text = String::from_utf16(&words).unwrap();
    for line in ["error_code=maintenance.original_failure", "backup_cleanup_error_code=maintenance.cleanup_fixture",
        "result_preservation_error_code=maintenance.preservation_fixture"] {
        assert!(text.lines().any(|value| value == line));
    }
    assert!(!text.contains("; detail"));
}

#[test]
fn result_ini_projects_only_safe_optional_retirement_diagnostics() {
    use crate::transaction::PriorBackupRetirementPhase;

    let render = |report: &InstallerUpgradeResult| {
        let bytes = result_ini(report).unwrap();
        String::from_utf16(&bytes[2..].chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>()).unwrap()
    };
    let mut report = InstallerUpgradeResult::rejected("maintenance.fixture".into());
    report.prior_backup_retirement = PriorBackupRetirement::RetainedWarning;
    report.prior_backup_retirement_error_code = Some("maintenance.retention_prior_cleanup_incomplete".into());
    assert!(render(&report).lines().any(|line| line == "retirement_diagnostic_phase="));
    report.prior_backup_retirement_diagnostic = Some(PriorBackupRetirementDiagnostic {
        phase: PriorBackupRetirementPhase::QualifyPriorBackup, error_code: "native_file.Conflict".into(), os_error: Some(32),
    });
    let text = render(&report);
    for expected in ["retirement_diagnostic_phase=qualify_prior_backup", "retirement_diagnostic_code=native_file.conflict",
        "retirement_diagnostic_os_error=32", "prior_backup_retirement_error_code=maintenance.retention_prior_cleanup_incomplete"] {
        assert!(text.lines().any(|line| line == expected));
    }
    report.prior_backup_retirement_diagnostic.as_mut().unwrap().error_code = "native_file.Conflict\r\npath=secret".into();
    let text = render(&report);
    assert!(text.lines().any(|line| line == "retirement_diagnostic_code="));
    assert!(!text.contains("secret"));
    report.prior_backup_retirement = PriorBackupRetirement::NotRequested;
    assert!(render(&report).lines().any(|line| line == "retirement_diagnostic_os_error="));
}

#[test]
fn final_output_failure_preserves_commit_and_the_immutable_attempt_locator() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let prepared = fixture.prepared();
    let initial = prepared.initial_receipt();
    let started = plan.backup_root.join("result.started.json");
    let result_path = plan.backup_root.join("result.json");
    let ui = plan.backup_root.join("result.ini");
    write_new_json(&started, &initial).unwrap();
    // Deterministically simulate a path claimed after the output preflight.
    fs::write(&result_path, b"retain competing output").unwrap();
    let mut committed = initial.clone();
    committed.phase = Some(MaintenancePhase::ActivatedWithoutDataMigration);
    committed.outcome = InstallerUpgradeOutcome::Committed;
    committed.error_code = None;
    committed.active_build_id = committed.candidate_build_id.clone();
    let report = finish_outputs(committed, &result_path, &ui);
    assert_eq!(report.outcome, InstallerUpgradeOutcome::CommittedWarning);
    assert_eq!(
        report.phase,
        Some(MaintenancePhase::ActivatedWithoutDataMigration)
    );
    assert!(report.error_code.is_none() && report.error.is_none());
    assert_eq!(report.result_output_error.as_deref(), Some("installer.output_create_failed"));
    let blocked = InstallerUpgradeResult::rejected("maintenance.original_failure; details".into());
    let blocked = finish_outputs(blocked, &result_path, &ui);
    assert_eq!(blocked.error_code.as_deref(), Some("maintenance.original_failure"));
    assert_eq!(blocked.error.as_deref(), Some("maintenance.original_failure; details"));
    assert_eq!(blocked.result_output_error.as_deref(), Some("installer.output_create_failed"));
    assert_eq!(fs::read(result_path).unwrap(), b"retain competing output");
    assert!(!ui.exists());
    let retained: InstallerUpgradeResult =
        serde_json::from_slice(&fs::read(started).unwrap()).unwrap();
    assert_eq!(retained.session_id, initial.session_id);
    assert_eq!(retained.journal_path, initial.journal_path);
    assert_eq!(retained.outcome, InstallerUpgradeOutcome::Uncertain);
}
