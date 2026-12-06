use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use yichen_file_native::NativeDirectory;

use crate::manifest::{PortableRelease, fast_program, lower_hex, valid_program_path};
use crate::{MaintenanceResult, tree};

const RUNTIME: &str = "runtime/webview2";
const RECEIPT: &str = "runtime/webview2-runtime-manifest.json";
const SELECTION: &str = "runtime/webview2-selection.json";
const INVALID: &str = "maintenance.webview2_acl.runtime_receipt_invalid";
const INVALID_SELECTION: &str = "maintenance.webview2_acl.selection_invalid";

#[derive(Deserialize)]
struct RuntimeSelection {
    schema_version: u32,
    platform: String,
    distribution_mode: String,
    required_version: String,
    channel: String,
}

#[derive(Deserialize)]
struct RuntimeReceipt {
    schema_version: u32,
    runtime_id: String,
    runtime_version: String,
    platform: String,
    distribution_mode: String,
    file_count: usize,
    total_bytes: u64,
    files: Vec<RuntimeFile>,
}

#[derive(Deserialize)]
struct RuntimeFile {
    path: String,
    length: u64,
    sha256: String,
}

struct RuntimePlan {
    version: [u32; 4],
    files: BTreeMap<String, u64>,
}

pub(crate) fn prepare_managed_runtime(
    root: &Path,
    release: &PortableRelease,
) -> MaintenanceResult<()> {
    let required = NativeDirectory::windows10_appcontainer_rx_required()
        .map_err(|error| format!("maintenance.webview2_acl.os_version:{error}"))?;
    configure_when_needed(
        required,
        || load_plan(root, release),
        |plan| {
            let owner = NativeDirectory::open_trusted(root)
                .map_err(|error| format!("maintenance.webview2_acl.program_root:{error}"))?;
            let identity = owner
                .snapshot()
                .map_err(|error| format!("maintenance.webview2_acl.program_root:{error}"))?;
            owner
                .prepare_fixed_webview2_appcontainer_read_execute(identity, plan.version)
                .map_err(|error| format!("maintenance.webview2_acl.preflight:{error}"))?
                .ok_or_else(|| "maintenance.webview2_acl.os_version_changed".into())
        },
        |grant| {
            grant
                .apply()
                .map(|_| ())
                .map_err(|error| format!("maintenance.webview2_acl.apply:{error}"))
        },
    )
}

fn configure_when_needed<T>(
    required: bool,
    load: impl FnOnce() -> MaintenanceResult<Option<RuntimePlan>>,
    prepare: impl FnOnce(&RuntimePlan) -> MaintenanceResult<T>,
    apply: impl FnOnce(T) -> MaintenanceResult<()>,
) -> MaintenanceResult<()> {
    if !required {
        return Ok(());
    }
    let Some(plan) = load()? else {
        return Ok(());
    };
    // The native capability can only be returned after every runtime member's
    // identity/DACL/deny-order preflight; nothing is published on failure here.
    let grant = prepare(&plan)?;
    apply(grant)
}

fn load_plan(root: &Path, release: &PortableRelease) -> MaintenanceResult<Option<RuntimePlan>> {
    let has_runtime = release.program_files.iter().any(|file| {
        file.path == RECEIPT || file.path.starts_with("runtime/webview2/")
    });
    if !has_runtime && !release.program_files.iter().any(|file| file.path == SELECTION) {
        return Ok(None);
    }
    // The independently verified target can have a newer runtime than the helper.
    tree::safe_directory(&root.join("runtime"))?;
    let selection = sealed_bytes(root, release, SELECTION, 64 * 1024, INVALID_SELECTION)?;
    let selection: RuntimeSelection = serde_json::from_slice(&selection).map_err(|_| INVALID_SELECTION)?;
    if selection.schema_version != 1
        || selection.platform != "windows-x86_64"
        || parse_version(&selection.required_version).is_none()
        || !matches!(selection.channel.as_str(), "stable" | "beta" | "dev" | "canary")
    {
        return Err(INVALID_SELECTION.into());
    }
    match selection.distribution_mode.as_str() {
        "system_registered" if !has_runtime => return Ok(None),
        "fixed_version" | "bundled_preview" if has_runtime => {}
        _ => return Err(INVALID_SELECTION.into()),
    }
    let raw = sealed_bytes(root, release, RECEIPT, 16 * 1024 * 1024, INVALID)?;
    let Some(plan) = receipt_plan(release, &raw, &selection)? else {
        return Ok(None);
    };
    if runtime_files(&root.join(RUNTIME))? != plan.files {
        return Err("maintenance.webview2_acl.runtime_inventory_changed".into());
    }
    Ok(Some(plan))
}

fn sealed_bytes(
    root: &Path, release: &PortableRelease, relative: &str, limit: u64, invalid: &'static str,
) -> MaintenanceResult<Vec<u8>> {
    let declared = release.program_files.iter().find(|file| file.path == relative)
        .filter(|file| (1..=limit).contains(&file.size_bytes)).ok_or(invalid)?;
    let file = fast_program::open_bound_file(&root.join(relative)).map_err(|_| invalid)?;
    let mut raw = Vec::new();
    file.take(declared.size_bytes + 1).read_to_end(&mut raw).map_err(|_| invalid)?;
    if raw.len() as u64 != declared.size_bytes || format!("{:x}", Sha256::digest(&raw)) != declared.sha256 {
        return Err(invalid.into());
    }
    Ok(raw)
}

fn receipt_plan(
    release: &PortableRelease, raw: &[u8], selection: &RuntimeSelection,
) -> MaintenanceResult<Option<RuntimePlan>> {
    let receipt: RuntimeReceipt = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    let version = parse_version(&receipt.runtime_version).ok_or(INVALID)?;
    if receipt.schema_version != 1
        || receipt.runtime_id != "webview2"
        || receipt.platform != "windows-x86_64"
        || !matches!(
            receipt.distribution_mode.as_str(),
            "fixed_version" | "bundled_preview"
        )
    {
        return Err(INVALID.into());
    }
    if receipt.runtime_version != selection.required_version {
        return Err("maintenance.webview2_acl.selection_version_mismatch".into());
    }
    if receipt.distribution_mode != selection.distribution_mode {
        return Err(INVALID_SELECTION.into());
    }
    if version[0] < 120 {
        return Ok(None);
    }
    if receipt.files.is_empty()
        || receipt.files.len() > 100_000
        || receipt.file_count != receipt.files.len()
    {
        return Err(INVALID.into());
    }
    let mut files = BTreeMap::new();
    let mut aliases = BTreeSet::new();
    let mut total = 0u64;
    for file in &receipt.files {
        let full = format!("{RUNTIME}/{}", file.path);
        if !valid_program_path(&full)
            || !lower_hex(&file.sha256, 64)
            || !aliases.insert(file.path.to_ascii_lowercase())
        {
            return Err(INVALID.into());
        }
        let sealed = release
            .program_files
            .iter()
            .find(|entry| entry.path == full)
            .ok_or(INVALID)?;
        if sealed.size_bytes != file.length || sealed.sha256 != file.sha256 {
            return Err(INVALID.into());
        }
        files.insert(file.path.clone(), file.length);
        total = total.checked_add(file.length).ok_or(INVALID)?;
    }
    if total != receipt.total_bytes
        || files.len()
            != release
                .program_files
                .iter()
                .filter(|entry| entry.path.starts_with("runtime/webview2/"))
                .count()
        || !files.contains_key("msedgewebview2.exe")
        || !files.contains_key("msedge.dll")
    {
        return Err(INVALID.into());
    }
    Ok(Some(RuntimePlan { version, files }))
}

fn parse_version(value: &str) -> Option<[u32; 4]> {
    let parts = value
        .split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            part.parse::<u32>().ok()
        })
        .collect::<Option<Vec<_>>>()?;
    parts.try_into().ok()
}

fn runtime_files(root: &Path) -> MaintenanceResult<BTreeMap<String, u64>> {
    let mut files = BTreeMap::new();
    let mut aliases = BTreeSet::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let directory = root.join(&relative);
        tree::safe_directory(&directory)?;
        for entry in
            fs::read_dir(directory).map_err(|_| "maintenance.webview2_acl.runtime_unreadable")?
        {
            let path = entry
                .map_err(|_| "maintenance.webview2_acl.runtime_unreadable")?
                .path();
            let relative = path.strip_prefix(root).map_err(|_| INVALID)?;
            let name = relative.to_str().ok_or(INVALID)?.replace('\\', "/");
            if !valid_program_path(&format!("{RUNTIME}/{name}"))
                || !aliases.insert(name.to_ascii_lowercase())
                || aliases.len() > 100_000
            {
                return Err(INVALID.into());
            }
            let metadata = fs::symlink_metadata(&path).map_err(|_| INVALID)?;
            if metadata.is_dir() {
                tree::safe_directory(&path)?;
                pending.push(relative.to_path_buf());
            } else {
                tree::safe_file(&path)?;
                files.insert(name, metadata.len());
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests;
