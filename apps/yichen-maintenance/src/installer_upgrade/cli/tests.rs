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
        let _scope = crate::installer_upgrade::progress::begin(Some(&path));
        crate::installer_upgrade::progress::stage("backing_up");
        crate::installer_upgrade::progress::copied(3, 17, false);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 4096);
        let units = bytes.chunks_exact(2).map(|part| u16::from_le_bytes([part[0], part[1]])).collect::<Vec<_>>();
        assert_eq!(units[0], 0xfeff);
        let text = String::from_utf16(&units[1..]).unwrap();
        assert!(text.contains("stage=backing_up\r\n"));
        assert!(text.contains("files_total=3\r\nbytes_total=17\r\n"));
        assert!(!text.contains("files_done="), "an unobserved in-flight copy must not claim current completion counts");
        assert!(!text.contains("percent"));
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
    for path in [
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
        let bytes = preview_ini(&plan).unwrap();
        let words = bytes[2..].chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>();
        let text = String::from_utf16(&words).unwrap();
        assert!(text.contains("schema_version=1\r\n"));
        assert!(text.contains(&format!("installation_layout={}\r\n", plan.installation_layout.as_str())));
        assert!(text.contains(&format!("data_root={}\r\n", plan.data_root.display())));
        assert!(!text.contains("person_id="));
        assert!(!text.contains("session_id="));
    }
}

#[test]
fn immutable_attempt_receipt_locates_the_internal_session_without_claiming_commit() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let prepared = prepare_plan(plan.clone(), &plan).unwrap();
    let initial = prepared.initial_receipt();
    let path = plan.backup_root.join("result.started.json");
    write_new_json(&path, &initial).unwrap();
    assert!(write_new_json(&path, &initial).is_err());
    let readback: InstallerUpgradeResult =
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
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
fn final_output_failure_preserves_commit_and_the_immutable_attempt_locator() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let prepared = prepare_plan(plan.clone(), &plan).unwrap();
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
    assert_eq!(
        report.error_code.as_deref(),
        Some("installer.result_output_failed")
    );
    assert_eq!(fs::read(result_path).unwrap(), b"retain competing output");
    assert!(!ui.exists());
    let retained: InstallerUpgradeResult =
        serde_json::from_slice(&fs::read(started).unwrap()).unwrap();
    assert_eq!(retained.session_id, initial.session_id);
    assert_eq!(retained.journal_path, initial.journal_path);
    assert_eq!(retained.outcome, InstallerUpgradeOutcome::Uncertain);
}
