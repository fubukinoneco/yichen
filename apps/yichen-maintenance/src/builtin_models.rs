//! Exact optional model leaves, separate from the signed framework inventory.
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::MaintenanceResult;
use crate::manifest::{PortableRelease, ReleaseFile, fast_program, lower_hex};

pub(crate) const CATALOG: &str = "runtime/maintenance/builtin-model-assets.json";
pub(crate) use yichen_runtime::BUILTIN_MODEL_DIRECTORY as ROOT;
// Only an old development build wrote this in a version slot.
pub(crate) const CARRIED: &str = "runtime/maintenance/builtin-models-inherited.json";
pub(crate) const MAX_CATALOG: u64 = 256 * 1024;
const INVALID: &str = "maintenance.builtin_models.catalog_invalid";

#[derive(Deserialize)]
struct LockedPaths {
    files: Vec<LockedPath>,
}

#[derive(Deserialize)]
struct LockedPath {
    path: String,
}

fn paths() -> &'static BTreeSet<String> {
    static PATHS: OnceLock<BTreeSet<String>> = OnceLock::new();
    PATHS.get_or_init(|| {
        serde_json::from_str::<LockedPaths>(include_str!("../../../architecture/windows_builtin_model_assets.json"))
            .expect("checked in model ownership inventory")
            .files.into_iter().map(|row| row.path).collect()
    })
}

pub(crate) fn stock_path(path: &str) -> bool { paths().contains(path) }

pub(crate) fn stable_relative(path: &str) -> Option<&str> {
    stock_path(path).then(|| yichen_runtime::builtin_model_storage_relpath(path)).flatten()
}

pub(crate) fn root_member(path: &str) -> bool {
    path.split('/').next().is_some_and(|first| first.trim_end_matches(['.', ' ']).eq_ignore_ascii_case(ROOT))
}

pub(crate) fn stock_path_or_alias(path: &str) -> bool {
    static FOLDED: OnceLock<BTreeSet<String>> = OnceLock::new();
    FOLDED.get_or_init(|| paths().iter().map(|name| name.to_ascii_lowercase()).collect())
        .contains(&path.to_ascii_lowercase())
}

pub(crate) fn legacy_files(release: &PortableRelease) -> Vec<ReleaseFile> {
    release.program_files.iter().filter(|file| stock_path(&file.path)).cloned().collect()
}

pub(crate) fn detached_member(release: &PortableRelease, path: &str) -> bool {
    (stock_path(path) || path == CARRIED) && release.has_detached_builtin_models()
}

pub(crate) fn optional_installed_member(release: &PortableRelease, path: &str, detach_legacy: bool) -> bool {
    detached_member(release, path) || (detach_legacy && stock_path(path)
        && release.program_files.iter().any(|row| row.path == path))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema_version: u32,
    kind: String,
    files: Vec<ModelFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelFile {
    path: String,
    size_bytes: u64,
    sha256: String,
}

pub(crate) fn decode_catalog(raw: &[u8]) -> MaintenanceResult<Vec<ReleaseFile>> {
    if raw.len() as u64 > MAX_CATALOG { return Err(INVALID.into()); }
    let catalog: Catalog = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    if catalog.schema_version != 1 || catalog.kind != "yichen_builtin_model_assets"
        || !catalog.files.iter().map(|file| &file.path).eq(paths().iter())
        || catalog.files.iter().any(|file| file.size_bytes == 0 || !lower_hex(&file.sha256, 64)) {
        return Err(INVALID.into());
    }
    Ok(catalog.files.into_iter().map(|row| ReleaseFile {
        path: row.path, size_bytes: row.size_bytes, sha256: row.sha256,
    }).collect())
}

pub(crate) fn bind_catalog(release: &PortableRelease, raw: &[u8]) -> MaintenanceResult<Vec<ReleaseFile>> {
    let row = release.program_files.iter().find(|row| row.path == CATALOG).ok_or(INVALID)?;
    if raw.len() as u64 != row.size_bytes || format!("{:x}", Sha256::digest(raw)) != row.sha256 {
        return Err(INVALID.into());
    }
    decode_catalog(raw)
}

pub(crate) fn read_catalog(release: &PortableRelease, root: &Path) -> MaintenanceResult<Vec<ReleaseFile>> {
    let mut bytes = Vec::new();
    fast_program::open_bound_file(&root.join(CATALOG))?.take(MAX_CATALOG + 1)
        .read_to_end(&mut bytes).map_err(|_| INVALID)?;
    bind_catalog(release, &bytes)
}

mod preservation;
pub(crate) use preservation::ModelMove;
#[cfg(windows)]
pub(crate) use preservation::prepare_model_move;

#[cfg(all(test, windows))]
pub(crate) mod tests;
