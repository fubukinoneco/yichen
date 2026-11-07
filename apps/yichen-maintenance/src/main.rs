use std::path::PathBuf;
use std::time::Duration;
use yichen_maintenance::{MaintenanceRequest, apply_update, complete_program_only_update, inspect_request, read_journal, rollback_update};
use yichen_maintenance::manifest::PortableRelease;
use yichen_maintenance::dependencies::{DependencyProfile, inspect_dependencies, write_installer_report};

fn main() {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if yichen_maintenance::installer_upgrade::is_installer_command(&args) {
        std::process::exit(yichen_maintenance::installer_upgrade::run_installer_command(&args));
    }
    if let Err(error) = run(args) {
        eprintln!("{error}"); std::process::exit(2);
    }
}

fn run(args: Vec<std::ffi::OsString>) -> Result<(), String> {
    if yichen_maintenance::managed::cli::recognizes(&args) {
        return yichen_maintenance::managed::cli::run(&args);
    }
    if args.first().is_some_and(|arg| arg == "prepare-installer-cpu-data") {
        let receipt = yichen_maintenance::cpu_companion::prepare(&yichen_maintenance::cpu_companion::parse(&args)?)?;
        println!("{}", serde_json::to_string_pretty(&receipt).map_err(|_| "maintenance.output_failed")?);
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "prepare-installer-program") {
        let receipt = yichen_maintenance::installer_program::prepare_from_args(&args)?;
        println!("{}", serde_json::to_string_pretty(&receipt).map_err(|_| "maintenance.output_failed")?);
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "install-fresh") {
        if args.len() != 5 || args[1] != "--source-root" || args[3] != "--target-root" {
            return Err("Usage: yichen-updater install-fresh --source-root <payload-root> --target-root <new-empty-location>".into());
        }
        let receipt = yichen_maintenance::install_fresh(&yichen_maintenance::FreshInstallRequest {
            source_root: PathBuf::from(&args[2]), target_root: PathBuf::from(&args[4]),
        })?;
        println!("{}", serde_json::to_string_pretty(&receipt).map_err(|_| "maintenance.output_failed")?);
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "check-dependencies" || arg == "dependencies") {
        let (profile, json, installer_report) = dependency_options(&args)?;
        let report = inspect_dependencies(&PathBuf::from(&args[1]), profile)?;
        if let Some(path) = installer_report { write_installer_report(&path, &report.render_text())?; }
        if json { println!("{}", serde_json::to_string_pretty(&report).map_err(|_| "maintenance.output_failed")?); }
        else { println!("{}", report.render_text()); }
        return if report.core_ready { Ok(()) } else { Err("maintenance.core_dependencies_not_ready".into()) };
    }
    if args.len() != 2 {
        return Err("Usage: yichen-updater inspect <request.json> | apply <request.json> | status <journal.json> | rollback <journal.json> | complete <journal.json> | seal <program-root> | verify <program-root> | check-dependencies <resource-root> [profile] [--json]".into());
    }
    let path = PathBuf::from(&args[1]);
    match args[0].to_str() {
        Some("seal") => {
            let compatible = std::env::var("YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS").ok()
                .map(|value| value.split(',').map(|id| id.trim().to_owned()).collect()).unwrap_or_default();
            let protocol = match std::env::var("YICHEN_RELEASE_STARTUP_PROTOCOL").as_deref() {
                Ok("1") | Err(std::env::VarError::NotPresent) => 1,
                Ok("2") => yichen_maintenance::activation::SHORT_STARTUP_PROTOCOL,
                _ => return Err("maintenance.activation_contract_invalid".into()),
            };
            let release = PortableRelease::seal_with_startup_protocol(&path, std::env::var("YICHEN_RELEASE_BUILT_AT_UTC")
                .map_err(|_| "maintenance.build_time_required")?, std::env::var("YICHEN_RELEASE_SOURCE_REVISION").ok(), compatible, protocol)?;
            println!("{}", release.build_id.unwrap_or_default()); return Ok(());
        }
        Some("verify") => {
            let release = PortableRelease::read(&path)?; release.verify_program(&path)?;
            println!("maintenance.program_inventory_verified"); return Ok(());
        }
        Some("inspect") => {
            let preview = inspect_request(&read_request(&path)?)?;
            println!("{}", serde_json::to_string_pretty(&preview).map_err(|_| "maintenance.output_failed")?);
            return Ok(());
        }
        _ => {}
    }
    let journal = match args[0].to_str() {
        Some("apply") => {
            let request = read_request(&path)?;
            apply_update(&request, Duration::from_secs(180))?
        }
        Some("status") => read_journal(&path)?,
        Some("rollback") => rollback_update(&path, Duration::from_secs(180))?,
        Some("complete") => complete_program_only_update(&path, Duration::from_secs(180))?,
        _ => return Err("maintenance.operation_invalid".into()),
    };
    println!("{}", serde_json::to_string_pretty(&journal).map_err(|_| "maintenance.output_failed")?);
    Ok(())
}

fn read_request(path: &std::path::Path) -> Result<MaintenanceRequest, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "maintenance.request_unreadable")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 16 * 1024 {
        return Err("maintenance.request_invalid".into());
    }
    serde_json::from_slice(&std::fs::read(path).map_err(|_| "maintenance.request_unreadable")?)
        .map_err(|_| "maintenance.request_invalid".into())
}

fn dependency_options(args: &[std::ffi::OsString]) -> Result<(DependencyProfile, bool, Option<PathBuf>), String> {
    if !(2..=6).contains(&args.len()) {
        return Err("Usage: yichen-updater check-dependencies <resource-root> [core_only|cpu|gpu_fp32|gpu_fp16] [--json] [--installer-report <new-utf16le-text-file>]".into());
    }
    let mut profile = DependencyProfile::CoreOnly;
    let mut selected = false; let mut json = false; let mut report = None;
    let mut arguments = args[2..].iter();
    while let Some(argument) = arguments.next() {
        if argument == "--installer-report" && report.is_none() {
            let path = arguments.next().ok_or("maintenance.dependency_arguments_invalid")?;
            report = Some(PathBuf::from(path));
        } else if argument == "--json" && !json { json = true; }
        else if !selected {
            profile = argument.to_str().ok_or("maintenance.dependency_profile_invalid")?.parse()?;
            selected = true;
        } else { return Err("maintenance.dependency_arguments_invalid".into()); }
    }
    Ok((profile, json, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_report_option_preserves_default_and_json_modes() {
        let parse = |args: &[&str]| dependency_options(&args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>());
        assert_eq!(parse(&["check-dependencies", "root"]).unwrap(), (DependencyProfile::CoreOnly, false, None));
        assert_eq!(parse(&["dependencies", "root", "--json", "cpu"]).unwrap(), (DependencyProfile::Cpu, true, None));
        assert_eq!(parse(&["check-dependencies", "root", "cpu", "--installer-report", "report.txt"]).unwrap(),
            (DependencyProfile::Cpu, false, Some(PathBuf::from("report.txt"))));
        assert!(parse(&["check-dependencies", "root", "--installer-report"]).is_err());
        assert!(parse(&["check-dependencies", "root", "--installer-report", "a", "--installer-report", "b"]).is_err());
    }
}
