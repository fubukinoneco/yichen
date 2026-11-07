use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::Write;

use super::*;

pub fn is_installer_command(args: &[OsString]) -> bool {
    args.first()
        .and_then(|value| value.to_str())
        .is_some_and(|command| {
            matches!(
                command,
                "installer-interface" | "installer-preview" | "installer-update"
            )
        })
}

pub fn run_installer_command(args: &[OsString]) -> i32 {
    let (value, code) = match run(args) {
        Ok(value) => value,
        Err(error) => {
            let report = InstallerUpgradeResult::rejected(error);
            (
                serde_json::to_value(&report).unwrap_or_default(),
                report.exit_code(),
            )
        }
    };
    match serde_json::to_string_pretty(&value) {
        Ok(value) => println!("{value}"),
        Err(_) => {
            eprintln!("installer.output_serialization_failed");
            return 30;
        }
    }
    code
}

fn run(args: &[OsString]) -> MaintenanceResult<(serde_json::Value, i32)> {
    if args
        .first()
        .is_some_and(|value| value == "installer-interface")
    {
        if args.len() != 1 {
            return Err("installer.arguments_invalid".into());
        }
        return Ok((
            serde_json::json!({"schema_version":1,"scope":INSTALLER_UPGRADE_SCOPE,
            "commands":["installer-preview","installer-update"],"dependency_report_utf16le":true,"cpu_data_companion_v1":true,
            "whole_program_archive_v1":true,
            "automatic_installation_backup_v1":true,"installer_cleanup_recovery_result_v1":true,"installer_stage_progress_v1":true}),
            0,
        ));
    }
    let command = parse(args)?;
    let plan = installer_preview(&command.selection)?;
    let ui = control_path(&plan, &command.ui_output, true)?;
    if !command.update {
        let receipt = control_path(&plan, &command.receipt, true)?;
        let progress = command.progress.as_ref().map(|path| control_path(&plan, path, true)).transpose()?;
        let mut outputs = vec![&receipt, &ui]; if let Some(path) = progress.as_ref() { outputs.push(path); }
        unique_outputs(&outputs)?;
        let _progress = super::progress::begin(progress.as_deref());
        let projection = preview_ini(&plan)?;
        write_new_json(&receipt, &plan)?;
        write_new(&ui, &projection)?;
        return Ok((
            serde_json::to_value(plan).map_err(|_| "installer.output_serialization_failed")?,
            0,
        ));
    }
    let receipt = control_path(&plan, &command.receipt, false)?;
    let result_path = control_path(
        &plan,
        command
            .result
            .as_ref()
            .ok_or("installer.arguments_invalid")?,
        true,
    )?;
    let started = control_path(&plan, &result_path.with_extension("started.json"), true)?;
    let progress = command.progress.as_ref().map(|path| control_path(&plan, path, true)).transpose()?;
    let mut outputs = vec![&receipt, &ui, &result_path, &started]; if let Some(path) = progress.as_ref() { outputs.push(path); }
    unique_outputs(&outputs)?;
    let _progress = super::progress::begin(progress.as_deref());
    let confirmed: InstallerUpgradePlan =
        serde_json::from_slice(&fs::read(&receipt).map_err(|_| "installer.preview_unreadable")?)
            .map_err(|_| "installer.preview_invalid")?;
    let prepared = prepare_plan(plan, &confirmed)?;
    let initial = prepared.initial_receipt();
    // The immutable attempt locator survives a helper/output interruption. It
    // is not evidence that cold ownership or a committed version was obtained.
    result_ini(&initial)?;
    write_new_json(&started, &initial)?;
    let report = execute_installer_upgrade(prepared, Duration::from_secs(180));
    let report = finish_outputs(report, &result_path, &ui);
    let code = report.exit_code();
    Ok((
        serde_json::to_value(report).map_err(|_| "installer.output_serialization_failed")?,
        code,
    ))
}

fn finish_outputs(
    mut report: InstallerUpgradeResult,
    result_path: &Path,
    ui: &Path,
) -> InstallerUpgradeResult {
    let output = result_ini(&report).and_then(|projection| {
        write_new_json(result_path, &report)?;
        write_new(ui, &projection)
    });
    if let Err(error) = output {
        if report.outcome == InstallerUpgradeOutcome::Committed {
            report.outcome = InstallerUpgradeOutcome::CommittedWarning;
        }
        report.error = Some(format!(
            "{}; output={error}",
            report
                .error
                .as_deref()
                .unwrap_or("installer.result_output_failed")
        ));
        report.error_code = Some("installer.result_output_failed".into());
    }
    report
}

struct Command {
    selection: InstallerUpgradeSelection,
    receipt: PathBuf,
    ui_output: PathBuf,
    result: Option<PathBuf>,
    update: bool,
    progress: Option<PathBuf>,
}

fn parse(args: &[OsString]) -> MaintenanceResult<Command> {
    let update = match args.first().and_then(|value| value.to_str()) {
        Some("installer-preview") => false,
        Some("installer-update") => true,
        _ => return Err("installer.arguments_invalid".into()),
    };
    let rest = &args[1..];
    if rest.len() % 2 != 0 {
        return Err("installer.arguments_invalid".into());
    }
    let mut fields = BTreeMap::new();
    for pair in rest.chunks_exact(2) {
        let key = pair[0].to_str().ok_or("installer.arguments_invalid")?;
        if !matches!(
            key,
            "--installation-root"
                | "--candidate-root"
                | "--backup-root"
                | "--receipt"
                | "--ui-output"
                | "--result"
                | "--progress-output"
        ) || (!update && key == "--result")
            || pair[1].is_empty()
            || fields.insert(key, PathBuf::from(&pair[1])).is_some()
        {
            return Err("installer.arguments_invalid".into());
        }
    }
    let backup_root = fields.remove("--backup-root").unwrap_or_default();
    let progress = fields.remove("--progress-output");
    let mut take = |key| fields.remove(key).ok_or("installer.arguments_invalid");
    Ok(Command {
        selection: InstallerUpgradeSelection {
            installation_root: take("--installation-root")?,
            candidate_root: take("--candidate-root")?,
            backup_root,
        },
        receipt: take("--receipt")?,
        ui_output: take("--ui-output")?,
        result: if update {
            Some(take("--result")?)
        } else {
            None
        },
        update,
        progress,
    })
}

fn control_path(
    plan: &InstallerUpgradePlan,
    path: &Path,
    absent: bool,
) -> MaintenanceResult<PathBuf> {
    crate::install::local_windows_absolute_path(path)?;
    let parent = tree::canonical_root(path.parent().ok_or("installer.output_scope_invalid")?)?;
    if parent != plan.backup_root && Some(parent.as_path()) != plan.candidate_root.parent() {
        return Err("installer.output_scope_invalid".into());
    }
    let path = parent.join(path.file_name().ok_or("installer.output_scope_invalid")?);
    if absent {
        match fs::symlink_metadata(&path) {
            Ok(_) => return Err("installer.output_exists".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("installer.output_unavailable".into()),
        }
    } else {
        tree::safe_file(&path)?;
        if fs::metadata(&path)
            .map_err(|_| "installer.preview_unreadable")?
            .len()
            > 65_536
        {
            return Err("installer.preview_too_large".into());
        }
    }
    Ok(path)
}

fn unique_outputs(paths: &[&PathBuf]) -> MaintenanceResult<()> {
    for (index, path) in paths.iter().enumerate() {
        for other in &paths[..index] {
            if path.parent() == other.parent() && same_leaf(path, other)? {
                return Err("installer.output_paths_overlap".into());
            }
        }
    }
    Ok(())
}

fn same_leaf(left: &Path, right: &Path) -> MaintenanceResult<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        yichen_file_native::equivalent_existing_names(
            &left
                .file_name()
                .ok_or("installer.output_scope_invalid")?
                .encode_wide()
                .collect::<Vec<_>>(),
            &right
                .file_name()
                .ok_or("installer.output_scope_invalid")?
                .encode_wide()
                .collect::<Vec<_>>(),
        )
        .map_err(|_| "installer.output_identity_unavailable".into())
    }
    #[cfg(not(windows))]
    {
        Ok(left.file_name() == right.file_name())
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> MaintenanceResult<()> {
    tree::canonical_root(path.parent().ok_or("installer.output_scope_invalid")?)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "installer.output_create_failed")?;
    file.write_all(bytes)
        .map_err(|_| "installer.output_write_failed")?;
    file.sync_all()
        .map_err(|_| "installer.output_sync_failed".into())
}

fn write_new_json(path: &Path, value: &impl Serialize) -> MaintenanceResult<()> {
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|_| "installer.output_serialization_failed")?;
    write_new(path, &bytes)
}

fn ini(section: &str, values: &[(&str, String)]) -> MaintenanceResult<Vec<u8>> {
    let mut text = format!("[{section}]\r\n");
    for (key, value) in values {
        if value.contains(['\0', '\r', '\n']) || value.encode_utf16().count() > 768 {
            return Err("installer.ui_projection_invalid".into());
        }
        text.push_str(&format!("{key}={value}\r\n"));
    }
    Ok(std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect())
}

fn preview_ini(plan: &InstallerUpgradePlan) -> MaintenanceResult<Vec<u8>> {
    ini(
        "preview",
        &[
            ("schema_version", "1".into()),
            ("ready", "true".into()),
            ("scope", plan.scope.clone()),
            ("installation_layout", plan.installation_layout.as_str().into()),
            (
                "installation_root",
                plan.installation_root.display().to_string(),
            ),
            ("data_root", plan.data_root.display().to_string()),
            ("backup_root", plan.backup_root.display().to_string()),
            ("backup_mode", plan.backup_mode.as_str().into()),
            ("current_version", plan.current_version.clone()),
            ("current_build_id", plan.current_build_id.clone()),
            ("candidate_version", plan.candidate_version.clone()),
            ("candidate_build_id", plan.candidate_build_id.clone()),
        ],
    )
}

fn result_ini(result: &InstallerUpgradeResult) -> MaintenanceResult<Vec<u8>> {
    let outcome = serde_json::to_value(result.outcome)
        .map_err(|_| "installer.output_serialization_failed")?;
    let phase =
        serde_json::to_value(&result.phase).map_err(|_| "installer.output_serialization_failed")?;
    ini(
        "result",
        &[
            ("schema_version", "1".into()),
            ("outcome", outcome.as_str().unwrap_or_default().to_owned()),
            ("phase", phase.as_str().unwrap_or_default().to_owned()),
            ("session_id", result.session_id.clone().unwrap_or_default()),
            (
                "journal_path",
                result
                    .journal_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
            ),
            (
                "current_build_id",
                result.current_build_id.clone().unwrap_or_default(),
            ),
            (
                "candidate_build_id",
                result.candidate_build_id.clone().unwrap_or_default(),
            ),
            (
                "active_build_id",
                result.active_build_id.clone().unwrap_or_default(),
            ),
            ("error_code", result.error_code.clone().unwrap_or_default()),
            ("application_started", result.application_started.to_string()),
            ("backup_cleanup", result.backup_cleanup.clone()),
            ("recovery_status", result.recovery_status.clone()),
            ("retained_result_path", result.retained_result_path.as_ref().map(|path| path.display().to_string()).unwrap_or_default()),
        ],
    )
}

#[cfg(all(test, windows))]
mod tests;
