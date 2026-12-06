//! Assemble only the missing CPU roots of a private NSIS candidate, never an installation.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipArchive};

use crate::manifest::{PortableRelease, ReleaseFile, lower_hex, valid_program_path};
use crate::{MaintenanceResult, tree};

pub const CPU_ROOTS: [&str; 2] = [
    "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal",
    "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native",
];
const BUFFER: usize = 1024 * 1024;

pub struct CpuCompanionRequest {
    pub candidate_root: PathBuf,
    pub archive: PathBuf,
    pub sha256: String,
    pub length: u64,
    pub build_id: String,
    pub installer_report: PathBuf,
}

#[derive(Debug, Serialize)]
pub struct CpuCompanionReceipt {
    pub schema_version: u32,
    pub scope: &'static str,
    pub build_id: String,
    pub archive_sha256: String,
    pub archive_length: u64,
    pub extracted_files: usize,
    pub extracted_bytes: u64,
    pub program_inventory_verified: bool,
    pub cpu_sovits_required_files_ready: bool,
    pub model_inference_tested: bool,
}

fn cpu_path(path: &str) -> bool {
    CPU_ROOTS.iter().any(|root| path.strip_prefix(root).is_some_and(|tail| tail.starts_with('/')))
}

pub fn parse(args: &[OsString]) -> MaintenanceResult<CpuCompanionRequest> {
    if args.len() != 13 || args[0] != "prepare-installer-cpu-data" || args[1] != "--candidate-root"
        || args[3] != "--archive" || args[5] != "--sha256" || args[7] != "--length" || args[9] != "--build-id"
        || args[11] != "--installer-report" {
        return Err("maintenance.cpu_companion.arguments_invalid".into());
    }
    Ok(CpuCompanionRequest {
        candidate_root: PathBuf::from(&args[2]), archive: PathBuf::from(&args[4]),
        sha256: args[6].to_str().ok_or("maintenance.cpu_companion.binding_invalid")?.into(),
        length: args[8].to_str().and_then(|value| value.parse().ok()).ok_or("maintenance.cpu_companion.binding_invalid")?,
        build_id: args[10].to_str().ok_or("maintenance.cpu_companion.binding_invalid")?.into(),
        installer_report: PathBuf::from(&args[12]),
    })
}

fn absent(path: &Path) -> MaintenanceResult<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err("maintenance.cpu_companion.destination_conflict".into()),
    }
}

fn verified_archive(request: &CpuCompanionRequest) -> MaintenanceResult<File> {
    tree::canonical_container(request.archive.parent().ok_or("maintenance.cpu_companion.archive_invalid")?)?;
    tree::safe_file(&request.archive)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // Keep the same file handle and disallow replacement/write during verification and extraction.
    }
    let mut file = options.open(&request.archive).map_err(|_| "maintenance.cpu_companion.archive_unreadable")?;
    if file.metadata().map_err(|_| "maintenance.cpu_companion.archive_unreadable")?.len() != request.length {
        return Err("maintenance.cpu_companion.archive_length_mismatch".into());
    }
    let mut digest = Sha256::new();
    let mut buffer = vec![0; BUFFER];
    loop {
        let count = file.read(&mut buffer).map_err(|_| "maintenance.cpu_companion.archive_unreadable")?;
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    if format!("{:x}", digest.finalize()) != request.sha256 {
        return Err("maintenance.cpu_companion.archive_hash_mismatch".into());
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| "maintenance.cpu_companion.archive_unreadable")?;
    Ok(file)
}

fn checked_entries(archive: &mut ZipArchive<File>, directory: &mut File, release: &PortableRelease) -> MaintenanceResult<(BTreeMap<String, ReleaseFile>, u64)> {
    let expected = release.program_files.iter().filter(|file| cpu_path(&file.path))
        .map(|file| (file.path.clone(), file.clone())).collect::<BTreeMap<_, _>>();
    if !CPU_ROOTS.iter().all(|root| expected.keys().any(|name| name.starts_with(&format!("{root}/"))))
        || archive.len() != expected.len() || archive.offset() != 0 || !archive.comment().is_empty() {
        return Err("maintenance.cpu_companion.inventory_mismatch".into());
    }
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    let mut next_header = archive.central_directory_start();
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(|_| "maintenance.cpu_companion.archive_invalid")?;
        let name = file.name();
        let record = expected.get(name).ok_or("maintenance.cpu_companion.path_not_admitted")?;
        if !valid_program_path(name) || !cpu_path(name) || !seen.insert(name.to_lowercase())
            || !file.is_file() || file.encrypted()
            || file.unix_mode().is_some_and(|mode| mode & 0o170000 != 0o100000)
            || !matches!(file.compression(), CompressionMethod::Stored | CompressionMethod::Deflated)
            || file.size() != record.size_bytes || !file.comment().is_empty() {
            return Err("maintenance.cpu_companion.entry_invalid".into());
        }
        // zip's name index deduplicates exact names. Contiguous original central headers also reject hidden duplicates.
        if file.central_header_start() != next_header {
            return Err("maintenance.cpu_companion.duplicate_or_noncanonical_header".into());
        }
        // The library strips parsed ZIP64 extra fields. Read only framing lengths from this same locked file object.
        let mut header = [0u8; 46];
        directory.seek(SeekFrom::Start(next_header)).and_then(|_| directory.read_exact(&mut header))
            .map_err(|_| "maintenance.cpu_companion.archive_invalid")?;
        let width = |offset| u64::from(u16::from_le_bytes([header[offset], header[offset + 1]]));
        if &header[..4] != b"PK\x01\x02" || width(28) != file.name_raw().len() as u64 || width(32) != 0 {
            return Err("maintenance.cpu_companion.archive_invalid".into());
        }
        next_header = next_header.checked_add(46 + width(28) + width(30) + width(32))
            .ok_or("maintenance.cpu_companion.size_overflow")?;
        total = total.checked_add(record.size_bytes).ok_or("maintenance.cpu_companion.size_overflow")?;
    }
    Ok((expected, total))
}

#[cfg(windows)]
fn extract(archive: &mut ZipArchive<File>, root: &Path, expected: &BTreeMap<String, ReleaseFile>) -> MaintenanceResult<()> {
    use yichen_file_native::NativeDirectory;
    let native = NativeDirectory::open_trusted(root).map_err(|error| format!("maintenance.cpu_companion.destination_unsafe:{error}"))?;
    let mut directories = BTreeMap::from([(String::new(), native)]);
    let mut buffer = vec![0; BUFFER];
    for (name, record) in expected {
        let mut parts = name.split('/').collect::<Vec<_>>();
        let leaf = parts.pop().ok_or("maintenance.cpu_companion.entry_invalid")?;
        let mut parent = String::new();
        for part in parts {
            let next = if parent.is_empty() { part.to_string() } else { format!("{parent}/{part}") };
            if !directories.contains_key(&next) {
                let handle = &directories[&parent];
                let child = if cpu_path(&format!("{next}/")) {
                    handle.create_directory(part)
                } else {
                    match handle.open_directory(std::ffi::OsStr::new(part)) {
                        Ok(directory) => Ok(directory),
                        Err(_) => handle.create_directory(part),
                    }
                }.map_err(|_| "maintenance.cpu_companion.destination_conflict")?;
                directories.insert(next.clone(), child);
            }
            parent = next;
        }
        let mut output = directories[&parent].create_file(leaf).map_err(|_| "maintenance.cpu_companion.destination_conflict")?;
        let mut incoming = archive.by_name(name).map_err(|_| "maintenance.cpu_companion.archive_invalid")?;
        let mut written = 0u64;
        loop {
            let count = incoming.read(&mut buffer).map_err(|_| "maintenance.cpu_companion.entry_unreadable")?;
            if count == 0 { break; }
            let next = written.checked_add(count as u64).filter(|next| *next <= record.size_bytes)
                .ok_or("maintenance.cpu_companion.entry_length_mismatch")?;
            output.write_range(written, &buffer[..count]).map_err(|_| "maintenance.cpu_companion.write_failed")?;
            written = next;
        }
        if written != record.size_bytes || output.snapshot().map_err(|_| "maintenance.cpu_companion.write_failed")?.length != written {
            return Err("maintenance.cpu_companion.entry_length_mismatch".into());
        }
        output.sync().map_err(|_| "maintenance.cpu_companion.write_failed")?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn extract(_: &mut ZipArchive<File>, _: &Path, _: &BTreeMap<String, ReleaseFile>) -> MaintenanceResult<()> {
    Err("maintenance.platform_not_supported".into())
}

pub fn prepare(request: &CpuCompanionRequest) -> MaintenanceResult<CpuCompanionReceipt> {
    if !lower_hex(&request.sha256, 64) || !lower_hex(&request.build_id, 64) || request.length == 0 {
        return Err("maintenance.cpu_companion.binding_invalid".into());
    }
    let root = tree::canonical_root(&request.candidate_root)?;
    let temporary = tree::canonical_root(&std::env::temp_dir())?;
    if root == temporary || !root.starts_with(&temporary) || root.file_name() != Some(std::ffi::OsStr::new("payload")) {
        return Err("maintenance.cpu_companion.private_temporary_candidate_required".into());
    }
    let report_parent = tree::canonical_root(request.installer_report.parent().ok_or("maintenance.cpu_companion.report_path_invalid")?)?;
    if Some(report_parent.as_path()) != root.parent() {
        return Err("maintenance.cpu_companion.report_path_invalid".into());
    }
    absent(&request.installer_report)?;
    for reserved in ["data", "resource-data", "active-release.json", "releases", crate::activation::SHORT_RELEASES_DIRECTORY] {
        absent(&root.join(reserved))?;
    }
    let release = PortableRelease::read(&root)?;
    release.validate_update_package()?;
    if release.build_id.as_deref() != Some(&request.build_id) || release.release_channel.as_deref() != Some("internal")
        || release.package_profile.as_deref() != Some("internal") {
        return Err("maintenance.cpu_companion.build_mismatch".into());
    }
    for prefix in CPU_ROOTS { absent(&root.join(prefix))?; }
    let file = verified_archive(request)?;
    let mut directory = file.try_clone().map_err(|_| "maintenance.cpu_companion.archive_unreadable")?;
    let mut archive = ZipArchive::new(file).map_err(|_| "maintenance.cpu_companion.archive_invalid")?;
    let (expected, bytes) = checked_entries(&mut archive, &mut directory, &release)?;
    extract(&mut archive, &root, &expected)?;
    release.verify_program(&root)?;
    let report = crate::dependencies::inspect_dependencies(&root, crate::dependencies::DependencyProfile::Cpu)?;
    crate::dependencies::write_installer_report(&request.installer_report, &report.render_text())?;
    if !report.cpu_sovits_required_files_ready { return Err("maintenance.cpu_companion.required_files_not_ready".into()); }
    Ok(CpuCompanionReceipt { schema_version: 1, scope: "private_temporary_candidate_only_no_activation",
        build_id: request.build_id.clone(), archive_sha256: request.sha256.clone(), archive_length: request.length,
        extracted_files: expected.len(), extracted_bytes: bytes, program_inventory_verified: true,
        cpu_sovits_required_files_ready: true, model_inference_tested: false })
}

#[cfg(all(test, windows))]
mod tests;
