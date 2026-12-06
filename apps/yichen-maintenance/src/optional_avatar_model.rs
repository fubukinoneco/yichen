//! User-requested publisher model. It is not part of the program, startup or repair inventory.
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use crate::{MaintenanceResult, managed::download::{client, https_url}, tree};

pub const PACKAGE: &str = "hiyori";
pub const CATALOG_PATH: &str = "dependency-sources/live2d-optional-model.json";
const LOCK: &[u8] = include_bytes!("../../../architecture/live2d_optional_model.json");
const INVALID: &str = "maintenance.models.source_catalog_invalid";

#[derive(Deserialize)]
struct Lock { id: String, package_id: String, url: String, size_bytes: u64, sha256: String, files: Vec<Leaf> }
#[derive(Deserialize)]
struct Leaf { member: String, path: String, size_bytes: u64, sha256: String }

fn lock() -> MaintenanceResult<Lock> {
    let lock: Lock = serde_json::from_slice(LOCK).map_err(|_| INVALID)?;
    if lock.id != "live2d-hiyori" || lock.package_id != PACKAGE
        || lock.url != "https://cubism.live2d.com/sample-data/bin/hiyori/hiyori_zh-Hans.zip"
        || !(1..=64 * 1024 * 1024).contains(&lock.size_bytes) || lock.files.len() != 18 {
        return Err(INVALID.into());
    }
    let mut names = std::collections::BTreeSet::new();
    for leaf in &lock.files {
        if !names.insert(leaf.path.to_ascii_lowercase()) || leaf.path.split('/').any(|s| s.is_empty()
            || s.starts_with('.') || s.ends_with('.') || !s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)))
            || !(1..=16 * 1024 * 1024).contains(&leaf.size_bytes)
            || leaf.member != if leaf.path == "ReadMe.txt" { "hiyori_pro/ReadMe.txt".to_owned() }
                else { format!("hiyori_pro/runtime/{}", leaf.path) } { return Err(INVALID.into()); }
    }
    Ok(lock)
}

pub fn require_source_catalog(resource_root: &Path) -> MaintenanceResult<()> {
    let path = resource_root.join(CATALOG_PATH);
    tree::canonical_root(path.parent().ok_or(INVALID)?)?;
    tree::safe_file(&path)?;
    if fs::metadata(&path).map_err(|_| INVALID)?.len() != LOCK.len() as u64
        || fs::read(path).map_err(|_| INVALID)? != LOCK { return Err(INVALID.into()); }
    Ok(())
}

pub fn verify_installed(directory: &Path) -> MaintenanceResult<()> {
    for leaf in lock()?.files {
        let path = directory.join(leaf.path);
        tree::canonical_root(path.parent().ok_or(INVALID)?)?;
        tree::safe_file(&path)?;
        read_verified(File::open(path).map_err(|_| INVALID)?, leaf.size_bytes, &leaf.sha256)?;
    }
    Ok(())
}

fn read_verified(reader: impl Read, size: u64, hash: &str) -> MaintenanceResult<Vec<u8>> {
    let mut bytes = Vec::with_capacity(size as usize + 1);
    reader.take(size + 1).read_to_end(&mut bytes).map_err(|_| "maintenance.models.read_failed")?;
    if bytes.len() as u64 != size || format!("{:x}", Sha256::digest(&bytes)) != hash {
        return Err("maintenance.models.content_mismatch".into());
    }
    Ok(bytes)
}

/// The caller owns the final directory and must recheck authorization before publishing it.
pub fn download_to_stage(parent: &Path) -> MaintenanceResult<tempfile::TempDir> {
    tree::canonical_root(parent)?;
    let lock = lock()?;
    let stage = tempfile::Builder::new().prefix(".download-").tempdir_in(parent).map_err(|_| INVALID)?;
    let reply = client()?.get(https_url(&lock.url)?).send().map_err(|_| "maintenance.models.upstream_unavailable")?;
    if reply.status() != reqwest::StatusCode::OK { return Err("maintenance.models.upstream_unavailable".into()); }
    let bytes = read_verified(reply, lock.size_bytes, &lock.sha256)?;
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| INVALID)?;
    for leaf in lock.files {
        // Only fixed destinations from our compiled inventory, never paths chosen by archive entries.
        let dest = stage.path().join(leaf.path);
        let dir = dest.parent().ok_or(INVALID)?;
        fs::create_dir_all(dir).map_err(|_| INVALID)?;
        tree::canonical_root(dir)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(dest).map_err(|_| INVALID)?;
        let member = zip.by_name(&leaf.member).map_err(|_| INVALID)?;
        if !member.is_file() || member.name() != leaf.member || member.size() != leaf.size_bytes { return Err(INVALID.into()); }
        file.write_all(&read_verified(member, leaf.size_bytes, &leaf.sha256)?).map_err(|_| "maintenance.models.stage_write_failed")?;
    }
    Ok(stage)
}

#[cfg(test)]
mod tests {
    #[test]
    fn inventory_contains_one_unchanged_runtime_and_notice_without_editor_files() {
        let lock = super::lock().expect("bound model");
        assert_eq!(lock.files.iter().filter(|f| f.path.ends_with(".model3.json")).count(), 1);
        assert!(lock.files.iter().any(|f| f.path == "ReadMe.txt"));
        assert!(lock.files.iter().all(|f| !f.path.ends_with(".cmo3") && !f.path.ends_with(".can3")));
    }
}
