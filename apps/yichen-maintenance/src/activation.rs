use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::{PortableRelease, lower_hex};
use crate::{MaintenanceResult, PENDING_FILE, tree};

pub const ACTIVE_RELEASE_FILE: &str = "active-release.json";
pub const RELEASES_DIRECTORY: &str = "releases";
pub const SHORT_RELEASES_DIRECTORY: &str = ".r";
pub const SHORT_STARTUP_PROTOCOL: u32 = 2;
pub(crate) const SHORT_SLOT_LEN: usize = 16;
pub(crate) const ROOT_SCRIPTS: [&str; 4] = ["check-deps.bat", "update-deps.bat", "update.bat", "maintenance.ps1"];
pub(crate) const DESCRIPTOR_LIMIT: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveRelease {
    pub schema_version: u32,
    pub installation_root: PathBuf,
    pub data_root: PathBuf,
    pub base_build_id: String,
    #[serde(deserialize_with = "required_nullable_build")]
    pub active_build_id: Option<String>,
    #[serde(deserialize_with = "required_nullable_build")]
    pub previous_build_id: Option<String>,
    pub session_id: String,
}

fn required_nullable_build<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

#[derive(Clone, Debug)]
pub struct StartupContext {
    pub installation_root: PathBuf,
    pub resource_root: PathBuf,
    pub data_root: PathBuf,
    pub forward_to_active: bool,
    pub use_explicit_data_root: bool,
}

pub fn read_active_release(installation: &Path) -> MaintenanceResult<Option<ActiveRelease>> {
    read_active_record(installation).map(|record| record.map(|(value, _)| value))
}

pub(crate) fn read_active_record(installation: &Path) -> MaintenanceResult<Option<(ActiveRelease, Vec<u8>)>> {
    let path = installation.join(ACTIVE_RELEASE_FILE);
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("maintenance.activation_unreadable".into()),
    }
    tree::safe_file(&path)?;
    if fs::metadata(&path).map_err(|_| "maintenance.activation_unreadable")?.len() > DESCRIPTOR_LIMIT {
        return Err("maintenance.activation_invalid".into());
    }
    let bytes = fs::read(path).map_err(|_| "maintenance.activation_unreadable")?;
    let value = decode_descriptor(&bytes)?;
    validate_descriptor(installation, &value)?;
    Ok(Some((value, bytes)))
}

pub(crate) fn decode_descriptor(bytes: &[u8]) -> MaintenanceResult<ActiveRelease> {
    if bytes.len() as u64 > DESCRIPTOR_LIMIT { return Err("maintenance.activation_invalid".into()); }
    serde_json::from_slice(bytes).map_err(|_| "maintenance.activation_invalid".into())
}

pub(crate) fn validate_descriptor(installation: &Path, value: &ActiveRelease) -> MaintenanceResult<()> {
    if !matches!(value.schema_version, 1 | SHORT_STARTUP_PROTOCOL)
        || !lower_hex(&value.base_build_id, 64) || !lower_hex(&value.session_id, 64)
        || value.active_build_id.as_ref().is_some_and(|id| !lower_hex(id, 64))
        || value.previous_build_id.as_ref().is_some_and(|id| !lower_hex(id, 64))
        || value.active_build_id.as_ref().is_some_and(|id| value.previous_build_id.as_ref() == Some(id))
        || value.active_build_id.is_none() && value.previous_build_id.is_some()
        || tree::canonical_root(installation)? != value.installation_root
        || tree::canonical_root(&value.data_root)? != value.data_root {
        return Err("maintenance.activation_scope_invalid".into());
    }
    let base = PortableRelease::read(installation)?;
    if base.build_id.as_deref() != Some(value.base_build_id.as_str()) {
        return Err("maintenance.activation_base_build_changed".into());
    }
    if value.schema_version == SHORT_STARTUP_PROTOCOL
        && base.startup_protocol() != Some(SHORT_STARTUP_PROTOCOL)
        && !(value.active_build_id.is_some() && crate::manifest::short_reviewed::legacy_base(&base))
    {
        return Err("maintenance.activation_base_protocol_invalid".into());
    }
    if tree::overlaps(installation, &value.data_root)? && value.data_root != installation.join("data") {
        return Err("maintenance.activation_data_authority_invalid".into());
    }
    Ok(())
}

pub(crate) fn slot_path(installation: &Path, protocol: u32, build: &str) -> MaintenanceResult<PathBuf> {
    if !lower_hex(build, 64) { return Err("maintenance.activation_build_invalid".into()); }
    match protocol {
        1 => Ok(installation.join(RELEASES_DIRECTORY).join(build)),
        SHORT_STARTUP_PROTOCOL => Ok(installation.join(SHORT_RELEASES_DIRECTORY).join(&build[..SHORT_SLOT_LEN])),
        _ => Err("maintenance.activation_contract_invalid".into()),
    }
}

pub(crate) fn resource_path(installation: &Path, descriptor: Option<&ActiveRelease>) -> MaintenanceResult<PathBuf> {
    match descriptor.and_then(|value| value.active_build_id.as_deref().map(|id| (value.schema_version, id))) {
        Some((protocol, build)) => slot_path(installation, protocol, build),
        None => Ok(installation.to_path_buf()),
    }
}

pub(crate) fn resource_for(installation: &Path, descriptor: Option<&ActiveRelease>) -> MaintenanceResult<PathBuf> {
    let root = resource_path(installation, descriptor)?;
    let canonical = tree::canonical_root(&root)?;
    if canonical != root { return Err("maintenance.activation_resource_scope_invalid".into()); }
    Ok(root)
}

pub(crate) fn verify_selected_release(value: &ActiveRelease, release: &PortableRelease) -> MaintenanceResult<()> {
    let expected = value.active_build_id.as_ref().unwrap_or(&value.base_build_id);
    if release.build_id.as_ref() != Some(expected) || release.startup_protocol() != Some(value.schema_version) {
        return Err("maintenance.activation_build_changed".into());
    }
    Ok(())
}

pub(crate) fn reject_unowned_slots(installation: &Path) -> MaintenanceResult<()> {
    for control in [installation.join(RELEASES_DIRECTORY), installation.join(SHORT_RELEASES_DIRECTORY),
        installation.join(ACTIVE_RELEASE_FILE).with_extension("next.json")] {
        match fs::symlink_metadata(control) {
            Ok(_) => return Err("maintenance.unowned_activation_material_requires_preservation".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("maintenance.activation_unreadable".into()),
        }
    }
    Ok(())
}

pub fn resolve_startup(executable: &Path, explicit_data_root: Option<&Path>) -> MaintenanceResult<StartupContext> {
    tree::safe_file(executable)?;
    let executable = executable.canonicalize().map_err(|_| "maintenance.executable_unavailable")?;
    let resource = executable.parent().ok_or("maintenance.program_root_unavailable")?.to_path_buf();
    let is_version = resource.parent().and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case(RELEASES_DIRECTORY)
            || name.eq_ignore_ascii_case(SHORT_RELEASES_DIRECTORY));
    let installation = if is_version {
        resource.parent().and_then(Path::parent).ok_or("maintenance.activation_scope_invalid")?.to_path_buf()
    } else { resource.clone() };
    let descriptor = read_active_release(&installation)?;
    let use_explicit_data_root = descriptor.is_some() || explicit_data_root.is_some();
    let (active, data_root) = match descriptor {
        Some(value) => {
            let active = resource_for(&installation, Some(&value))?;
            let release = PortableRelease::read(&active)?;
            verify_selected_release(&value, &release)?;
            if let Some(explicit) = explicit_data_root {
                if tree::canonical_root(explicit)? != value.data_root {
                    return Err("maintenance.activation_data_authority_changed".into());
                }
            }
            (active, value.data_root)
        }
        None if is_version => return Err("maintenance.activation_descriptor_required".into()),
        None => {
            reject_unowned_slots(&installation).map_err(|error|
                if error == "maintenance.unowned_activation_material_requires_preservation" {
                    "maintenance.activation_descriptor_required".into()
                } else { error })?;
            (resource.clone(), explicit_data_root.map_or_else(|| installation.join("data"), Path::to_path_buf))
        }
    };
    if is_version && resource != active { return Err("maintenance.inactive_release_startup_blocked".into()); }
    // This check precedes materialization, identity bootstrap and every background owner.
    require_no_pending(&data_root)?;
    Ok(StartupContext { installation_root: installation, forward_to_active: resource != active,
        resource_root: active, data_root, use_explicit_data_root })
}

pub fn recheck_startup(executable: &Path, expected: &StartupContext) -> MaintenanceResult<()> {
    let current = resolve_startup(executable, Some(&expected.data_root))?;
    if current.installation_root != expected.installation_root || current.resource_root != expected.resource_root
        || current.forward_to_active || current.data_root != expected.data_root {
        return Err("maintenance.startup_activation_changed_retry".into());
    }
    Ok(())
}

pub fn require_no_pending(data: &Path) -> MaintenanceResult<()> {
    match fs::symlink_metadata(data.join(PENDING_FILE)) {
        Ok(_) => Err("maintenance.pending_startup_blocked_use_independent_helper".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("maintenance.pending_state_unavailable".into()),
    }
}

pub(crate) fn verify_resource_scope(installation: &Path, resource: &Path, data: &Path) -> MaintenanceResult<Option<ActiveRelease>> {
    let active = read_active_release(installation)?;
    match active.as_ref() {
        Some(value) => {
            if resource_for(installation, Some(value))? != resource || value.data_root != data {
                return Err("maintenance.activation_scope_mismatch".into());
            }
        }
        None if installation == resource => reject_unowned_slots(installation)?,
        None => return Err("maintenance.activation_descriptor_required".into()),
    }
    Ok(active)
}

pub(crate) fn write_active_release(installation: &Path, value: &ActiveRelease) -> MaintenanceResult<()> {
    validate_descriptor(installation, value)?;
    let path = installation.join(ACTIVE_RELEASE_FILE);
    if value.schema_version == SHORT_STARTUP_PROTOCOL { tree::durable_write_json(&path, value) }
    else { tree::atomic_write_json(&path, value) }
}

pub(crate) fn inspect_short_slot(installation: &Path, build: &str, previous: Option<&ActiveRelease>) -> MaintenanceResult<()> {
    let slot = slot_path(installation, SHORT_STARTUP_PROTOCOL, build)?;
    let root = slot.parent().ok_or("maintenance.release_slot_unavailable")?;
    let next = installation.join(ACTIVE_RELEASE_FILE).with_extension("next.json");
    match fs::symlink_metadata(next) {
        Ok(_) => return Err("maintenance.unowned_activation_material_requires_preservation".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("maintenance.activation_unreadable".into()),
    }
    let current = previous.filter(|value| value.schema_version == SHORT_STARTUP_PROTOCOL)
        .and_then(|value| value.active_build_id.as_deref());
    let entries = match fs::symlink_metadata(root) {
        Ok(_) if previous.is_some_and(|value| value.schema_version == SHORT_STARTUP_PROTOCOL) => slot_entries(root)?,
        Ok(_) => return Err("maintenance.unknown_release_material_requires_preservation".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && current.is_none() => return Ok(()),
        Err(_) => return Err("maintenance.release_slot_unavailable".into()),
    };
    if entries.iter().any(|entry| entry.file_name().eq_ignore_ascii_case(slot.file_name().unwrap_or_default())) {
        return Err("maintenance.release_slot_already_exists".into());
    }
    if entries.len() >= 2 { return Err("maintenance.release_retention_action_required".into()); }
    for entry in &entries {
        let expected = current.ok_or("maintenance.unknown_release_material_requires_preservation")?;
        if entry.file_name() != &expected[..SHORT_SLOT_LEN] {
            return Err("maintenance.unknown_release_material_requires_preservation".into());
        }
        tree::safe_directory(&entry.path())?;
    }
    if current.is_some() && entries.is_empty() { return Err("maintenance.release_slot_unavailable".into()); }
    Ok(())
}

fn slot_entries(root: &Path) -> MaintenanceResult<Vec<fs::DirEntry>> {
    if tree::canonical_root(root)? != root { return Err("maintenance.activation_resource_scope_invalid".into()); }
    fs::read_dir(root).map_err(|_| "maintenance.release_slot_unavailable")?
        .collect::<Result<Vec<_>, _>>().map_err(|_| "maintenance.release_slot_unavailable".into())
}

pub(crate) fn prepare_release_slot(installation: &Path, protocol: u32, build: &str) -> MaintenanceResult<PathBuf> {
    let slot = slot_path(installation, protocol, build)?;
    let root = slot.parent().ok_or("maintenance.release_slot_unavailable")?;
    if protocol == SHORT_STARTUP_PROTOCOL {
        inspect_short_slot(installation, build, read_active_release(installation)?.as_ref())?;
    }
    if !root.exists() { fs::create_dir(root).map_err(|_| "maintenance.release_slot_unavailable")?; }
    // Retention is explicit. Never delete an unknown or previously failed release to make room.
    let existing = slot_entries(root)?;
    if existing.len() >= 2 { return Err("maintenance.release_retention_action_required".into()); }
    let length = if protocol == SHORT_STARTUP_PROTOCOL { SHORT_SLOT_LEN } else { 64 };
    for entry in existing {
        if !entry.file_name().to_str().is_some_and(|id| lower_hex(id, length)) {
            return Err("maintenance.unknown_release_material_requires_preservation".into());
        }
        tree::safe_directory(&entry.path())?;
    }
    fs::create_dir(&slot).map_err(|_| "maintenance.release_slot_already_exists")?;
    Ok(slot)
}
