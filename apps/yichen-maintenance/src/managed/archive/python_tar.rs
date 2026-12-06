//! The reviewed standalone Python base uses plain TAR members inside one gzip stream.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use flate2::bufread::GzDecoder;

use crate::MaintenanceResult;

use super::{empty_destination, relative_path, verified_archive};

const MAX_ENTRIES: usize = 10_000;
const MAX_TRAILER: usize = 10 * 1024;

#[derive(Debug, PartialEq, Eq)]
struct Member {
    name: String,
    directory: bool,
    size: u64,
}

fn member<R: Read>(entry: &tar::Entry<'_, R>) -> MaintenanceResult<Member> {
    let header = entry.header();
    let directory = match header.entry_type() {
        tar::EntryType::Directory => true,
        tar::EntryType::Regular => false,
        _ => return Err("maintenance.archive.entry_not_admitted".into()),
    };
    let raw = header.path_bytes();
    let name = std::str::from_utf8(&raw).map_err(|_| "maintenance.archive.entry_not_admitted")?;
    let name = if directory { name.strip_suffix('/').unwrap_or(name) } else { name };
    if (header.as_ustar().is_none() && header.as_gnu().is_none())
        || header.link_name_bytes().is_some() || !name.is_ascii() || name.contains('~')
        || !relative_path(name) || name.split('/').count() > 32
        || !(name.starts_with("python/") || directory && name == "python")
        || (directory && entry.size() != 0) {
        return Err("maintenance.archive.entry_not_admitted".into());
    }
    Ok(Member { name: name.to_owned(), directory, size: entry.size() })
}

fn walk<R: Read>(source: R, expanded: u64, mut visit: impl FnMut(Member, &mut dyn Read) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    let bound = expanded.checked_add(MAX_ENTRIES as u64 * 1024 + MAX_TRAILER as u64 + 512)
        .ok_or("maintenance.archive.too_large")?;
    let decoder = GzDecoder::new(BufReader::with_capacity(1024 * 1024, source));
    let mut archive = tar::Archive::new(decoder.take(bound));
    let mut total = 0u64;
    let mut count = 0usize;
    // Raw iteration exposes extension records instead of applying their overrides.
    for entry in archive.entries().map_err(|_| "maintenance.archive.invalid")?.raw(true) {
        count += 1;
        if count > MAX_ENTRIES { return Err("maintenance.archive.too_large".into()); }
        let mut entry = entry.map_err(|_| "maintenance.archive.invalid")?;
        let item = member(&entry)?;
        total = total.checked_add(item.size).filter(|size| *size <= expanded).ok_or("maintenance.archive.too_large")?;
        visit(item, &mut entry)?;
    }
    if count == 0 || total != expanded { return Err("maintenance.archive.size_mismatch".into()); }

    // The parser consumes the first zero block. Require the second and at most
    // ordinary record padding, then consume the gzip checksum and require EOF.
    let mut decoder = archive.into_inner();
    let mut buffer = [0; 1024];
    let mut padding = 0;
    loop {
        let read = decoder.read(&mut buffer).map_err(|_| "maintenance.archive.invalid")?;
        if read == 0 { break; }
        padding += read;
        if padding > MAX_TRAILER || buffer[..read].iter().any(|byte| *byte != 0) {
            return Err("maintenance.archive.invalid".into());
        }
    }
    if padding < 512 || padding % 512 != 0 || decoder.limit() == 0
        || !decoder.into_inner().into_inner().fill_buf().map_err(|_| "maintenance.archive.invalid")?.is_empty() {
        return Err("maintenance.archive.invalid".into());
    }
    Ok(())
}

pub(crate) fn extract_python_tar(source: &Path, destination: &Path, expanded: u64, digest: &str, executable: &str) -> MaintenanceResult<()> {
    empty_destination(destination)?;
    let mut source = verified_archive(source, None, digest)?;
    let mut members = Vec::new();
    let mut declared = BTreeSet::new();
    let mut paths = BTreeMap::<String, (String, bool)>::new();
    walk(&mut source, expanded, |item, _| {
        if !declared.insert(item.name.to_ascii_lowercase()) { return Err("maintenance.archive.entry_not_admitted".into()); }
        let mut path = item.name.as_str();
        let mut directory = item.directory;
        loop {
            let bound = paths.entry(path.to_ascii_lowercase()).or_insert_with(|| (path.to_owned(), directory));
            if bound.0 != path || bound.1 != directory { return Err("maintenance.archive.entry_not_admitted".into()); }
            let Some((parent, _)) = path.rsplit_once('/') else { break };
            path = parent;
            directory = true;
        }
        members.push(item);
        Ok(())
    })?;
    if !members.iter().any(|item| item.name == executable && !item.directory && item.size > 0) {
        return Err("maintenance.archive.entry_not_admitted".into());
    }

    #[cfg(windows)]
    {
        use yichen_file_native::NativeDirectory;
        source.seek(SeekFrom::Start(0)).map_err(|_| "maintenance.archive.unreadable")?;
        let native = NativeDirectory::open_trusted(destination).map_err(|_| "maintenance.archive.destination_invalid")?;
        let mut directories = BTreeMap::from([(String::new(), native)]);
        let mut expected = members.into_iter();
        let mut buffer = vec![0; 1024 * 1024];
        walk(source, expanded, |item, entry| {
            if expected.next().as_ref() != Some(&item) { return Err("maintenance.archive.integrity_failed".into()); }
            let (directory, leaf) = if item.directory { (item.name.as_str(), None) }
                else {
                    let (parent, leaf) = item.name.rsplit_once('/').ok_or("maintenance.archive.entry_not_admitted")?;
                    (parent, Some(leaf))
                };
            let mut parent = String::new();
            for part in directory.split('/') {
                let next = if parent.is_empty() { part.to_owned() } else { format!("{parent}/{part}") };
                if !directories.contains_key(&next) {
                    let child = directories[&parent].create_directory(part).map_err(|_| "maintenance.archive.destination_conflict")?;
                    directories.insert(next.clone(), child);
                }
                parent = next;
            }
            if let Some(leaf) = leaf {
                let mut output = directories[&parent].create_file(leaf).map_err(|_| "maintenance.archive.destination_conflict")?;
                let mut written = 0u64;
                loop {
                    let count = entry.read(&mut buffer).map_err(|_| "maintenance.archive.entry_unreadable")?;
                    if count == 0 { break; }
                    let next = written.checked_add(count as u64).filter(|size| *size <= item.size).ok_or("maintenance.archive.size_mismatch")?;
                    output.write_range(written, &buffer[..count]).map_err(|_| "maintenance.archive.write_failed")?;
                    written = next;
                }
                if written != item.size { return Err("maintenance.archive.size_mismatch".into()); }
                output.sync().map_err(|_| "maintenance.archive.write_failed")?;
            }
            Ok(())
        })?;
        if expected.next().is_some() { return Err("maintenance.archive.integrity_failed".into()); }
        Ok(())
    }
    #[cfg(not(windows))]
    { Err("maintenance.platform_not_supported".into()) }
}

#[cfg(all(test, windows))]
mod tests;
