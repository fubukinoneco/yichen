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
                "installer-interface" | "installer-preview" | "installer-update" | "installer-recover"
            )
        })
}

pub fn run_installer_command(args: &[OsString]) -> i32 {
    if args.first().is_some_and(|value| value == "installer-recover") {
        #[cfg(windows)]
        return super::recovery::run_cli(args);
        #[cfg(not(windows))]
        return report_installer_rejection("installer.platform_not_supported".into());
    }
    match run(args) {
        Ok((value, code)) => print_result(value, code),
        Err(error) => report_installer_rejection(error),
    }
}

pub fn report_installer_rejection(error: String) -> i32 {
    let report = InstallerUpgradeResult::rejected(error);
    print_result(serde_json::to_value(&report).unwrap_or_default(), report.exit_code())
}

fn print_result(value: serde_json::Value, code: i32) -> i32 {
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
            "commands":["installer-preview","installer-update","installer-recover"],"dependency_report_utf16le":true,"cpu_data_companion_v1":true,
            "whole_program_archive_v1":true,"installer_measured_progress_v1":true,
            "automatic_installation_backup_v1":true,"installer_cleanup_recovery_result_v1":true,"installer_stage_progress_v1":true,
            "backup_retention_confirmation_v1":true,"verified_program_archive_v1":true,"repair_same_build_v1":true,
            "installer_pending_setup_recovery_v1":cfg!(windows)}),
            0,
        ));
    }
    let command = parse(args)?;
    let executable = std::env::current_exe().map_err(|_| "installer.helper_unavailable")?;
    let (plan, transition, helper_proof) = preview_with_archive(&command.selection, &executable, command.archive_source.clone(),
        command.update && command.archive_source.is_some(), command.bound_installation.as_deref())?;
    let ui = control_path(&plan, &command.ui_output, true)?;
    if !command.update {
        let receipt = control_path(&plan, &command.receipt, true)?;
        let progress = command.progress.as_ref().map(|path| control_path(&plan, path, true)).transpose()?;
        let mut outputs = vec![&receipt, &ui]; if let Some(path) = progress.as_ref() { outputs.push(path); }
        unique_outputs(&outputs)?;
        let _progress = super::progress::begin(progress.as_deref());
        let projection = preview_ini(&plan, transition)?;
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
    let prepared = match command.approval().and_then(|approval| prepare_plan_with_confirmation(plan.clone(), &confirmed, helper_proof, approval)) {
        Ok(prepared) => prepared,
        Err(error) if is_retention_rejection(&error) => {
            let report = finish_outputs(InstallerUpgradeResult::rejected_selection(error, &plan), &result_path, &ui);
            let code = report.exit_code();
            return Ok((serde_json::to_value(report).map_err(|_| "installer.output_serialization_failed")?, code));
        }
        Err(error) => return Err(error),
    };
    let mut archive = plan.archive_source.as_ref().map(|source| {
        crate::installer_program::open_installer_archive(&source.staging_root, &source.asset_root, &source.descriptor_sha256)
    }).transpose()?;
    let initial = prepared.initial_receipt();
    // The immutable attempt locator survives a helper/output interruption. It
    // is not evidence that cold ownership or a committed version was obtained.
    result_ini(&initial)?;
    write_new_json(&started, &initial)?;
    let report = execute_installer_upgrade_with_archive(prepared, Duration::from_secs(180), archive.as_mut());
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
        report.result_output_error = Some(error);
    }
    report
}

struct Command {
    selection: InstallerUpgradeSelection,
    bound_installation: Option<PathBuf>,
    receipt: PathBuf,
    ui_output: PathBuf,
    result: Option<PathBuf>,
    update: bool,
    progress: Option<PathBuf>,
    retention_confirmation: Option<String>,
    p17_waiver: Option<String>,
    archive_source: Option<ArchiveSelection>,
}

impl Command {
    fn approval(&self) -> MaintenanceResult<Option<BackupRetentionApproval<'_>>> {
        let confirmation = self.retention_confirmation.as_deref();
        let waiver = self.p17_waiver.as_deref();
        if waiver.is_some() && waiver != confirmation { return Err("maintenance.retention_approval_changed".into()); }
        Ok(confirmation.map(|confirmation_sha256| BackupRetentionApproval { confirmation_sha256, waive_p17_recovery: waiver.is_some() }))
    }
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
                | "--bound-installation"
                | "--candidate-root"
                | "--backup-root"
                | "--receipt"
                | "--ui-output"
                | "--result"
                | "--progress-output"
                | "--replace-retained-backup"
                | "--waive-p17-recovery"
                | "--archive-staging-root"
                | "--archive-asset-root"
                | "--archive-descriptor-sha256"
        ) || (!update && matches!(key, "--result" | "--replace-retained-backup" | "--waive-p17-recovery"))
            || pair[1].is_empty()
            || fields.insert(key, PathBuf::from(&pair[1])).is_some()
        {
            return Err("installer.arguments_invalid".into());
        }
    }
    let backup_root = fields.remove("--backup-root").unwrap_or_default();
    let progress = fields.remove("--progress-output");
    let digest = |value: PathBuf| {
        value.to_str().filter(|digest| crate::manifest::lower_hex(digest, 64)).map(str::to_owned)
            .ok_or("installer.arguments_invalid")
    };
    let retention_confirmation = fields.remove("--replace-retained-backup").map(digest).transpose()?;
    let p17_waiver = fields.remove("--waive-p17-recovery").map(digest).transpose()?;
    let archive_source = match (fields.remove("--archive-staging-root"), fields.remove("--archive-asset-root"),
        fields.remove("--archive-descriptor-sha256")) {
        (None, None, None) => None,
        (Some(staging_root), Some(asset_root), Some(value)) => Some(ArchiveSelection { staging_root, asset_root, descriptor_sha256: digest(value)? }),
        _ => return Err("installer.arguments_invalid".into()),
    };
    let bound_installation = fields.remove("--bound-installation");
    if bound_installation.is_some() && (archive_source.is_none() || !backup_root.as_os_str().is_empty()
        || fields.get("--installation-root") != bound_installation.as_ref()) {
        return Err("installer.bound_installation_changed".into());
    }
    let mut take = |key| fields.remove(key).ok_or("installer.arguments_invalid");
    Ok(Command {
        bound_installation,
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
        retention_confirmation,
        p17_waiver,
        archive_source,
    })
}

fn control_path(
    plan: &InstallerUpgradePlan,
    path: &Path,
    absent: bool,
) -> MaintenanceResult<PathBuf> {
    crate::install::local_windows_absolute_path(path)?;
    let parent = path
        .parent()
        .filter(|parent| parent.parent().is_some())
        .ok_or("installer.output_scope_invalid")?;
    let parent = tree::canonical_root(parent)?;
    if parent != plan.backup_root
        && Some(parent.as_path()) != plan.candidate_root.parent()
        && !disjoint_control_parent(plan, &parent)?
    {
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

fn disjoint_control_parent(plan: &InstallerUpgradePlan, parent: &Path) -> MaintenanceResult<bool> {
    let managed = [
        &plan.installation_root,
        &plan.data_root,
        &plan.candidate_root,
        &plan.backup_root,
    ];
    let archive = plan
        .archive_source
        .iter()
        .flat_map(|source| [&source.staging_root, &source.asset_root]);
    for root in managed.into_iter().chain(archive) {
        if parent.starts_with(root) || root.starts_with(parent) {
            return Ok(false);
        }
        // The prospective .yu may not exist yet; its installation already protects it.
        if !crate::automatic_backup::is_root(&plan.installation_root, root)
            && tree::overlaps(parent, root)?
        {
            return Ok(false);
        }
    }
    Ok(true)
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

fn preview_ini(plan: &InstallerUpgradePlan, transition: ProgramOnlyTransition) -> MaintenanceResult<Vec<u8>> {
    let offer = plan.retention_offer.as_ref();
    let browser_data_disposition = match transition {
        ProgramOnlyTransition::ReviewedBrowserModuleV2 => "first_switch_v2",
        ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward => "first_switch_v2_owner_forward",
        ProgramOnlyTransition::SameBrowserModuleV2Contract | ProgramOnlyTransition::ReviewedLocal020To021
            | ProgramOnlyTransition::ReviewedLocal021To022
            | ProgramOnlyTransition::ReviewedLocal023To024
            | ProgramOnlyTransition::ReviewedLocal026 => "retain_v2",
        ProgramOnlyTransition::SameContract
        | ProgramOnlyTransition::DeferredEmptyMemeInitialization
        | ProgramOnlyTransition::ReviewedA08CatalogDeclaration
        | ProgramOnlyTransition::ReviewedManagedStateDeclaration
        | ProgramOnlyTransition::ReviewedA09ShortSlots
        | ProgramOnlyTransition::ReviewedP17DeferredServerMigration => "legacy",
    };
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
            ("backup_format", plan.backup_format.as_str().into()),
            ("browser_data_disposition", browser_data_disposition.into()),
            ("current_version", plan.current_version.clone()),
            ("current_build_id", plan.current_build_id.clone()),
            ("candidate_version", plan.candidate_version.clone()),
            ("candidate_build_id", plan.candidate_build_id.clone()),
            ("retention_required", if offer.is_some() { "1".into() } else { "0".into() }),
            ("retention_confirmation_sha256", offer.map(|offer| offer.confirmation_sha256.clone()).unwrap_or_default()),
            ("retention_backup_version", offer.map(|offer| offer.backup_version.clone()).unwrap_or_default()),
            ("retention_backup_build_id", offer.map(|offer| offer.backup_build_id.clone()).unwrap_or_default()),
            ("retention_backup_path", offer.map(|offer| offer.backup_session.display().to_string()).unwrap_or_default()),
            ("retention_inactive_slot", offer.and_then(|offer| offer.inactive_slot.as_ref())
                .map(|path| path.display().to_string()).unwrap_or_default()),
            ("retention_removes_p17_recovery", if offer.is_some_and(|offer| offer.removes_p17_recovery) { "1".into() } else { "0".into() }),
            ("retention_preserves_local_023_to_024_recovery", if offer.is_some_and(|offer| offer.preserves_local_023_to_024_recovery) { "1".into() } else { "0".into() }),
            ("retention_preserves_unresolved_cleanup", if offer.is_some_and(|offer| offer.preserves_unresolved_cleanup) { "1".into() } else { "0".into() }),
            ("retention_preserved_program_path", offer.and_then(BackupRetentionOffer::preserved_program_path)
                .map(|path| path.display().to_string()).unwrap_or_default()),
        ],
    )
}

fn result_ini(result: &InstallerUpgradeResult) -> MaintenanceResult<Vec<u8>> {
    let outcome = serde_json::to_value(result.outcome)
        .map_err(|_| "installer.output_serialization_failed")?;
    let phase =
        serde_json::to_value(&result.phase).map_err(|_| "installer.output_serialization_failed")?;
    let retirement = result.prior_backup_retirement_diagnostic.as_ref()
        .filter(|_| result.prior_backup_retirement == PriorBackupRetirement::RetainedWarning);
    let retirement_phase = retirement.and_then(|detail| serde_json::to_value(detail.phase).ok());
    let retirement_code = retirement.map(|detail| detail.error_code.as_str()).filter(|code|
        code.len() <= 100 && code.split_once('.').is_some_and(|(domain, name)|
            matches!(domain, "maintenance" | "native_file") && !name.is_empty()
                && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')));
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
            ("backup_cleanup_error_code", result.backup_cleanup_error.as_deref().map(stable_error_code).unwrap_or_default()),
            ("result_preservation_error_code", result.result_preservation_error.as_deref().map(stable_error_code).unwrap_or_default()),
            ("application_started", result.application_started.to_string()),
            ("backup_cleanup", result.backup_cleanup.clone()),
            ("recovery_status", result.recovery_status.clone()),
            ("retained_result_path", result.retained_result_path.as_ref().map(|path| path.display().to_string()).unwrap_or_default()),
            ("prior_backup_retirement", result.prior_backup_retirement.as_str().into()),
            ("prior_backup_retirement_error_code", result.prior_backup_retirement_error_code.clone().unwrap_or_default()),
            ("retirement_diagnostic_phase", retirement_phase.as_ref().and_then(serde_json::Value::as_str).unwrap_or_default().into()),
            ("retirement_diagnostic_code", retirement_code.map(str::to_ascii_lowercase).unwrap_or_default()),
            ("retirement_diagnostic_os_error", retirement.and_then(|detail| detail.os_error).map(|code| code.to_string()).unwrap_or_default()),
        ],
    )
}

#[cfg(all(test, windows))]
mod tests;
