use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use crate::MaintenanceResult;
use super::{ManagedContext, deps};

pub fn recognizes(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()).is_some_and(|arg| matches!(arg,
        "check-deps" | "dependency-cache" | "update-deps" | "github-login" | "update-online" | "update-offline"))
}

fn print(value: &impl serde::Serialize) -> MaintenanceResult<()> {
    println!("{}", serde_json::to_string_pretty(value).map_err(|_| "maintenance.output_failed")?);
    Ok(())
}

fn confirm(prompt: &str) -> MaintenanceResult<bool> {
    print!("{prompt} Type YES to continue, or press Enter to cancel: ");
    io::stdout().flush().map_err(|_| "maintenance.console_unavailable")?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).map_err(|_| "maintenance.console_unavailable")?;
    Ok(answer.trim() == "YES")
}

pub fn run(args: &[OsString]) -> MaintenanceResult<()> {
    if !(2..=4).contains(&args.len()) { return Err("Usage: yichen-updater <check-deps|dependency-cache|update-deps|github-login|update-online|update-offline> <installation-root> [family|offline-folder] [--interactive]".into()); }
    let context = ManagedContext::open(&PathBuf::from(&args[1]))?;
    match args[0].to_str() {
        Some("dependency-cache") if args.len() == 2 => print(&deps::read_cache(&context)?),
        Some("check-deps") if args.len() == 2 => {
            let view = deps::check_all_and_cache(&context)?;
            print(&view)?;
            if view.last_error.is_some() { Err("maintenance.dependencies.check_failed_previous_result_retained".into()) }
            else { Ok(()) }
        }
        Some("update-deps") => {
            if args.len() == 4 && args[3] != "--interactive" { return Err("maintenance.dependencies.arguments_invalid".into()); }
            let family = if args.len() >= 3 { args[2].to_str().ok_or("maintenance.dependencies.family_invalid")? }
                else { deps::SOVITS_FAMILY };
            let family = deps::update_family(family)?;
            if confirm("Check or prepare the shared GPT-SoVITS CPU/GPU environment? No driver or system Python will be changed.")? {
                print(&deps::prepare(&context, family)?)?;
                println!("Dependency preparation complete. If a new environment was prepared, restart YiChen to use it.");
            }
            Ok(())
        }
        Some("github-login") if args.len() == 2 => crate::updates::github::authorize(&context),
        Some("update-online") if args.len() == 2 => {
            require_independent_update_helper(&context, &current_executable()?)?;
            let prepared = crate::updates::github::prepare_latest(&context)?;
            apply_prompt(&context, &prepared)
        }
        Some("update-offline") if args.len() == 3 => {
            require_independent_update_helper(&context, &current_executable()?)?;
            let prepared = crate::updates::offline_prepare(&context, &PathBuf::from(&args[2]))?;
            apply_prompt(&context, &prepared)
        }
        _ => Err("maintenance.managed.arguments_invalid".into()),
    }
}

fn current_executable() -> MaintenanceResult<PathBuf> {
    std::env::current_exe().map_err(|_| "maintenance.update.helper_path_unavailable".into())
}

fn require_independent_update_helper(context: &ManagedContext, executable: &Path) -> MaintenanceResult<()> {
    crate::tree::safe_file(executable)?;
    crate::tree::canonical_root(executable.parent().ok_or("maintenance.update.helper_path_unavailable")?)?;
    if crate::tree::overlaps(executable, &context.installation_root)?
        || (context.data_root.try_exists().map_err(|_| "maintenance.update.data_scope_unavailable")?
            && crate::tree::overlaps(executable, &context.data_root)?)
    {
        return Err("maintenance.update.independent_helper_required; use update.bat or maintenance.ps1 -Operation update-offline -OfflineFolder <path>".into());
    }
    Ok(())
}

fn apply_prompt(context: &ManagedContext, prepared: &crate::updates::package::PreparedUpdate) -> MaintenanceResult<()> {
    println!("{}\n{}\nKnown risks: {:?}\nAll user data and external dependencies are retained. No database migration is supported.",
        prepared.notice.version, prepared.notice.notice, prepared.notice.known_risks);
    if !confirm("Apply this complete program update? Partial module or field updates are not supported.")? {
        println!("Cancelled. The verified candidate remains available; no installation was changed.");
        return Ok(());
    }
    println!("Close YiChen using its normal exit command. Waiting for a verified cold stop; no process will be forced closed.");
    print(&crate::updates::package::apply_confirmed(context, prepared)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn update_helper_must_be_outside_program_and_data() {
        let workspace = crate::tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let root = workspace.join(format!(".update-helper-{}", crate::new_session_id()));
        fs::create_dir(&root).unwrap();
        let program = root.join("program");
        let data = root.join("data");
        fs::create_dir(&program).unwrap();
        fs::create_dir(&data).unwrap();
        let files = [program.join("helper.exe"), data.join("helper.exe"), root.join("helper.exe")];
        for file in &files { fs::write(file, b"fixture bytes, not executed").unwrap(); }
        let context = ManagedContext { installation_root: program.clone(), resource_root: program.clone(),
            state_root: root.join("unused"), data_root: data.clone(), build_id: String::new(), version: String::new() };
        for file in &files[..2] {
            assert!(require_independent_update_helper(&context, file).unwrap_err()
                .starts_with("maintenance.update.independent_helper_required"));
        }
        require_independent_update_helper(&context, &files[2]).unwrap();
        for file in &files { fs::remove_file(file).unwrap(); }
        for directory in [program, data, root] { fs::remove_dir(directory).unwrap(); }
    }
}
