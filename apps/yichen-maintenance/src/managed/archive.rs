//! ZIP extraction for separately authenticated complete archives, not installer CPU payloads.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use zip::{ZipArchive, CompressionMethod};
use crate::{MaintenanceResult, tree};

mod python_tar;
pub(crate) use python_tar::extract_python_tar;

pub(crate) fn relative_path(name: &str) -> bool {
    name.len() <= 1024 && !name.chars().any(char::is_control)
        && (crate::manifest::valid_program_path(name) || name == crate::manifest::RELEASE_MANIFEST)
}

pub(crate) fn require_space(root: &Path, bytes: u64) -> MaintenanceResult<()> {
    #[cfg(windows)]
    {
        let directory = yichen_file_native::NativeDirectory::open_trusted(root).map_err(|_| "maintenance.space.unavailable")?;
        if directory.available_to_caller_space().map_err(|_| "maintenance.space.unavailable")?.available_to_caller < bytes {
            return Err("maintenance.space.insufficient".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    { let _ = (root, bytes); Err("maintenance.platform_not_supported".into()) }
}

fn verified_archive(source: &Path, destination: &Path, expected_sha256: &str) -> MaintenanceResult<File> {
    use sha2::{Digest, Sha256};
    tree::canonical_root(source.parent().ok_or("maintenance.archive.unreadable")?)?;
    tree::safe_file(source)?;
    tree::canonical_root(destination)?;
    if std::fs::read_dir(destination).map_err(|_| "maintenance.archive.destination_invalid")?.next().is_some() {
        return Err("maintenance.archive.destination_not_empty".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    { use std::os::windows::fs::OpenOptionsExt; options.share_mode(1); }
    let mut input = options.open(source).map_err(|_| "maintenance.archive.unreadable")?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let count = input.read(&mut buffer).map_err(|_| "maintenance.archive.unreadable")?;
        if count == 0 { break; }
        hash.update(&buffer[..count]);
    }
    if format!("{:x}", hash.finalize()) != expected_sha256 { return Err("maintenance.archive.integrity_failed".into()); }
    input.seek(SeekFrom::Start(0)).map_err(|_| "maintenance.archive.unreadable")?;
    Ok(input)
}

pub(crate) fn extract_zip(source: &Path, destination: &Path, max_expanded: u64, expected_sha256: &str) -> MaintenanceResult<()> {
    let input = verified_archive(source, destination, expected_sha256)?;
    let mut framing = input.try_clone().map_err(|_| "maintenance.archive.unreadable")?;
    let mut archive = ZipArchive::new(input).map_err(|_| "maintenance.archive.invalid")?;
    if archive.is_empty() || archive.len() > 250_000 || archive.offset() != 0 || !archive.comment().is_empty() {
        return Err("maintenance.archive.invalid".into());
    }
    let mut entries = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    let mut next_header = archive.central_directory_start();
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|_| "maintenance.archive.invalid")?;
        let name = entry.name().trim_end_matches('/');
        let expected_kind = if entry.is_dir() { 0o040000 } else { 0o100000 };
        if !relative_path(name) || !seen.insert(name.to_lowercase()) || entry.encrypted()
            || entry.unix_mode().is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != expected_kind)
            || !matches!(entry.compression(), CompressionMethod::Stored | CompressionMethod::Deflated)
            || !entry.comment().is_empty() || entry.central_header_start() != next_header {
            return Err("maintenance.archive.entry_not_admitted".into());
        }
        let mut header = [0u8; 46];
        framing.seek(SeekFrom::Start(next_header)).and_then(|_| framing.read_exact(&mut header)).map_err(|_| "maintenance.archive.invalid")?;
        let width = |at| u64::from(u16::from_le_bytes([header[at], header[at+1]]));
        if &header[..4] != b"PK\x01\x02" || width(28) != entry.name_raw().len() as u64 || width(32) != 0 {
            return Err("maintenance.archive.invalid".into());
        }
        next_header = next_header.checked_add(46 + width(28) + width(30) + width(32)).ok_or("maintenance.archive.too_large")?;
        total = total.checked_add(entry.size()).filter(|n| *n <= max_expanded).ok_or("maintenance.archive.too_large")?;
        if !entry.is_dir() { entries.insert(entry.name().to_owned(), entry.size()); }
    }
    #[cfg(windows)]
    {
        use yichen_file_native::NativeDirectory;
        let native = NativeDirectory::open_trusted(destination).map_err(|error| format!("maintenance.archive.destination_invalid:{error}"))?;
        let mut directories = BTreeMap::from([(String::new(), native)]);
        let mut buffer = vec![0u8; 1024 * 1024];
        for (name, size) in entries {
            let mut parts = name.split('/').collect::<Vec<_>>();
            let leaf = parts.pop().ok_or("maintenance.archive.entry_not_admitted")?;
            let mut parent = String::new();
            for part in parts {
                let next = if parent.is_empty() { part.to_owned() } else { format!("{parent}/{part}") };
                if !directories.contains_key(&next) {
                    let child = directories[&parent].create_directory(part).map_err(|_| "maintenance.archive.destination_conflict")?;
                    directories.insert(next.clone(), child);
                }
                parent = next;
            }
            let mut output = directories[&parent].create_file(leaf).map_err(|_| "maintenance.archive.destination_conflict")?;
            let mut incoming = archive.by_name(&name).map_err(|_| "maintenance.archive.invalid")?;
            let mut written = 0u64;
            loop {
                let count = incoming.read(&mut buffer).map_err(|_| "maintenance.archive.entry_unreadable")?;
                if count == 0 { break; }
                let next = written.checked_add(count as u64).filter(|n| *n <= size).ok_or("maintenance.archive.size_mismatch")?;
                output.write_range(written, &buffer[..count]).map_err(|_| "maintenance.archive.write_failed")?;
                written = next;
            }
            if written != size { return Err("maintenance.archive.size_mismatch".into()); }
            output.sync().map_err(|_| "maintenance.archive.write_failed")?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    { Err("maintenance.platform_not_supported".into()) }
}
