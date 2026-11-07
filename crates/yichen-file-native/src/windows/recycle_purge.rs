use super::*;
use std::os::windows::io::IntoRawHandle;

mod metadata;
use metadata::{check_supported_entry, entry_snapshot_bound, open_leaf, parse_record, parse_network_record, verify_retired};

const BUFFER_BYTES: usize = 65_536;
pub const PURGE_PAGE_LIMIT: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativePurgeEntry {
    pub name: OsString,
    pub snapshot: ObjectSnapshot,
    pub reparse_tag: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativePurgePage {
    pub entries: Vec<NativePurgeEntry>,
    pub complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePurgeRefusal {
    NotEmpty,
    NotFound,
    VersionChanged,
    ReadOnly,
    AccessDenied,
    Busy,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePurgeRemoval {
    Removed { remaining_root: Option<ObjectSnapshot> },
    Refused { reason: NativePurgeRefusal, remaining_root: ObjectSnapshot },
}

struct CursorState {
    directory: Option<NativeDirectory>,
    expected: ObjectSnapshot,
    buffer: Vec<u64>,
    offset: Option<usize>,
    started: bool,
    complete: bool,
}

/// This cursor exists only during an explicit owner purge manifest. It retains
/// one native directory buffer, never a tree or a browsing cache.
pub struct NativePurgeCursor {
    _private: NativeDirectory,
    root_snapshot: ObjectSnapshot,
    directory_snapshot: ObjectSnapshot,
    state: Mutex<CursorState>,
}

impl NativePurgeCursor {
    pub fn root_snapshot(&self) -> ObjectSnapshot { self.root_snapshot }
    pub fn directory_snapshot(&self) -> ObjectSnapshot { self.directory_snapshot }

    pub fn next_page(&self, limit: usize) -> Result<NativePurgePage, NativeError> {
        if limit == 0 || limit > PURGE_PAGE_LIMIT { return Err(NativeError::LimitExceeded); }
        let mut state = self.state.lock().map_err(|_| NativeError::Unavailable)?;
        if state.complete {
            return Ok(NativePurgePage { entries: Vec::new(), complete: true });
        }
        let before = state.directory.as_ref().ok_or(NativeError::Unavailable)?.snapshot()?;
        if before != state.expected { return Err(NativeError::VersionConflict); }
        let mut entries = Vec::with_capacity(limit);
        // A command fetches at most one native buffer. Buffered records are
        // resumed on the next command rather than restarting an O(n) skip.
        if state.offset.is_none() {
            state.buffer.fill(0);
            let handle = state.directory.as_ref().ok_or(NativeError::Unavailable)?.handle()?;
            let class = match (before.identity.scheme(), state.started) {
                (WindowsIdentityScheme::WindowsFileId128, true) => FileIdExtdDirectoryInfo,
                (WindowsIdentityScheme::WindowsFileId128, false) => FileIdExtdDirectoryRestartInfo,
                (WindowsIdentityScheme::WindowsFileIndex64, true) => FileIdBothDirectoryInfo,
                (WindowsIdentityScheme::WindowsFileIndex64, false) => FileIdBothDirectoryRestartInfo,
            };
            crate::read_diagnostics::enumeration(before.identity);
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Enumeration { buffer_bytes: BUFFER_BYTES as u64 });
            let ok = unsafe { GetFileInformationByHandleEx(handle, class,
                state.buffer.as_mut_ptr().cast(), BUFFER_BYTES as u32) };
            if ok == 0 {
                let error = unsafe { GetLastError() };
                if error != ERROR_NO_MORE_FILES { return Err(network_profile::required_identity_error(error)); }
                if state.directory.as_ref().ok_or(NativeError::Unavailable)?.snapshot()? != before {
                    return Err(NativeError::VersionConflict);
                }
                state.complete = true;
                // Releasing every directory/ancestor handle here is necessary
                // before the later kernel-empty directory deletion.
                state.directory = None;
                state.buffer.clear();
                return Ok(NativePurgePage { entries, complete: true });
            }
            state.started = true;
            state.offset = Some(0);
        }
        while entries.len() < limit {
            let Some(offset) = state.offset else { break; };
            let bytes = unsafe { std::slice::from_raw_parts(state.buffer.as_ptr().cast::<u8>(), BUFFER_BYTES) };
            let (entry, next) = match before.identity {
                ObjectIdentity::WindowsFileId128 { volume, .. } => parse_record(bytes, offset, volume)?,
                ObjectIdentity::WindowsFileIndex64 { volume, .. } => parse_network_record(bytes, offset, volume)?,
            };
            state.offset = next;
            if let Some(mut entry) = entry {
                if matches!(self._private.0.provider, WindowsSourceProvider::WindowsLanmanRedirector { .. })
                    && (entry.reparse_tag != 0 || entry.snapshot.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0) {
                    return Err(NativeError::SourceUnsupported);
                }
                if entry.snapshot.directory && entry.snapshot.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                    let parent = state.directory.as_ref().ok_or(NativeError::Unavailable)?;
                    let directory = metadata::open_directory(parent, &entry.name)?;
                    entry.snapshot = metadata::directory_manifest_snapshot(entry.snapshot, directory.snapshot()?)?;
                }
                crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DirectoryRecord);
                entries.push(entry);
            }
        }
        if state.directory.as_ref().ok_or(NativeError::Unavailable)?.snapshot()? != before {
            return Err(NativeError::VersionConflict);
        }
        Ok(NativePurgePage { entries, complete: false })
    }
}

impl NativePrivateDirectory {
    pub fn recycle_purge_snapshot(&self, recycle_name: &OsStr, expected_root: ObjectSnapshot)
        -> Result<ObjectSnapshot, NativeError> {
        self.control_security()?;
        check_supported_entry(expected_root.attributes, 0)?;
        if !expected_root.directory {
            let file = open_leaf(self.0.handle()?, recycle_name, false)?;
            let (actual, tag) = entry_snapshot_bound(&file, &self.0)?;
            if tag != 0 { return Err(NativeError::UnsafeObject); }
            same_recycled_entity(actual, expected_root)?;
            return Ok(actual);
        }
        let root = metadata::open_directory(&self.0, recycle_name)?;
        let actual = root.snapshot()?;
        same_directory_entity(actual, expected_root)?;
        Ok(actual)
    }

    pub fn open_recycle_purge_cursor(&self, recycle_name: &OsStr, expected_root: ObjectSnapshot,
        relative: &[NativePurgeEntry]) -> Result<NativePurgeCursor, NativeError> {
        self.control_security()?;
        check_supported_entry(expected_root.attributes, 0)?;
        let root = metadata::open_directory(&self.0, recycle_name)?;
        let root_snapshot = root.snapshot()?;
        let root_proof = same_directory_entity(root_snapshot, expected_root);
        #[cfg(test)]
        if root_proof.is_err() { diagnose_cursor_version("root_entity", relative.len(), root_snapshot, expected_root); }
        root_proof?;
        let directory = open_relative(root, relative)?;
        let directory_snapshot = directory.snapshot()?;
        if relative.last().is_some_and(|last| {
            let changed = last.snapshot != directory_snapshot;
            #[cfg(test)]
            if changed { diagnose_cursor_version("selected_full_metadata", relative.len(), directory_snapshot, last.snapshot); }
            changed
        }) {
            return Err(NativeError::VersionConflict);
        }
        Ok(NativePurgeCursor { _private: self.0.clone(), root_snapshot, directory_snapshot,
            state: Mutex::new(CursorState { directory: Some(directory), expected: directory_snapshot,
                buffer: vec![0; BUFFER_BYTES / size_of::<u64>()], offset: None,
                started: false, complete: false }) })
    }

    /// One manifest entry only. An empty relative path selects the registered
    /// private root's final kernel-empty deletion, not a recursive removal.
    pub fn purge_recycle_entry(&self, recycle_name: &OsStr, expected_root: ObjectSnapshot,
        relative: &[NativePurgeEntry]) -> Result<NativePurgeRemoval, NativeError> {
        self.control_security()?;
        let (parent, root, leaf_name, expected, tag) = if let Some((leaf, ancestors)) = relative.split_last() {
            check_supported_entry(expected_root.attributes, 0)?;
            let root = metadata::open_directory(&self.0, recycle_name)?;
            same_directory_entity(root.snapshot()?, expected_root)?;
            if let Err(error) = check_supported_entry(leaf.snapshot.attributes, leaf.reparse_tag) {
                return refuse_child(&root, expected_root, error);
            }
            let parent = match open_relative(root.clone(), ancestors) {
                Ok(parent) => parent,
                Err(error) => return refuse_child(&root, expected_root, error),
            };
            (parent, Some(root), leaf.name.as_os_str(), leaf.snapshot, leaf.reparse_tag)
        } else {
            same_recycled_entity(expected_root, expected_root)?;
            (self.0.clone(), None, recycle_name, expected_root, 0)
        };
        let ordinary_directory = expected.directory && expected.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0;
        let file = match open_leaf(parent.handle()?, leaf_name, ordinary_directory) {
            Ok(file) => file,
            Err(error) => return root.as_ref().map_or(Err(error), |root| refuse_child(root, expected_root, error)),
        };
        let (actual, actual_tag) = match entry_snapshot_bound(&file, &parent) {
            Ok(actual) => actual,
            Err(error) => return root.as_ref().map_or(Err(error), |root| refuse_child(root, expected_root, error)),
        };
        let verify = (|| {
        if expected.directory && expected.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            same_directory_entity(actual, expected)?;
            if actual.attributes != expected.attributes { return Err(NativeError::VersionConflict); }
        } else if actual != expected { return Err(NativeError::VersionConflict); }
        if actual_tag != tag { return Err(NativeError::VersionConflict); }
        check_supported_entry(actual.attributes, actual_tag)
        })();
        if let Err(error) = verify {
            return root.as_ref().map_or(Err(error), |root| refuse_child(root, expected_root, error));
        }
        if !actual.directory && actual.attributes & FILE_ATTRIBUTE_READONLY != 0 {
            return known_refusal(root.as_ref(), &parent, &file, expected_root, NativePurgeRefusal::ReadOnly);
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // No POSIX/ignore-readonly flags, attribute writes, security edits,
        // content access, backup intent or privilege changes are requested.
        if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32) } == 0 {
            let refusal = match unsafe { GetLastError() } {
                ERROR_DIR_NOT_EMPTY => NativePurgeRefusal::NotEmpty,
                ERROR_ACCESS_DENIED => NativePurgeRefusal::AccessDenied,
                ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => NativePurgeRefusal::Busy,
                ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION => NativePurgeRefusal::Unsupported,
                _ => return Err(NativeError::EffectUncertain),
            };
            return known_refusal(root.as_ref(), &parent, &file, expected_root, refusal);
        }
        let handle = file.into_raw_handle();
        if unsafe { CloseHandle(handle) } == 0 { return Err(NativeError::EffectUncertain); }
        verify_retired(&parent, leaf_name, actual)?;
        let remaining_root = root.map(|root| {
            let after = root.snapshot().map_err(|_| NativeError::EffectUncertain)?;
            same_directory_entity(after, expected_root).map_err(|_| NativeError::EffectUncertain)?;
            Ok::<_, NativeError>(after)
        }).transpose()?;
        Ok(NativePurgeRemoval::Removed { remaining_root })
    }
}

fn known_refusal(root: Option<&NativeDirectory>, parent: &NativeDirectory, root_leaf: &File, expected: ObjectSnapshot,
    reason: NativePurgeRefusal) -> Result<NativePurgeRemoval, NativeError> {
    let remaining_root = match root {
        Some(root) => root.snapshot()?,
        None => entry_snapshot_bound(root_leaf, parent)?.0,
    };
    same_recycled_entity(remaining_root, expected)?;
    Ok(NativePurgeRemoval::Refused { reason, remaining_root })
}

fn refuse_child(root: &NativeDirectory, expected: ObjectSnapshot, error: NativeError)
    -> Result<NativePurgeRemoval, NativeError> {
    let reason = match error {
        NativeError::NotFound => NativePurgeRefusal::NotFound,
        NativeError::VersionConflict => NativePurgeRefusal::VersionChanged,
        NativeError::AccessDenied => NativePurgeRefusal::AccessDenied,
        NativeError::Conflict => NativePurgeRefusal::Busy,
        NativeError::UnsafeObject | NativeError::Unavailable | NativeError::UnsupportedIdentityProfile
            | NativeError::SourceUnsupported => NativePurgeRefusal::Unsupported,
        _ => return Err(error),
    };
    let remaining_root = root.snapshot()?;
    same_directory_entity(remaining_root, expected)?;
    Ok(NativePurgeRemoval::Refused { reason, remaining_root })
}

fn same_directory_entity(actual: ObjectSnapshot, expected: ObjectSnapshot) -> Result<(), NativeError> {
    if !expected.directory || expected.creation_time <= 0
        || expected.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !expected.identity.nonzero() {
        return Err(NativeError::UnsafeObject);
    }
    if !actual.directory || actual.identity != expected.identity || actual.creation_time != expected.creation_time
        || actual.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(NativeError::VersionConflict);
    }
    Ok(())
}

fn same_recycled_entity(actual: ObjectSnapshot, expected: ObjectSnapshot) -> Result<(), NativeError> {
    if expected.directory { return same_directory_entity(actual, expected); }
    if expected.creation_time <= 0 || expected.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !expected.identity.nonzero() { return Err(NativeError::UnsafeObject); }
    if actual.directory || actual.identity != expected.identity || actual.creation_time != expected.creation_time
        || actual.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return Err(NativeError::VersionConflict); }
    Ok(())
}

fn open_relative(mut directory: NativeDirectory, relative: &[NativePurgeEntry]) -> Result<NativeDirectory, NativeError> {
    for entry in relative {
        check_supported_entry(entry.snapshot.attributes, entry.reparse_tag)?;
        if entry.reparse_tag != 0 { return Err(NativeError::UnsafeObject); }
        let child = metadata::open_directory(&directory, &entry.name)?;
        let snapshot = child.snapshot()?;
        let proof = same_directory_entity(snapshot, entry.snapshot);
        #[cfg(test)]
        if proof.is_err() { diagnose_cursor_version("relative_entity", relative.len(), snapshot, entry.snapshot); }
        proof?;
        directory = child;
    }
    Ok(directory)
}

#[cfg(test)]
fn diagnose_cursor_version(phase: &str, relative_depth: usize, actual: ObjectSnapshot, expected: ObjectSnapshot) {
    eprintln!("fixture purge cursor qualification: phase={phase}, relative_depth={relative_depth}, identity_equal={}, scheme_equal={}, volume_equal={}, birth_equal={}, directory_equal={}, length_equal={}, last_write_time_equal={}, change_time_equal={}, attributes_equal={}",
        actual.identity == expected.identity, actual.identity.scheme() == expected.identity.scheme(),
        actual.identity.volume() == expected.identity.volume(), actual.creation_time == expected.creation_time,
        actual.directory == expected.directory, actual.length == expected.length,
        actual.last_write_time == expected.last_write_time, actual.change_time == expected.change_time,
        actual.attributes == expected.attributes);
}

#[cfg(test)]
mod tests;
