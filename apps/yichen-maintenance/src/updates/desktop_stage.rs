use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use yichen_file_native::NativeDirectory;

use crate::{MaintenanceResult, managed::{Lease, ManagedContext}, manifest::{HELPER_PATH, PortableRelease, fast_program}, tree};
use super::desktop::{COMMAND, PERMIT_BYTES, READY_BYTES, READY_ENV};

pub struct StagedDesktopUpdate {
    executable: PathBuf,
    directory: PathBuf,
    installation: PathBuf,
    target_version: String,
    target_build: String,
    offer_id: String,
    repair: bool,
    _bound_executable: File,
}

impl StagedDesktopUpdate {
    pub fn launch(&self) -> MaintenanceResult<WaitingDesktopUpdate> {
        let nonce = crate::new_session_id();
        let ready_name = format!("desktop-ready-{}.txt", &nonce[..32]);
        let ready = self.directory.join(&ready_name);
        let mut child = Command::new(&self.executable).arg(COMMAND).arg(&self.installation)
            .arg(&self.target_version).arg(&self.target_build).arg(&self.offer_id)
            .arg(if self.repair { "repair" } else { "upgrade" }).current_dir(&self.directory)
            .env(READY_ENV, &ready_name)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW: the helper supplies its own GUI.
            .spawn().map_err(|_| "maintenance.update.independent_helper_launch_failed")?;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if let Ok(file) = fast_program::open_bound_file(&ready) {
                let mut bytes = Vec::new();
                if file.take((READY_BYTES.len() + 1) as u64).read_to_end(&mut bytes).is_ok() && bytes == READY_BYTES {
                    let _ = std::fs::remove_file(&ready);
                    let permit = child.stdin.take().ok_or("maintenance.update.independent_helper_not_ready")?;
                    return Ok(WaitingDesktopUpdate { permit, _child: child });
                }
            }
            if !matches!(child.try_wait(), Ok(None)) || Instant::now() >= deadline { break; }
            std::thread::sleep(Duration::from_millis(80));
        }
        // The owner has not been approved to exit, so the helper cannot reach a cold commit.
        let _ = child.kill();
        let _ = child.wait();
        Err("maintenance.update.independent_helper_not_ready".into())
    }
}

pub struct WaitingDesktopUpdate { permit: ChildStdin, _child: Child }

impl WaitingDesktopUpdate {
    // Dropping this ticket closes the pipe without permitting acquisition or replacement.
    pub fn allow(mut self) -> MaintenanceResult<()> {
        self.permit.write_all(PERMIT_BYTES).map_err(|_| "maintenance.update.independent_helper_not_ready".into())
    }
}

pub fn stage_desktop_update(context: &ManagedContext, target_version: &str, target_build: &str, offer_id: &str) -> MaintenanceResult<StagedDesktopUpdate> {
    stage(context, target_version, target_build, offer_id, false)
}

pub fn stage_desktop_repair(context: &ManagedContext, target_build: &str, offer_id: &str) -> MaintenanceResult<StagedDesktopUpdate> {
    stage(context, &context.version, target_build, offer_id, true)
}

fn stage(context: &ManagedContext, target_version: &str, target_build: &str, offer_id: &str, repair: bool) -> MaintenanceResult<StagedDesktopUpdate> {
    if !crate::manifest::lower_hex(target_build, 64) || !crate::manifest::lower_hex(offer_id, 64)
        || (target_build == context.build_id) != repair || (target_version == context.version) != repair
        || target_version.len() > 128 || semver::Version::parse(target_version).is_err() {
        return Err("maintenance.update.offer_changed".into());
    }
    let _lease = Lease::acquire(context, "desktop-update-helper.lock")?;
    let release = PortableRelease::read(&context.resource_root)?;
    if release.build_id.as_deref() != Some(&context.build_id) || release.version != context.version {
        return Err("maintenance.update.offer_changed".into());
    }
    const MAX_HELPER_BYTES: u64 = 64 * 1024 * 1024;
    let sealed = release.program_files.iter().find(|entry| entry.path == HELPER_PATH)
        .filter(|entry| (1..=MAX_HELPER_BYTES).contains(&entry.size_bytes) && crate::manifest::lower_hex(&entry.sha256, 64))
        .ok_or("maintenance.managed.control_not_sealed")?;
    let name = format!("desktop-helper-{}", sealed.sha256);
    let owner_root = tree::canonical_root(&context.state_root)?;
    if tree::overlaps(&owner_root, &context.installation_root)? || tree::overlaps(&owner_root, &context.data_root)? {
        return Err("maintenance.update.independent_helper_required".into());
    }
    let directory = owner_root.join(&name);
    let owner = NativeDirectory::open_trusted(&owner_root).map_err(|_| "maintenance.update.helper_stage_unsafe")?;
    let executable = directory.join("yichen-updater.exe");
    if directory.try_exists().map_err(|_| "maintenance.update.helper_stage_unsafe")? {
        let identity = owner.open_directory(OsStr::new(&name)).and_then(|entry| entry.snapshot())
            .map_err(|_| "maintenance.update.helper_stage_unsafe")?.identity;
        owner.open_private_directory(OsStr::new(&name), identity)
            .map_err(|_| "maintenance.update.helper_stage_unsafe")?;
    } else {
        // A cached, independently verified helper can repair the installed helper itself.
        let helper = context.sealed_file(HELPER_PATH, MAX_HELPER_BYTES).map_err(|error| {
            if repair { "maintenance.repair.use_same_build_installer".into() } else { error }
        })?;
        let private = owner.create_private_directory(&name).map_err(|_| "maintenance.update.helper_stage_unsafe")?;
        let mut copy = private.create_staged_file_writer("yichen-updater.exe", helper.len() as u64)
            .map_err(|_| "maintenance.update.helper_stage_failed")?;
        for chunk in helper.chunks(1024 * 1024) {
            copy.write_chunk(chunk).map_err(|_| "maintenance.update.helper_stage_failed")?;
        }
        copy.finish().map_err(|_| "maintenance.update.helper_stage_failed")?;
    }
    let file = bound_helper(&executable, sealed.size_bytes, &sealed.sha256).map_err(|error| {
        if repair { "maintenance.repair.use_same_build_installer".into() } else { error }
    })?;
    Ok(StagedDesktopUpdate { executable, directory, installation: context.installation_root.clone(),
        target_version: target_version.to_owned(), target_build: target_build.to_owned(), offer_id: offer_id.to_owned(),
        repair, _bound_executable: file })
}

fn bound_helper(executable: &std::path::Path, bytes: u64, sha256: &str) -> MaintenanceResult<File> {
    let file = fast_program::open_bound_file(executable)?;
    if file.metadata().map_err(|_| "maintenance.update.helper_stage_unsafe")?.len() != bytes {
        return Err("maintenance.update.staged_helper_changed".into());
    }
    let mut reader = &file;
    let mut check = Sha256::new();
    std::io::copy(&mut reader, &mut check).map_err(|_| "maintenance.update.helper_stage_unsafe")?;
    if format!("{:x}", check.finalize()) != sha256 { return Err("maintenance.update.staged_helper_changed".into()); }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_reuses_only_a_verified_independent_copy_when_installed_helper_is_damaged() {
        let root = std::env::temp_dir().join(format!("yc-helper-test-{}", crate::new_session_id()));
        let installation = root.join("app");
        let helper = installation.join(HELPER_PATH);
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        let user_file = installation.join("data").join("user.txt");
        std::fs::create_dir_all(user_file.parent().unwrap()).unwrap();
        std::fs::write(&user_file, b"keep").unwrap();
        let expected = b"synthetic-good";
        let damaged = b"synthetic-bad!";
        assert_eq!(expected.len(), damaged.len());
        let manifest = serde_json::json!({
            "schema_version":2, "product":"\u{6613}\u{8fb0}", "version":"0.3.0", "platform":"windows-x86_64",
            "executable":"yichen.exe", "data_directory":"data", "distribution":"portable-test-candidate",
            "build_id":"a".repeat(64), "program_files":[{
                "path":HELPER_PATH, "size_bytes":expected.len(), "sha256":format!("{:x}", Sha256::digest(expected))
            }]
        });
        std::fs::write(installation.join(crate::manifest::RELEASE_MANIFEST), serde_json::to_vec(&manifest).unwrap()).unwrap();
        let context = ManagedContext::open(&installation).unwrap();
        let offer = "b".repeat(64);
        let stage = || stage_desktop_repair(&context, &context.build_id, &offer);
        std::fs::write(&helper, damaged).unwrap();
        assert_eq!(stage().err().as_deref(), Some("maintenance.repair.use_same_build_installer"));
        std::fs::write(&helper, expected).unwrap();
        let first = stage().unwrap();
        let independent = first.executable.clone();
        drop(first);
        std::fs::write(&helper, damaged).unwrap();
        let cached = stage().unwrap();
        assert_eq!(cached.executable, independent);
        assert_eq!(&std::fs::read(&helper).unwrap(), damaged);
        drop(cached);
        std::fs::write(&independent, damaged).unwrap();
        assert_eq!(stage().err().as_deref(), Some("maintenance.repair.use_same_build_installer"));
        assert_eq!(&std::fs::read(&independent).unwrap(), damaged);
        assert_eq!(&std::fs::read(&helper).unwrap(), damaged);
        std::fs::remove_file(&independent).unwrap();
        assert_eq!(stage().err().as_deref(), Some("maintenance.repair.use_same_build_installer"));
        assert_eq!(&std::fs::read(user_file).unwrap(), b"keep");
    }
}
