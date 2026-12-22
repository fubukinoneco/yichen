//! Locally project an authenticated delta into the existing transaction input.
use std::collections::BTreeMap;
use std::io::Read;
#[cfg(windows)]
use std::io::Write;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::{MaintenanceResult, managed::{ManagedContext, archive::VerifiedProgramArchive, download},
    manifest::PortableRelease};
use super::{delta_plan::{DeltaIndex, DeltaFile}, package::ReleaseNote};

const MERGED_SPAN_BYTES: u64 = 32 * 1024 * 1024;
const RANGE_RETRIES: usize = 3;
const ACQUISITION_RETRIES: usize = 24;
const READ_FAILED: &str = "maintenance.update.delta_read_failed";
const INTEGRITY_FAILED: &str = "maintenance.update.delta_integrity_failed";
const STAGE_FAILED: &str = "maintenance.update.delta_stage_failed";

pub(super) fn projected_download(context: &ManagedContext, index: &DeltaIndex) -> MaintenanceResult<u64> {
    let current = current_release(context)?;
    let known = installed_files(&current);
    // Upgrade preview is an estimate; actual reads must also pass the hash check.
    index.files().iter().filter(|file| !matches_installed(&known, file)).try_fold(0u64,
        |total, file| total.checked_add(file.size_bytes).ok_or_else(|| "maintenance.update.size_overflow".into()))
}

fn current_release(context: &ManagedContext) -> MaintenanceResult<PortableRelease> {
    let current = PortableRelease::read(&context.resource_root)?;
    if current.build_id.as_deref() != Some(&context.build_id) || current.version != context.version {
        return Err("maintenance.managed.active_build_changed".into());
    }
    Ok(current)
}

fn installed_files(release: &PortableRelease) -> BTreeMap<&str, (u64, &str)> {
    release.program_files.iter().map(|file| (file.path.as_str(), (file.size_bytes, file.sha256.as_str()))).collect()
}

fn matches_installed(known: &BTreeMap<&str, (u64, &str)>, file: &DeltaFile) -> bool {
    known.get(file.path.as_str()) == Some(&(file.size_bytes, file.sha256.as_str()))
}

fn verify_member(file: &DeltaFile, scratch: &mut [u8],
    mut read: impl FnMut(&mut [u8]) -> MaintenanceResult<usize>,
    mut write: impl FnMut(&[u8]) -> MaintenanceResult<()>) -> MaintenanceResult<bool> {
    let mut hash = Sha256::new();
    let mut count = 0u64;
    while count < file.size_bytes {
        let limit = (file.size_bytes - count).min(scratch.len() as u64) as usize;
        let width = read(&mut scratch[..limit])?;
        if width == 0 || width > limit { return Ok(false); }
        count += width as u64;
        hash.update(&scratch[..width]);
        write(&scratch[..width])?;
    }
    Ok(format!("{:x}", hash.finalize()) == file.sha256)
}

fn is_body_interruption(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(error.kind(), UnexpectedEof | ConnectionReset | ConnectionAborted | TimedOut | BrokenPipe)
        || error.get_ref().and_then(|cause| cause.downcast_ref::<reqwest::Error>())
            .is_some_and(|cause| cause.is_timeout() || cause.is_body() || cause.is_decode())
}

pub(super) struct RangeRequests<F> {
    fetch: F,
    retries_left: usize,
}

impl<R: Read, F: FnMut(&str, u64, u64) -> MaintenanceResult<R>> RangeRequests<F> {
    pub(super) fn new(fetch: F) -> Self { Self { fetch, retries_left: ACQUISITION_RETRIES } }

    fn span<'a>(&'a mut self, asset: &'a str, start: u64, size: u64) -> Range<'a, R, F> {
        Range { asset, start, end: start + size, response: None, retries: 0, requests: self }
    }

    pub(super) fn single(&mut self, file: &DeltaFile, scratch: &mut [u8],
        write: impl FnMut(&[u8]) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
        let mut range = self.span(&file.asset, file.offset, file.size_bytes);
        range.copy_member(file, scratch, write)?;
        range.finish()
    }
}

struct Range<'a, R, F> {
    asset: &'a str,
    start: u64,
    end: u64,
    response: Option<R>,
    retries: usize,
    requests: &'a mut RangeRequests<F>,
}

impl<R: Read, F: FnMut(&str, u64, u64) -> MaintenanceResult<R>> Range<'_, R, F> {
    fn copy_member(&mut self, file: &DeltaFile, scratch: &mut [u8],
        write: impl FnMut(&[u8]) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
        if file.asset != self.asset || file.offset != self.start || file.size_bytes > self.end - self.start {
            return Err("maintenance.update.delta_range_invalid".into());
        }
        // Hash only this member, but preserve the stream and its exact absolute
        // cursor across both file boundaries and transport interruptions.
        if !verify_member(file, scratch, |buf| self.read_chunk(buf), write)? {
            return Err(INTEGRITY_FAILED.into());
        }
        Ok(())
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> MaintenanceResult<usize> {
        loop {
            let error = if let Some(response) = &mut self.response {
                match response.read(buf) {
                    Ok(0) => INTEGRITY_FAILED.into(),
                    Ok(count) if count <= buf.len() => { self.start += count as u64; return Ok(count); }
                    Ok(_) => return Err(INTEGRITY_FAILED.into()),
                    Err(error) if download::body_timed_out(&error) => download::RESPONSE_TIMEOUT.into(),
                    Err(error) if is_body_interruption(&error) => READ_FAILED.into(),
                    Err(_) => return Err(READ_FAILED.into()),
                }
            } else {
                match (self.requests.fetch)(self.asset, self.start, self.end - self.start) {
                    Ok(response) => { self.response = Some(response); continue; }
                    Err(error) if download::retryable_asset_range_error(&error) => error,
                    Err(error) => return Err(error),
                }
            };
            if self.retries >= RANGE_RETRIES || self.requests.retries_left == 0 { return Err(error); }
            self.response = None;
            self.requests.retries_left -= 1;
            // Transient failure, not rate limits, authorization, framing, disk, or signed hashes.
            std::thread::sleep(Duration::from_millis(250 << self.retries));
            self.retries += 1;
        }
    }

    fn finish(mut self) -> MaintenanceResult<()> {
        if self.start != self.end { return Err(INTEGRITY_FAILED.into()); }
        let mut extra = [0];
        match self.response.take().ok_or(INTEGRITY_FAILED)?.read(&mut extra) {
            Ok(0) => Ok(()),
            Ok(_) => Err(INTEGRITY_FAILED.into()),
            Err(error) if download::body_timed_out(&error) => Err(download::RESPONSE_TIMEOUT.into()),
            Err(_) => Err(READ_FAILED.into()),
        }
    }
}

fn coalesced_end(files: &[DeltaFile], mut reuse_candidate: impl FnMut(&DeltaFile) -> bool) -> (usize, u64) {
    let first = &files[0];
    let mut size = first.size_bytes;
    let mut keep = 1;
    for file in &files[1..] {
        if file.asset != first.asset || file.offset != first.offset + size { break; }
        if file.size_bytes != 0 && (size + file.size_bytes > MERGED_SPAN_BYTES || reuse_candidate(file)) { break; }
        size += file.size_bytes;
        keep += 1;
    }
    (keep, size)
}

#[cfg(windows)]
fn start_member<W: Write + std::io::Seek>(zip: &mut zip::ZipWriter<W>, path: &str, size: u64) -> MaintenanceResult<()> {
    let options = zip::write::SimpleFileOptions::default().large_file(size >= u32::MAX as u64)
        .compression_method(zip::CompressionMethod::Stored);
    zip.start_file(path, options).map_err(|_| STAGE_FAILED.into())
}

#[cfg(windows)]
fn write_assembled(zip: &mut zip::ZipWriter<std::fs::File>, volume: &mut Option<Sha256>, data: &[u8]) -> MaintenanceResult<()> {
    zip.write_all(data).map_err(|_| STAGE_FAILED)?;
    if let Some(volume) = volume { volume.update(data); }
    Ok(())
}

#[cfg(windows)]
fn try_local(context: &ManagedContext, zip: &mut zip::ZipWriter<std::fs::File>, file: &DeltaFile, scratch: &mut [u8],
    volume: &mut Option<Sha256>) -> MaintenanceResult<bool> {
    let Ok(mut input) = crate::manifest::fast_program::open_bound_file(&context.resource_root.join(&file.path))
        else { return Ok(false); };
    if input.metadata().ok().map(|m| m.len()) != Some(file.size_bytes) { return Ok(false); }
    start_member(zip, &file.path, file.size_bytes)?;
    let mut pending = volume.clone();
    let verified = verify_member(file, scratch, |bytes| input.read(bytes).map_err(|_| READ_FAILED.into()),
        |chunk| write_assembled(zip, &mut pending, chunk));
    match verified {
        Ok(true) if input.read(&mut scratch[..1]).ok() == Some(0) => { *volume = pending; return Ok(true); }
        Err(code) if code != READ_FAILED => return Err(code),
        _ => (),
    }
    // zip 4.6.1 aborts/rewinds the last entry of this exclusive stored archive.
    // The replacement is the same signed length, so it overwrites any old prefix.
    zip.abort_file().map_err(|_| STAGE_FAILED)?;
    Ok(false)
}

pub(super) fn acquire<R: Read>(context: &ManagedContext, note: &ReleaseNote, index: &DeltaIndex, manifest: &[u8],
    fetch: impl FnMut(&str, u64, u64) -> MaintenanceResult<R>) -> MaintenanceResult<VerifiedProgramArchive> {
    #[cfg(not(windows))]
    { let _ = (context, note, index, manifest, fetch); Err("maintenance.platform_not_supported".into()) }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use crate::installer_upgrade::progress;
        use crate::managed::archive;
        use crate::manifest::RELEASE_MANIFEST;
        let current = current_release(context)?;
        let known = installed_files(&current);
        let expanded = index.files().iter().try_fold(manifest.len() as u64, |total, file| total.checked_add(file.size_bytes))
            .filter(|total| *total <= note.program.expanded_size_bytes).ok_or("maintenance.update.delta_size_invalid")?;
        let overhead = (index.files().len() as u64) * 3072 + 64 * 1024 * 1024;
        context.initialize()?;
        archive::require_space(&context.state_root, expanded.checked_add(overhead).ok_or("maintenance.update.size_overflow")?)?;
        let work = context.directory("delta-scratch")?;
        // CREATE_NEW plus an exclusive handle. A crash closes the file and
        // Windows removes it; no archive path is reopened or trusted.
        let id = crate::new_session_id();
        let temp = std::fs::OpenOptions::new().read(true).write(true).create_new(true).share_mode(0)
            .custom_flags(0x0400_0000 | 0x0020_0000) // DELETE_ON_CLOSE | OPEN_REPARSE_POINT
            .open(work.join(format!("delta-{id}.zip"))).map_err(|_| "maintenance.update.delta_stage_failed")?;
        let mut zip = zip::ZipWriter::new(temp);
        progress::stage("downloading_update");
        start_member(&mut zip, RELEASE_MANIFEST, manifest.len() as u64)?;
        zip.write_all(manifest).map_err(|_| STAGE_FAILED)?;
        let mut scratch = vec![0; 1024 * 1024];
        let mut requests = RangeRequests::new(fetch);
        let mut remaining = index.files();
        for asset in index.assets() {
            // The signed index admits a contiguous packing in asset/offset order.
            let (mut files, rest) = remaining.split_at(remaining.partition_point(|file| file.asset == asset.name));
            remaining = rest;
            // A sole nonempty member already has the same signed digest as its asset.
            let mut volume = (!files.iter().any(|file| file.size_bytes == asset.size_bytes)).then(Sha256::new);
            while let Some(file) = files.first() {
                if file.size_bytes == 0 {
                    start_member(&mut zip, &file.path, 0)?;
                    files = &files[1..];
                    continue;
                }
                if matches_installed(&known, file) && try_local(context, &mut zip, file, &mut scratch, &mut volume)? {
                    files = &files[1..];
                    continue;
                }
                let (count, size) = coalesced_end(files, |candidate| matches_installed(&known, candidate));
                let mut range = requests.span(&file.asset, file.offset, size);
                for member in &files[..count] {
                    start_member(&mut zip, &member.path, member.size_bytes)?;
                    range.copy_member(member, &mut scratch, |chunk| write_assembled(&mut zip, &mut volume, chunk))?;
                }
                range.finish()?;
                files = &files[count..];
            }
            if volume.is_some_and(|hasher| format!("{:x}", hasher.finalize()) != asset.sha256) {
                return Err(INTEGRITY_FAILED.into());
            }
        }
        let temp = zip.finish().map_err(|_| STAGE_FAILED)?;
        progress::stage("verifying_update_archive");
        VerifiedProgramArchive::from_delta_handle(temp, expanded, &note.manifest_sha256, &note.dependency_lock_sha256)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(path: &str, asset: &str, offset: u64, content: &[u8]) -> DeltaFile {
        DeltaFile { path: path.into(), asset: asset.into(), offset, size_bytes: content.len() as u64,
            sha256: format!("{:x}", Sha256::digest(content)) }
    }

    #[test]
    fn merged_ranges_stop_at_reuse_asset_boundaries_and_size_budget() {
        let first = "delta-001.bin";
        let second = "delta-002.bin";
        let mut files = [member("a", first, 0, b"a"), member("b", first, 1, b""), member("c", first, 1, b"bc"),
            member("d", first, 3, b"d"), member("e", second, 0, b"ef")];
        assert_eq!(coalesced_end(&files, |file| file.path == "d"), (3, 3));
        assert_eq!(coalesced_end(&files, |_| false), (4, 4));
        files[2].size_bytes = MERGED_SPAN_BYTES - 1;
        files[3].offset = MERGED_SPAN_BYTES;
        assert_eq!(coalesced_end(&files, |_| false), (3, MERGED_SPAN_BYTES));
        files[0].size_bytes = MERGED_SPAN_BYTES + 1;
        files[1].offset = files[0].size_bytes;
        files[2].offset = files[1].offset;
        assert_eq!(coalesced_end(&files, |_| false), (2, MERGED_SPAN_BYTES + 1));
    }

    #[test]
    fn merged_range_authenticates_every_member_and_never_retries_a_digest_mismatch() {
        let asset = "delta-001.bin";
        let first = member("a", asset, 6, b"abc");
        let second = member("b", asset, 9, b"def");
        let mut seen = Vec::new();
        let mut requests = RangeRequests::new(|_: &str, offset, size| {
            seen.push((offset, size));
            Ok(&b"abcdeg"[..])
        });
        let mut span = requests.span(asset, 6, 6);
        let mut scratch = [0; 2];
        let mut out = Vec::new();
        span.copy_member(&first, &mut scratch, |bytes| { out.extend_from_slice(bytes); Ok(()) }).unwrap();
        assert_eq!(out, b"abc");
        assert_eq!(span.copy_member(&second, &mut scratch, |_| Ok(())).unwrap_err(), INTEGRITY_FAILED);
        assert_eq!(seen, [(6, 6)]);
    }

    #[test]
    fn retry_budget_is_shared_and_exhaustion_does_not_skip_a_signed_member() {
        let asset = "delta-001.bin";
        let first = member("a", asset, 0, b"a");
        let second = member("b", asset, 1, b"b");
        let mut calls = Vec::new();
        let mut requests = RangeRequests::new(|_: &str, offset, size| {
            calls.push((offset, size));
            if calls.len() == 2 { Ok(&b"a"[..]) } else { Err("maintenance.download.network_failed".into()) }
        });
        requests.retries_left = 1;
        let mut scratch = [0; 2];
        requests.single(&first, &mut scratch, |_| Ok(())).unwrap();
        assert_eq!(requests.single(&second, &mut scratch, |_| panic!("cannot admit missing payload")).unwrap_err(),
            "maintenance.download.network_failed");
        assert_eq!(calls, [(0, 1), (0, 1), (1, 1)]);
    }
}
