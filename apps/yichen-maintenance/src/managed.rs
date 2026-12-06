//! Explicit, per-installation maintenance state, outside program slots and user Data.
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use crate::{MaintenanceResult, activation, manifest::PortableRelease, tree};

pub mod deps;
pub(crate) mod download;
pub(crate) mod archive;
pub mod cli;

#[derive(Clone, Debug)]
pub struct ManagedContext {
    pub installation_root: PathBuf,
    pub resource_root: PathBuf,
    pub state_root: PathBuf,
    pub data_root: PathBuf,
    pub build_id: String,
    pub version: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ownership { schema_version: u32, installation_root: PathBuf, base_build_id: String }

impl ManagedContext {
    /// Reads the active descriptor without creating state or probing dependencies.
    pub fn open(installation: &Path) -> MaintenanceResult<Self> {
        let installation = tree::canonical_root(installation)?;
        let base = PortableRelease::read(&installation)?;
        let active = activation::read_active_release(&installation)?;
        let resource = activation::resource_for(&installation, active.as_ref())?;
        let release = PortableRelease::read(&resource)?;
        let build = release.build_id.clone().ok_or("maintenance.managed.sealed_release_required")?;
        if let Some(active) = &active {
            activation::verify_selected_release(active, &release)?;
        } else {
            activation::reject_unowned_slots(&installation)?;
        }
        let digest = crate::installation_digest(&installation);
        let state_root = installation.parent().ok_or("maintenance.managed.parent_required")?.join(format!("yc-{}", &digest[..12]));
        let context = Self { data_root: active.map_or_else(|| installation.join("data"), |a| a.data_root),
            installation_root: installation, resource_root: resource, state_root,
            build_id: build, version: release.version };
        if context.state_root.exists() { context.verify_owner(&base)?; }
        Ok(context)
    }

    fn verify_owner(&self, base: &PortableRelease) -> MaintenanceResult<()> {
        tree::canonical_root(&self.state_root)?;
        let owner: Ownership = read_json(&self.state_root.join("owner.json"), 16 * 1024)?;
        if owner.schema_version != 1 || owner.installation_root != self.installation_root
            || Some(&owner.base_build_id) != base.build_id.as_ref() {
            return Err("maintenance.managed.owner_mismatch".into());
        }
        Ok(())
    }

    pub(crate) fn initialize(&self) -> MaintenanceResult<()> {
        let base = PortableRelease::read(&self.installation_root)?;
        if self.state_root.exists() { return self.verify_owner(&base); }
        fs::create_dir(&self.state_root).map_err(|_| "maintenance.managed.state_create_failed")?;
        tree::canonical_root(&self.state_root)?;
        tree::write_json(&self.state_root.join("owner.json"), &Ownership { schema_version: 1,
            installation_root: self.installation_root.clone(),
            base_build_id: base.build_id.ok_or("maintenance.managed.sealed_release_required")? })
    }

    pub(crate) fn directory(&self, relative: &str) -> MaintenanceResult<PathBuf> {
        self.initialize()?;
        let mut current = self.state_root.clone();
        for part in relative.split('/') {
            if !safe_name(part) { return Err("maintenance.managed.path_invalid".into()); }
            current.push(part);
            if !current.exists() { fs::create_dir(&current).map_err(|_| "maintenance.managed.directory_failed")?; }
            tree::canonical_root(&current)?;
        }
        Ok(current)
    }

    /// Verify just the sealed control file, not the entire program on a cache read.
    pub(crate) fn sealed_file(&self, relative: &str, max: u64) -> MaintenanceResult<Vec<u8>> {
        let release = PortableRelease::read(&self.resource_root)?;
        if release.build_id.as_deref() != Some(&self.build_id) { return Err("maintenance.managed.active_build_changed".into()); }
        let file = release.program_files.iter().find(|file| file.path == relative)
            .ok_or("maintenance.managed.control_not_sealed")?;
        let path = self.resource_root.join(relative);
        let bytes = read_bytes(&path, max)?;
        use sha2::{Digest, Sha256};
        if file.size_bytes != bytes.len() as u64 || format!("{:x}", Sha256::digest(&bytes)) != file.sha256 {
            return Err("maintenance.managed.control_integrity_failed".into());
        }
        Ok(bytes)
    }
}

pub(crate) fn safe_name(value: &str) -> bool {
    !value.is_empty() && value.len() <= 180 && !value.ends_with(['.', ' '])
        && value.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+'))
        && value != "." && value != ".."
        && !matches!(value.split('.').next().unwrap_or("").to_ascii_uppercase().as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9")
}

pub(crate) fn read_bytes(path: &Path, max: u64) -> MaintenanceResult<Vec<u8>> {
    if let Some(parent) = path.parent() { tree::canonical_root(parent)?; }
    tree::safe_file(path)?;
    if fs::metadata(path).map_err(|_| "maintenance.managed.unreadable")?.len() > max {
        return Err("maintenance.managed.file_too_large".into());
    }
    fs::read(path).map_err(|_| "maintenance.managed.unreadable".into())
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path, max: u64) -> MaintenanceResult<T> {
    serde_json::from_slice(&read_bytes(path, max)?).map_err(|_| "maintenance.managed.record_invalid".into())
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().try_into().unwrap_or(u64::MAX)
}

pub(crate) struct Lease { _file: File }
impl Lease {
    pub(crate) fn acquire(context: &ManagedContext, name: &str) -> MaintenanceResult<Self> {
        if !safe_name(name) { return Err("maintenance.managed.lock_invalid".into()); }
        let path = context.directory("locks")?.join(name);
        if path.exists() { tree::plain_file(&path)?; }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        { use std::os::windows::fs::OpenOptionsExt; options.share_mode(0); }
        #[cfg(not(windows))]
        { return Err("maintenance.managed.windows_required".into()); }
        #[cfg(windows)]
        {
            let file = options.open(path).map_err(|_| "maintenance.managed.operation_busy")?;
            if winapi_util::file::information(&file).map_err(|_| "maintenance.managed.lock_invalid")?.number_of_links() != 1 {
                return Err("maintenance.managed.lock_invalid".into());
            }
            Ok(Self { _file: file })
        }
    }
}
