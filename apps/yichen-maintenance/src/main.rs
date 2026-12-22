use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;
use yichen_maintenance::{MaintenanceRequest, apply_update, complete_program_only_update, inspect_request, read_journal, rollback_update};
use yichen_maintenance::manifest::PortableRelease;
use yichen_maintenance::dependencies::{DependencyProfile, inspect_dependencies, inspect_installed_dependencies, write_installer_report};
use yichen_maintenance::release_platform::{self, Rejection};

// Setup rechecks the installed core closure, including thousands of small runtime files.
const INSTALLER_DEPENDENCY_TIMEOUT: Duration = Duration::from_secs(300);

fn main() {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    std::process::exit(run_entry(args, release_platform::admit_current_release));
}

fn run_entry(args: Vec<OsString>, admit: impl FnOnce() -> Result<(), Rejection>) -> i32 {
    let command = args.first().and_then(|value| value.to_str());
    if command == Some("check-install-platform") && args.len() == 1 {
        #[cfg(windows)]
        match release_platform::require_windows_11_x64() {
            Ok(()) => {
                println!("maintenance.platform.windows_11_x64_supported");
                return 0;
            }
            Err(error) => return reject_platform(&args, error),
        }
        #[cfg(not(windows))]
        return reject_platform(&args, Rejection::Unsupported);
    }
    if let Err(error) = require_platform(&args, admit) {
        return reject_platform(&args, error);
    }

    #[cfg(windows)]
    if yichen_maintenance::updates::desktop::recognizes(&args) {
        return yichen_maintenance::updates::desktop::run_cli(&args);
    }
    #[cfg(windows)]
    if yichen_maintenance::repair::recognizes(&args) {
        return yichen_maintenance::repair::run_cli(&args);
    }
    if yichen_maintenance::installer_upgrade::is_installer_command(&args) {
        return yichen_maintenance::installer_upgrade::run_installer_command(&args);
    }
    let dependency_prepare = args.first().is_some_and(|arg| arg == "update-deps");
    if let Err(error) = run(args) {
        eprintln!("{error}");
        let exit = if dependency_prepare {
            yichen_maintenance::managed::deps::preparation_error_exit_code(&error)
        } else { 2 };
        return exit;
    }
    0
}

// Keep only exact, read-only diagnostic forms usable on unsupported hosts.
// The default (including future commands) is to require platform admission.
fn require_platform(args: &[OsString], admit: impl FnOnce() -> Result<(), Rejection>) -> Result<(), Rejection> {
    let command = args.first().and_then(|value| value.to_str());
    match (command, args.len()) {
        (Some("installer-interface"), 1)
        | (Some("inspect" | "status" | "verify" | "dependency-cache"), 2) => Ok(()),
        (Some("verify"), 3) if args[2] == "--fresh-install" => Ok(()),
        _ => admit(),
    }
}

fn reject_platform(args: &[OsString], error: Rejection) -> i32 {
    eprintln!("{}\n{}", error.code(), error.message());
    if yichen_maintenance::installer_upgrade::is_installer_command(args) {
        return yichen_maintenance::installer_upgrade::report_installer_rejection(error.code().into());
    }
    2
}

fn run(args: Vec<std::ffi::OsString>) -> Result<(), String> {
    if yichen_maintenance::managed::cli::recognizes(&args) {
        return yichen_maintenance::managed::cli::run(&args);
    }
    if args.first().is_some_and(|arg| arg == "check-forward-edge" || arg == "check-local-setup-edge") {
        if args.len() != 3 {
            return Err("Usage: yichen-updater <check-forward-edge|check-local-setup-edge> <sealed-source-program> <sealed-target-program>".into());
        }
        let check = if args[0] == "check-local-setup-edge" {
            yichen_maintenance::updates::check_local_setup_edge
        } else {
            yichen_maintenance::updates::check_forward_edge
        };
        let receipt = check(&PathBuf::from(&args[1]), &PathBuf::from(&args[2]))?;
        println!("{}", serde_json::to_string_pretty(&receipt).map_err(|_| "maintenance.output_failed")?);
        return Ok(());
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
        let receipt = yichen_maintenance::installer_program::fresh_from_args(&args)?;
        println!("{}", serde_json::to_string_pretty(&receipt).map_err(|_| "maintenance.output_failed")?);
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "check-dependencies" || arg == "dependencies") {
        let (profile, json, installed, installer_report) = dependency_options(&args)?;
        let root = PathBuf::from(&args[1]);
        let inspect_installed = installed || installer_report.is_some();
        let probe = move || if inspect_installed {
            let context = yichen_maintenance::managed::ManagedContext::open(&root)?;
            inspect_installed_dependencies(&context, profile, false)
        } else {
            inspect_dependencies(&root, profile)
        };
        let report = if installer_report.is_some() {
            // Setup has already published the program. Only the read-only
            // probe is allowed to outlive this wait, never report publication.
            await_installer_probe(INSTALLER_DEPENDENCY_TIMEOUT, probe)?
        } else {
            probe()?
        };
        if let Some(path) = installer_report { write_installer_report(&path, &report.render_text())?; }
        if json { println!("{}", serde_json::to_string_pretty(&report).map_err(|_| "maintenance.output_failed")?); }
        else { println!("{}", report.render_text()); }
        return if report.core_ready { Ok(()) } else { Err("maintenance.core_dependencies_not_ready".into()) };
    }
    let recovery = match args.first().and_then(|arg| arg.to_str()) {
        Some(command @ "recover-p17-bootstrap") => Some((command, "--confirm-restore-pre-bootstrap-data", "p17_recovery")),
        Some(command @ "recover-local-023-to-024") => Some((command, "--confirm-restore-pre-upgrade-data", "local_023_to_024_recovery")),
        _ => None,
    };
    if let Some((command, confirmation, scope)) = recovery {
        if args.len() != 4 || args[3] != confirmation {
            return Err(format!("Usage: yichen-updater {command} <committed-journal.json> <approved-journal-sha256> {confirmation}"));
        }
        #[cfg(windows)]
        {
            let recover = if command == "recover-p17-bootstrap" {
                yichen_maintenance::recover_p17_bootstrap
            } else {
                yichen_maintenance::recover_local_023_to_024
            };
            let digest = args[2].to_str().ok_or_else(|| format!("maintenance.{scope}_not_available"))?;
            let receipt = recover(&PathBuf::from(&args[1]), digest, Duration::from_secs(180))?;
            println!("{}", serde_json::to_string_pretty(&receipt).map_err(|_| "maintenance.output_failed")?);
            return Ok(());
        }
        #[cfg(not(windows))]
        return Err(format!("maintenance.{scope}_platform_unsupported"));
    }
    let fresh_verification = args.len() == 3 && args[0] == "verify" && args[2] == "--fresh-install";
    if args.len() != 2 && !fresh_verification {
        return Err("Usage: yichen-updater check-install-platform | inspect <request.json> | apply <request.json> | status <journal.json> | rollback <journal.json> | complete <journal.json> | seal <program-root> | verify <program-root> [--fresh-install] | check-dependencies <resource-root> [profile] [--json]".into());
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
            let release = PortableRelease::read(&path)?;
            if fresh_verification { release.verify_fresh_install(&path)?; } else { release.verify_program(&path)?; }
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

fn await_installer_probe<T: Send + 'static>(
    timeout: Duration,
    probe: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};
    let (send, receive) = sync_channel(1);
    std::thread::Builder::new().name("installer-dependency-probe".into()).spawn(move || {
        let _ = send.send(probe());
    }).map_err(|_| "maintenance.dependencies.inspection_unavailable")?;
    receive.recv_timeout(timeout).map_err(|error| match error {
        RecvTimeoutError::Timeout => "maintenance.dependencies.inspection_timeout",
        RecvTimeoutError::Disconnected => "maintenance.dependencies.inspection_unavailable",
    })?
}

fn read_request(path: &std::path::Path) -> Result<MaintenanceRequest, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "maintenance.request_unreadable")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 16 * 1024 {
        return Err("maintenance.request_invalid".into());
    }
    serde_json::from_slice(&std::fs::read(path).map_err(|_| "maintenance.request_unreadable")?)
        .map_err(|_| "maintenance.request_invalid".into())
}

fn dependency_options(args: &[std::ffi::OsString]) -> Result<(DependencyProfile, bool, bool, Option<PathBuf>), String> {
    if !(2..=7).contains(&args.len()) {
        return Err("Usage: yichen-updater check-dependencies <root> [core_only|cpu|gpu_fp32|gpu_fp16] [--json] [--installed] [--installer-report <new-utf16le-text-file>]".into());
    }
    let mut profile = DependencyProfile::CoreOnly;
    let mut selected = false; let mut json = false; let mut installed = false; let mut report = None;
    let mut arguments = args[2..].iter();
    while let Some(argument) = arguments.next() {
        if argument == "--installer-report" && report.is_none() {
            let path = arguments.next().ok_or("maintenance.dependency_arguments_invalid")?;
            report = Some(PathBuf::from(path));
        } else if argument == "--json" && !json { json = true; }
        else if argument == "--installed" && !installed { installed = true; }
        else if !selected {
            profile = argument.to_str().ok_or("maintenance.dependency_profile_invalid")?.parse()?;
            selected = true;
        } else { return Err("maintenance.dependency_arguments_invalid".into()); }
    }
    Ok((profile, json, installed, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_admission_rejects_mutating_and_unknown_entries_before_dispatch() {
        for command in [
            "install-fresh", "prepare-installer-cpu-data", "prepare-installer-program",
            "installer-preview", "installer-update", "installer-recover", "update-online-desktop", "update-online",
            "update-offline", "repair-online", "repair-installer", "check-deps", "update-deps",
            "github-login", "apply", "seal", "complete", "rollback", "recover-p17-bootstrap", "recover-local-023-to-024",
            "dependencies", "check-dependencies", "future-command",
        ] {
            let args = [command, "unopened-root"].map(OsString::from);
            let refusal = || Err(Rejection::Unsupported);
            assert_eq!(require_platform(&args, refusal), Err(Rejection::Unsupported), "{command}");
            assert_eq!(run_entry(args.into(), refusal), 2, "{command}");
        }
    }

    #[test]
    fn windows_11_admission_preserves_only_exact_read_only_diagnostics() {
        let no_probe = || panic!("read-only diagnostic must not require admission");
        assert_eq!(run_entry(vec!["installer-interface".into()], no_probe), 0);
        for command in ["inspect", "status", "verify", "dependency-cache"] {
            let args = [command, "unopened-root"].map(OsString::from);
            assert_eq!(require_platform(&args, no_probe), Ok(()));
            let extra = [command, "unopened-root", "--extra"].map(OsString::from);
            assert_eq!(require_platform(&extra, || Err(Rejection::Unavailable)), Err(Rejection::Unavailable));
        }
        assert_eq!(require_platform(&["installer-interface".into(), "--extra".into()],
            || Err(Rejection::Unavailable)), Err(Rejection::Unavailable));
        assert_eq!(require_platform(&["verify".into(), "unopened-root".into(), "--fresh-install".into()], no_probe), Ok(()));
        assert_eq!(require_platform(&["apply".into(), "request.json".into()], || Ok(())), Ok(()));
    }

    #[test]
    fn p17_recovery_requires_the_explicit_restore_confirmation() {
        let args = ["recover-p17-bootstrap", "unopened-journal.json", "wrong-digest", "--confirm"].map(std::ffi::OsString::from);
        assert!(run(args.into()).unwrap_err().starts_with("Usage: yichen-updater recover-p17-bootstrap"));
    }

    #[test]
    fn local_023_to_024_recovery_cannot_reuse_a_different_approval() {
        for (command, wrong) in [
            ("recover-local-023-to-024", "--confirm-restore-pre-bootstrap-data"),
            ("recover-p17-bootstrap", "--confirm-restore-pre-upgrade-data"),
            ("recover-local-023-to-024", "--confirm"),
        ] {
            let args = [command, "unopened-journal.json", "wrong-digest", wrong].map(OsString::from);
            assert!(run(args.into()).unwrap_err().starts_with(&format!("Usage: yichen-updater {command} ")));
        }
    }

    #[test]
    fn installer_report_option_preserves_default_and_json_modes() {
        let parse = |args: &[&str]| dependency_options(&args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>());
        assert_eq!(parse(&["check-dependencies", "root"]).unwrap(), (DependencyProfile::CoreOnly, false, false, None));
        assert_eq!(parse(&["dependencies", "root", "--json", "cpu", "--installed"]).unwrap(), (DependencyProfile::Cpu, true, true, None));
        assert_eq!(parse(&["check-dependencies", "root", "cpu", "--installer-report", "report.txt"]).unwrap(),
            (DependencyProfile::Cpu, false, false, Some(PathBuf::from("report.txt"))));
        assert!(parse(&["check-dependencies", "root", "--installer-report"]).is_err());
        assert!(parse(&["check-dependencies", "root", "--installer-report", "a", "--installer-report", "b"]).is_err());
    }

    #[test]
    fn installer_dependency_probe_returns_a_result_or_original_failure() {
        let limit = Duration::from_secs(2);
        assert_eq!(await_installer_probe(limit, || Ok(42)), Ok(42));
        assert_eq!(await_installer_probe::<()>(limit, || Err("maintenance.dependencies.catalog_unreadable".into())),
            Err("maintenance.dependencies.catalog_unreadable".into()));
    }

    #[test]
    fn installer_dependency_probe_does_not_wait_for_a_stuck_read() {
        let (unblock, blocked) = std::sync::mpsc::channel();
        let result = await_installer_probe(Duration::from_millis(10), move || {
            let _ = blocked.recv();
            Ok(())
        });
        let _ = unblock.send(());
        assert_eq!(result, Err("maintenance.dependencies.inspection_timeout".into()));
    }
}
