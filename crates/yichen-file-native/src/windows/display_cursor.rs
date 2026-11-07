use super::*;
use std::sync::{OnceLock, atomic::{AtomicUsize, Ordering}};
use std::time::{Duration, Instant};

pub const DISPLAY_SCAN_LIMIT: usize = 65_536;
pub const DISPLAY_LIST_PAGE_LIMIT: usize = 64;
const BUFFER_WORDS: usize = 8192;
pub const DISPLAY_SNAPSHOT_BYTE_LIMIT: usize = 32 * 1024 * 1024;
pub const DISPLAY_METADATA_POOL_BYTE_LIMIT: usize = 128 * 1024 * 1024;
const DISPLAY_ENUMERATION_CALL_LIMIT: usize = DISPLAY_SCAN_LIMIT / DISPLAY_LIST_PAGE_LIMIT + 1;
const TRANSIENT_BYTES: usize = 1024 * 1024;
const COMMAND_PIN_BYTES: usize = browse_read::BROWSE_CHAIN_LIMIT * (size_of::<DirectoryInner>() + 2 * size_of::<usize>()
    + size_of::<NativeDirectory>() + size_of::<(NativeDirectory, NativeDirectory, ObjectSnapshot)>())
    + size_of::<browse_read::NativeBrowseReadScope<'static>>() + 1024;
const PAGE_TRANSIENT_BYTES: usize = COMMAND_PIN_BYTES
    + DISPLAY_LIST_PAGE_LIMIT * (size_of::<NativeEntry>() + 3 * 255) + size_of::<Vec<NativeEntry>>();
const CURSOR_IDLE: Duration = Duration::from_secs(300);
const LAYER_FIXED_BYTES: usize = size_of::<DisplayLayer>() + 2 * size_of::<usize>();
const CURSOR_FIXED_BYTES: usize = size_of::<NativeDisplayCursor>();

struct DisplayReservation {
    pool: Arc<AtomicUsize>,
    bytes: usize,
    limit: usize,
}

impl DisplayReservation {
    fn native(bytes: usize, limit: usize) -> Result<Self, NativeError> {
        static POOL: OnceLock<Arc<AtomicUsize>> = OnceLock::new();
        Self::new(POOL.get_or_init(|| Arc::new(AtomicUsize::new(0))).clone(), bytes, limit)
    }

    fn new(pool: Arc<AtomicUsize>, bytes: usize, limit: usize) -> Result<Self, NativeError> {
        let mut reservation = Self { pool, bytes: 0, limit };
        reservation.resize(bytes)?;
        Ok(reservation)
    }

    fn resize(&mut self, bytes: usize) -> Result<(), NativeError> {
        if bytes > self.limit { return Err(NativeError::LimitExceeded); }
        if bytes > self.bytes {
            let delta = bytes - self.bytes;
            self.pool.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used|
                used.checked_add(delta).filter(|next| *next <= DISPLAY_METADATA_POOL_BYTE_LIMIT))
                .map_err(|_| NativeError::LimitExceeded)?;
        } else {
            self.pool.fetch_sub(self.bytes - bytes, Ordering::AcqRel);
        }
        self.bytes = bytes;
        Ok(())
    }
}

impl Drop for DisplayReservation {
    fn drop(&mut self) { self.pool.fetch_sub(self.bytes, Ordering::AcqRel); }
}

struct DisplayLayer {
    parent: ObjectSnapshot,
    entries: Vec<NativeEntry>,
    reservation: DisplayReservation,
}

/// A bounded current-layer metadata snapshot owns no idle OS handle. Every
/// continuation validates the original route under its own short strict pin.
pub struct NativeDisplayCursor {
    directory: NativeDirectory,
    parent: ObjectSnapshot,
    layer: Option<Arc<DisplayLayer>>,
    offset: usize,
    finished: bool,
    stale: bool,
    expires: Instant,
    captured_rows: usize,
    captured_bytes: usize,
    _reservation: DisplayReservation,
}

impl NativeDirectory {
    pub fn open_display_cursor(&self) -> Result<NativeDisplayCursor, NativeError> {
        if !self.is_browse_read_only()
            || self.0.scheme != WindowsIdentityScheme::WindowsFileId128
            || self.0.provider != WindowsSourceProvider::LocalKernelVolume
        {
            return Err(NativeError::AccessDenied);
        }
        let reservation = DisplayReservation::native(CURSOR_FIXED_BYTES, CURSOR_FIXED_BYTES)?;
        let layer_reservation = DisplayReservation::native(LAYER_FIXED_BYTES + TRANSIENT_BYTES, DISPLAY_SNAPSHOT_BYTE_LIMIT)?;
        let mut layer = self.with_browse_read(|scope| {
            let parent = scope.snapshot()?;
            capture_layer(self, scope, parent, layer_reservation)
        })?;
        layer.reservation.resize(layer.reservation.bytes - TRANSIENT_BYTES)?;
        let layer = Arc::new(layer);
        Ok(NativeDisplayCursor { directory: self.clone(), parent: layer.parent,
            captured_rows: layer.entries.len(), captured_bytes: layer.reservation.bytes,
            layer: Some(layer), offset: 0, finished: false, stale: false,
            expires: Instant::now() + CURSOR_IDLE, _reservation: reservation })
    }
}

impl NativeDisplayCursor {
    pub fn next_page(&mut self, limit: usize) -> Result<(Vec<NativeEntry>, bool), NativeError> {
        if limit == 0 || limit > DISPLAY_LIST_PAGE_LIMIT { return Err(NativeError::LimitExceeded); }
        if self.expire_if_idle(Instant::now()) {
            return Err(NativeError::VersionConflict);
        }
        let _page_reservation = match DisplayReservation::native(PAGE_TRANSIENT_BYTES, PAGE_TRANSIENT_BYTES) {
            Ok(reservation) => reservation,
            Err(error) => {
                self.stale = true;
                self.release_layer();
                return Err(error);
            }
        };
        let directory = self.directory.clone();
        let result = directory.with_browse_read(|scope| {
            if scope.snapshot()? != self.parent {
                return Err(NativeError::VersionConflict);
            }
            let (entries, end, more) = if self.finished {
                (Vec::new(), self.offset, false)
            } else {
                let layer = self.layer.as_ref().ok_or(NativeError::VersionConflict)?;
                let end = self.offset.saturating_add(limit).min(layer.entries.len());
                let entries = layer.entries[self.offset..end].iter().map(|entry| NativeEntry {
                    name: entry.name.clone(), snapshot: entry.snapshot }).collect();
                (entries, end, end < layer.entries.len())
            };
            if scope.snapshot()? != self.parent {
                return Err(NativeError::VersionConflict);
            }
            Ok((entries, end, more))
        });
        match result {
            Ok((entries, end, more)) => {
                self.offset = end;
                self.finished = !more;
                self.expires = Instant::now() + CURSOR_IDLE;
                if !more { self.release_layer(); }
                Ok((entries, more))
            }
            Err(error) => {
                self.stale = true;
                self.release_layer();
                Err(if error == NativeError::Conflict { NativeError::VersionConflict } else { error })
            }
        }
    }

    #[cfg(feature = "read-diagnostics")]
    pub fn diagnostic_snapshot_usage(&self) -> (usize, usize, bool) {
        (self.captured_rows, self.captured_bytes, self.layer.is_some())
    }

    /// Worker maintenance may discard only idle display metadata; no native
    /// operation or route pin is taken, and successful reads renew this deadline.
    pub fn expire_if_idle(&mut self, now: Instant) -> bool {
        if !self.stale && now < self.expires { return false; }
        self.stale = true;
        self.release_layer();
        true
    }

    fn release_layer(&mut self) {
        self.layer = None;
    }
}

impl Drop for NativeDisplayCursor {
    fn drop(&mut self) { self.release_layer(); }
}

fn append_capture(entries: &mut Vec<NativeEntry>, mut batch: Vec<NativeEntry>, names: &mut usize,
    reservation: &mut DisplayReservation) -> Result<(), NativeError> {
    let count = entries.len().checked_add(batch.len()).ok_or(NativeError::LimitExceeded)?;
    if count > DISPLAY_SCAN_LIMIT { return Err(NativeError::LimitExceeded); }
    let name_bytes = batch.iter().try_fold(*names, |bytes, entry|
        bytes.checked_add(entry.name.capacity()).ok_or(NativeError::LimitExceeded))?;
    let capacity = if count > entries.capacity() {
        count.max(entries.capacity().saturating_mul(2)).min(DISPLAY_SCAN_LIMIT)
    } else { entries.capacity() };
    let allocation = |capacity: usize| capacity.checked_mul(size_of::<NativeEntry>())
        .and_then(|bytes| bytes.checked_add(name_bytes))
        .and_then(|bytes| bytes.checked_add(LAYER_FIXED_BYTES + TRANSIENT_BYTES))
        .ok_or(NativeError::LimitExceeded);
    let steady = allocation(capacity)?;
    let peak = if capacity > entries.capacity() {
        steady.checked_add(entries.capacity().checked_mul(size_of::<NativeEntry>())
            .ok_or(NativeError::LimitExceeded)?).ok_or(NativeError::LimitExceeded)?
    } else { steady };
    // A realloc may keep the old backing alive while copying the new one.
    reservation.resize(peak)?;
    if capacity > entries.capacity() {
        entries.try_reserve_exact(capacity - entries.len()).map_err(|_| NativeError::LimitExceeded)?;
    }
    reservation.resize(allocation(entries.capacity())?)?;
    entries.append(&mut batch);
    *names = name_bytes;
    Ok(())
}

fn capture_layer(directory: &NativeDirectory, scope: &browse_read::NativeBrowseReadScope<'_>,
    parent: ObjectSnapshot, mut reservation: DisplayReservation) -> Result<DisplayLayer, NativeError> {
    let file = scope.open_display_handle()?;
    if snapshot_with_provider(&file, directory.0.scheme, &directory.0.provider)? != parent {
        return Err(NativeError::VersionConflict);
    }
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(BUFFER_WORDS).map_err(|_| NativeError::LimitExceeded)?;
    buffer.resize(BUFFER_WORDS, 0u64);
    let mut entries = Vec::new();
    let mut names = 0;
    for call in 0..DISPLAY_ENUMERATION_CALL_LIMIT {
        let class = if call == 0 { FileIdExtdDirectoryRestartInfo } else { FileIdExtdDirectoryInfo };
        crate::read_diagnostics::enumeration(parent.identity);
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Enumeration {
            buffer_bytes: (BUFFER_WORDS * 8) as u64 });
        // SAFETY: a command-local directory handle and aligned 64KiB output.
        if unsafe { GetFileInformationByHandleEx(file.as_raw_handle().cast(), class,
            buffer.as_mut_ptr().cast(), (BUFFER_WORDS * 8) as u32) } == 0 {
            // SAFETY: read immediately after the failed native enumeration.
            if unsafe { GetLastError() } != ERROR_NO_MORE_FILES { return Err(NativeError::Unavailable); }
            if snapshot_with_provider(&file, directory.0.scheme, &directory.0.provider)? != parent
                || scope.snapshot()? != parent { return Err(NativeError::VersionConflict); }
            return Ok(DisplayLayer { parent, entries, reservation });
        }
        append_capture(&mut entries, parse_buffer(parent, &buffer)?, &mut names, &mut reservation)?;
    }
    Err(NativeError::LimitExceeded)
}

fn parse_buffer(parent: ObjectSnapshot, buffer: &[u64]) -> Result<Vec<NativeEntry>, NativeError> {
    let capacity = buffer.len() * 8;
    let header = offset_of!(FILE_ID_EXTD_DIR_INFO, FileName);
    let mut offset = 0;
    let mut entries = Vec::new();
    loop {
        checked_record_end(offset, size_of::<FILE_ID_EXTD_DIR_INFO>(), capacity)?;
        // SAFETY: the fixed header lies within the aligned OS buffer.
        let info = unsafe { buffer.as_ptr().cast::<u8>().add(offset)
            .cast::<FILE_ID_EXTD_DIR_INFO>().read_unaligned() };
        let bytes = info.FileNameLength as usize;
        let start = checked_record_end(offset, header, capacity)?;
        checked_record_end(start, bytes, capacity)?;
        if bytes % 2 != 0 { return Err(NativeError::Unavailable); }
        // SAFETY: the checked, even-length UTF-16 tail lies within the buffer.
        let name = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>()
            .add(start).cast::<u16>(), bytes / 2) };
        let name = OsString::from_wide(name);
        if name != "." && name != ".." {
            entries.push(display_entry(parent, &info, name)?);
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DirectoryRecord);
        }
        if info.NextEntryOffset == 0 { break; }
        let next = info.NextEntryOffset as usize;
        let end = checked_record_end(offset, next, capacity)?;
        if next < header || next % 8 != 0 || end == capacity { return Err(NativeError::Unavailable); }
        offset = end;
    }
    Ok(entries)
}

fn display_entry(parent: ObjectSnapshot, info: &FILE_ID_EXTD_DIR_INFO, name: OsString)
    -> Result<NativeEntry, NativeError> {
    let ObjectIdentity::WindowsFileId128 { volume, .. } = parent.identity else {
        return Err(NativeError::UnsupportedIdentityProfile);
    };
    if !parent.directory || volume == 0 || info.FileId.Identifier == [0; 16] || info.CreationTime <= 0 {
        return Err(NativeError::UnsafeObject);
    }
    if existing_name(&name)?.len() > 255 { return Err(NativeError::LimitExceeded); }
    Ok(NativeEntry { name, snapshot: ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileId128 { volume, file_id: info.FileId.Identifier },
        directory: info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
        length: u64::try_from(info.EndOfFile).map_err(|_| NativeError::UnsafeObject)?,
        creation_time: info.CreationTime, last_write_time: info.LastWriteTime,
        change_time: info.ChangeTime, attributes: info.FileAttributes,
    } })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parent() -> ObjectSnapshot {
        ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [2; 16] },
            directory: true, length: 0, creation_time: 1, last_write_time: 2, change_time: 3,
            attributes: FILE_ATTRIBUTE_DIRECTORY }
    }
    fn record() -> FILE_ID_EXTD_DIR_INFO {
        FILE_ID_EXTD_DIR_INFO { NextEntryOffset: 0, FileIndex: 0, CreationTime: 10,
            LastAccessTime: 11, LastWriteTime: 12, ChangeTime: 13, EndOfFile: 17,
            AllocationSize: 4096, FileAttributes: FILE_ATTRIBUTE_ARCHIVE, FileNameLength: 2,
            EaSize: 0, ReparsePointTag: 0, FileId: FILE_ID_128 { Identifier: [4; 16] }, FileName: [b'a' as u16] }
    }

    #[test]
    fn display_fields_preserve_full_id128_without_qualifying_children() {
        let entry = display_entry(parent(), &record(), "one.bin".into()).unwrap();
        assert_eq!(entry.snapshot.identity, ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [4; 16] });
        assert_eq!((entry.snapshot.length, entry.snapshot.creation_time, entry.snapshot.change_time), (17, 10, 13));
        let mut record = record(); record.FileAttributes |= FILE_ATTRIBUTE_REPARSE_POINT;
        assert_ne!(display_entry(parent(), &record, "alias".into()).unwrap().snapshot.attributes & FILE_ATTRIBUTE_REPARSE_POINT, 0);
    }

    #[test]
    fn malformed_display_records_do_not_manufacture_identity_or_names() {
        let mut bad = record(); bad.FileId.Identifier = [0; 16];
        assert!(display_entry(parent(), &bad, "one".into()).is_err());
        bad = record(); bad.CreationTime = 0;
        assert!(display_entry(parent(), &bad, "one".into()).is_err());
        bad = record(); bad.EndOfFile = -1;
        assert!(display_entry(parent(), &bad, "one".into()).is_err());
        assert!(display_entry(parent(), &record(), "../escape".into()).is_err());
        assert!(parse_buffer(parent(), &[]).is_err());
    }

    #[test]
    fn metadata_reservations_reject_layer_and_pool_limits_and_share_one_last_owner() {
        let pool = Arc::new(AtomicUsize::new(0));
        let mut layers: Vec<_> = (0..4).map(|_| Arc::new(DisplayReservation::new(pool.clone(),
            DISPLAY_SNAPSHOT_BYTE_LIMIT, DISPLAY_SNAPSHOT_BYTE_LIMIT).unwrap())).collect();
        assert_eq!(pool.load(Ordering::Acquire), DISPLAY_METADATA_POOL_BYTE_LIMIT);
        assert_eq!(DisplayReservation::new(pool.clone(), 1, 1).err(), Some(NativeError::LimitExceeded));
        let shared = layers[0].clone();
        assert_eq!(pool.load(Ordering::Acquire), DISPLAY_METADATA_POOL_BYTE_LIMIT);
        drop(layers.remove(0));
        assert_eq!(pool.load(Ordering::Acquire), DISPLAY_METADATA_POOL_BYTE_LIMIT);
        drop(shared);
        assert_eq!(pool.load(Ordering::Acquire), DISPLAY_METADATA_POOL_BYTE_LIMIT - DISPLAY_SNAPSHOT_BYTE_LIMIT);
        let mut bounded = DisplayReservation::new(pool.clone(), 7, 8).unwrap();
        assert_eq!(bounded.resize(9), Err(NativeError::LimitExceeded));
        assert_eq!(bounded.bytes, 7);
        bounded.resize(0).unwrap();
        drop(layers);
        assert_eq!(pool.load(Ordering::Acquire), 0);
    }

    #[test]
    fn metadata_capture_counts_container_and_name_capacity_and_rejects_rows_atomically() {
        let pool = Arc::new(AtomicUsize::new(0));
        let mut reservation = DisplayReservation::new(pool.clone(), LAYER_FIXED_BYTES + TRANSIENT_BYTES,
            DISPLAY_SNAPSHOT_BYTE_LIMIT).unwrap();
        let mut entries = Vec::with_capacity(128);
        let mut names = 0;
        let mut name = OsString::with_capacity(1024); name.push("owned");
        let name_capacity = name.capacity();
        append_capture(&mut entries, vec![NativeEntry { name, snapshot: parent() }], &mut names, &mut reservation).unwrap();
        assert_eq!(names, name_capacity);
        assert_eq!(reservation.bytes, LAYER_FIXED_BYTES + TRANSIENT_BYTES
            + entries.capacity() * size_of::<NativeEntry>() + name_capacity);
        let before = reservation.bytes;
        reservation.limit = before;
        assert_eq!(append_capture(&mut entries, vec![NativeEntry { name: "another".into(), snapshot: parent() }],
            &mut names, &mut reservation), Err(NativeError::LimitExceeded));
        assert_eq!((entries.len(), names, reservation.bytes), (1, name_capacity, before));
        drop(entries);
        drop(reservation);
        assert_eq!(pool.load(Ordering::Acquire), 0);

        let mut entries: Vec<_> = (0..DISPLAY_SCAN_LIMIT).map(|_| NativeEntry {
            name: "owned".into(), snapshot: parent() }).collect();
        let mut reservation = DisplayReservation::new(pool.clone(), 0, DISPLAY_SNAPSHOT_BYTE_LIMIT).unwrap();
        let mut names = 0;
        assert_eq!(append_capture(&mut entries, vec![NativeEntry { name: "extra".into(), snapshot: parent() }],
            &mut names, &mut reservation), Err(NativeError::LimitExceeded));
        assert_eq!((entries.len(), names, reservation.bytes), (DISPLAY_SCAN_LIMIT, 0, 0));
        assert_eq!(pool.load(Ordering::Acquire), 0);
    }

    #[test]
    fn vector_growth_requires_old_and_new_backing_peak_before_reallocation() {
        let pool = Arc::new(AtomicUsize::new(0));
        let mut entries = Vec::with_capacity(8);
        for _ in 0..8 { entries.push(NativeEntry { name: "owned".into(), snapshot: parent() }); }
        let mut names = entries.iter().map(|entry| entry.name.capacity()).sum::<usize>();
        let before = LAYER_FIXED_BYTES + TRANSIENT_BYTES + entries.capacity() * size_of::<NativeEntry>() + names;
        let next = OsString::from("next");
        let final_only = LAYER_FIXED_BYTES + TRANSIENT_BYTES + 16 * size_of::<NativeEntry>() + names + next.capacity();
        let mut reservation = DisplayReservation::new(pool.clone(), before, final_only).unwrap();
        assert_eq!(append_capture(&mut entries, vec![NativeEntry { name: next, snapshot: parent() }],
            &mut names, &mut reservation), Err(NativeError::LimitExceeded));
        assert_eq!((entries.len(), entries.capacity(), reservation.bytes), (8, 8, before));
        assert_eq!(pool.load(Ordering::Acquire), before);
        drop(entries); drop(reservation);
        assert_eq!(pool.load(Ordering::Acquire), 0);
    }

    #[cfg(feature = "read-diagnostics")]
    #[test]
    fn cursor_idle_expiry_final_page_and_drop_return_independent_metadata_budget() {
        use std::{fs, time::{SystemTime, UNIX_EPOCH}};
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let fixture = std::env::temp_dir().join(format!("yichen-display-budget-{}-{stamp}", std::process::id()));
        fs::create_dir(&fixture).unwrap();
        for index in 0..8 { fs::File::create(fixture.join(format!("owned-{index}.bin"))).unwrap(); }
        let root = NativeDirectory::open_browse_connected_with_scheme(&ConnectedRoot {
            path: fixture.clone(), source: fixture.as_os_str().to_owned(), label: "Owned cursor budget".into(), network: false,
        }, Some(WindowsIdentityScheme::WindowsFileId128)).unwrap();
        assert!(root.0.file.is_none());
        assert_eq!(root.strict_file().err(), Some(NativeError::AccessDenied));
        let ((), counts) = crate::observe_native_reads(|| {
            let mut first = root.open_display_cursor().unwrap();
            let pool = first._reservation.pool.clone();
            let baseline = pool.load(Ordering::Acquire) - first.captured_bytes - CURSOR_FIXED_BYTES;
            fs::write(fixture.join("owned-0.bin"), b"changed-owned-version").unwrap();
            assert_eq!(root.snapshot().unwrap(), first.parent,
                "existing file versions do not necessarily change the parent directory version");
            let second = root.open_display_cursor().unwrap();
            assert!(!Arc::ptr_eq(first.layer.as_ref().unwrap(), second.layer.as_ref().unwrap()));
            let original = first.layer.as_ref().unwrap().entries.iter().find(|entry| entry.name == "owned-0.bin").unwrap();
            let current = second.layer.as_ref().unwrap().entries.iter().find(|entry| entry.name == "owned-0.bin").unwrap();
            assert_eq!(original.snapshot.length, 0);
            assert_eq!(current.snapshot.length, b"changed-owned-version".len() as u64);
            assert_eq!(pool.load(Ordering::Acquire), baseline + first.captured_bytes + second.captured_bytes + 2 * CURSOR_FIXED_BYTES);
            drop(second);
            first.expires = Instant::now() - Duration::from_millis(1);
            assert_eq!(first.next_page(1).err(), Some(NativeError::VersionConflict));
            assert_eq!(first.offset, 0);
            assert!(first.layer.is_none());
            assert_eq!(pool.load(Ordering::Acquire), baseline + CURSOR_FIXED_BYTES);
            drop(first);
            assert_eq!(pool.load(Ordering::Acquire), baseline);
            let mut finished = root.open_display_cursor().unwrap();
            let (page, more) = finished.next_page(64).unwrap();
            assert_eq!(page.len(), 8); assert!(!more);
            assert!(finished.layer.is_none());
            assert_eq!(pool.load(Ordering::Acquire), baseline + CURSOR_FIXED_BYTES);
            drop(finished);
            assert_eq!(pool.load(Ordering::Acquire), baseline);
        });
        assert_eq!(counts.data_read_requests, 0);
        assert_eq!(counts.observed_directory_records, 24, "every new cursor captures a fresh current layer");
        drop(root);
        fs::remove_dir_all(&fixture).unwrap();
    }

    #[cfg(feature = "read-diagnostics")]
    #[test]
    #[ignore = "fresh retained owned fixture; compare native display and handle metadata without body reads"]
    fn owned_display_and_metadata_fields_for_file_and_child_directory_are_recorded() {
        use std::{collections::BTreeMap, fs, time::{SystemTime, UNIX_EPOCH}};

        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        assert_eq!(workspace, PathBuf::from(r"I:\yichen").canonicalize().unwrap());
        let approved = PathBuf::from(r"I:\yichen\.validation\r5-20261013\owned-drive");
        let anchor = NativeDirectory::open_trusted(&approved).unwrap();
        let approved_snapshot = anchor.snapshot().unwrap();
        assert!(approved_snapshot.directory && approved_snapshot.creation_time > 0
            && approved_snapshot.identity.id128_parts().is_some());
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let fixture = approved.join(format!("native-display-fields-{}-{stamp}", std::process::id()));
        fs::create_dir(&fixture).expect("fresh owned nonce only; retain even after assertion failure");
        assert_eq!(fixture.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
        println!("NATIVE_DISPLAY_FIELDS owned fixture retained: {}", fixture.display());
        drop(anchor);
        let names = [OsString::from("owned-file.bin"), OsString::from("owned-child-directory")];
        fs::write(fixture.join(&names[0]), b"owned-field-probe").unwrap();
        fs::create_dir(fixture.join(&names[1])).unwrap();
        let root = NativeDirectory::open_browse_connected_with_scheme(&ConnectedRoot {
            path: fixture.clone(), source: fixture.as_os_str().to_owned(), label: "Owned display field probe".into(), network: false,
        }, Some(WindowsIdentityScheme::WindowsFileId128)).unwrap();
        let parent = root.snapshot().unwrap();
        assert!(parent.directory && parent.creation_time > 0 && parent.identity.id128_parts().is_some());
        assert_eq!(parent.identity.volume(), approved_snapshot.identity.volume());
        let ((), counts) = crate::observe_native_reads(|| {
            let mut cursor = root.open_display_cursor().unwrap();
            let (entries, more) = cursor.next_page(DISPLAY_LIST_PAGE_LIMIT).unwrap();
            assert!(!more);
            let entries: BTreeMap<_, _> = entries.into_iter().map(|entry| (entry.name, entry.snapshot)).collect();
            assert_eq!(entries.len(), names.len());
            let metadata = root.metadata_batch(&names).unwrap();
            assert_eq!(metadata.len(), names.len());
            for (name, actual) in names.iter().zip(metadata) {
                let observed = *entries.get(name).unwrap();
                let actual = actual.unwrap();
                assert!(actual.creation_time > 0 && actual.identity.id128_parts().is_some());
                assert_eq!(observed.attributes & FILE_ATTRIBUTE_REPARSE_POINT, 0);
                assert_eq!(actual.attributes & FILE_ATTRIBUTE_REPARSE_POINT, 0);
                println!("NATIVE_DISPLAY_FIELDS name={name:?} display={observed:?} metadata={actual:?}");
                println!("NATIVE_DISPLAY_FIELDS comparison name={name:?} identity_equal={} birth_equal={} type_equal={} length_equal={} attributes_equal={} mtime_equal={} change_equal={} full_equal={}",
                    observed.identity == actual.identity, observed.creation_time == actual.creation_time,
                    observed.directory == actual.directory, observed.length == actual.length,
                    observed.attributes == actual.attributes, observed.last_write_time == actual.last_write_time,
                    observed.change_time == actual.change_time, observed == actual);
            }
            assert_eq!(root.snapshot().unwrap(), parent);
        });
        assert_eq!(counts.data_read_requests, 0);
        assert_eq!(counts.enumerated_directories, vec![parent.identity]);
        println!("NATIVE_DISPLAY_FIELDS counts={counts:?}");
    }

    #[cfg(feature = "read-diagnostics")]
    #[test]
    #[ignore = "readonly I: root display; output and qualify only its exact yichen directory, no child listing or body reads"]
    fn readonly_i_root_yichen_directory_display_metadata_and_open_stages_are_recorded() {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        assert_eq!(workspace, PathBuf::from(r"I:\yichen").canonicalize().unwrap());
        let source = ConnectedRoot {
            path: PathBuf::from(r"I:\"), source: OsString::from(r"I:\"),
            label: "Readonly exact I: directory probe".into(), network: false,
        };
        let (root_identity, counts) = crate::observe_native_reads(|| {
            let root = NativeDirectory::open_browse_connected_with_scheme(&source,
                Some(WindowsIdentityScheme::WindowsFileId128)).expect("phase=open_readonly_i_root");
            let before = root.snapshot().expect("phase=i_root_snapshot_before");
            println!("NATIVE_I_YICHEN_DIRECTORY phase=i_root_snapshot_before snapshot={before:?}");
            let mut cursor = root.open_display_cursor().expect("phase=open_i_root_display_cursor");
            let mut selected = None;
            for _ in 0..DISPLAY_SCAN_LIMIT.div_ceil(DISPLAY_LIST_PAGE_LIMIT) {
                let (entries, more) = cursor.next_page(DISPLAY_LIST_PAGE_LIMIT).expect("phase=list_i_root_display_page");
                selected = entries.into_iter().find(|entry| entry.name == OsStr::new("yichen"));
                if selected.is_some() || !more { break; }
            }
            let selected = selected.expect("phase=select_only_exact_yichen_directory");
            assert!(selected.snapshot.directory && selected.snapshot.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0);
            let actual = root.metadata_batch(&[OsString::from("yichen")])
                .expect("phase=metadata_batch_only_yichen").remove(0).expect("phase=metadata_only_yichen");
            println!("NATIVE_I_YICHEN_DIRECTORY phase=compare_display_metadata display={:?} metadata={actual:?}", selected.snapshot);
            println!("NATIVE_I_YICHEN_DIRECTORY phase=compare_display_metadata identity_equal={} birth_equal={} type_equal={} length_equal={} attributes_equal={} mtime_equal={} change_equal={} full_equal={}",
                selected.snapshot.identity == actual.identity, selected.snapshot.creation_time == actual.creation_time,
                selected.snapshot.directory == actual.directory, selected.snapshot.length == actual.length,
                selected.snapshot.attributes == actual.attributes, selected.snapshot.last_write_time == actual.last_write_time,
                selected.snapshot.change_time == actual.change_time, selected.snapshot == actual);
            let child = root.open_directory(OsStr::new("yichen")).expect("phase=open_only_yichen_directory");
            let opened = child.snapshot().expect("phase=opened_yichen_snapshot");
            println!("NATIVE_I_YICHEN_DIRECTORY phase=opened_yichen_snapshot snapshot={opened:?} metadata_equal={}", opened == actual);
            assert_eq!((opened.identity, opened.creation_time, opened.directory),
                (actual.identity, actual.creation_time, actual.directory));
            let after = root.snapshot().expect("phase=i_root_snapshot_after");
            println!("NATIVE_I_YICHEN_DIRECTORY phase=i_root_snapshot_after snapshot={after:?} root_full_equal={}", before == after);
            assert!(opened.identity.id128_parts().is_some() && opened.creation_time > 0
                && opened.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0);
            before.identity
        });
        assert_eq!(counts.data_read_requests, 0);
        assert_eq!(counts.enumerated_directories, vec![root_identity]);
        println!("NATIVE_I_YICHEN_DIRECTORY counts={counts:?}");
    }

    #[cfg(feature = "read-diagnostics")]
    #[test]
    #[ignore = "fresh nonce under approved I: owned-drive; native cursor rename and replacement actual"]
    fn display_cursors_reopen_recorded_alias_with_independent_scans_and_short_ancestor_pin() {
        use std::{collections::BTreeMap, fs, time::{SystemTime, UNIX_EPOCH}};

        fn keep(actual: &mut BTreeMap<OsString, ObjectSnapshot>, page: (Vec<NativeEntry>, bool), limit: usize) -> bool {
            let (entries, more) = page;
            assert!(!entries.is_empty() && entries.len() <= limit);
            if more { assert_eq!(entries.len(), limit); }
            for entry in entries {
                assert!(entry.snapshot.identity.id128_parts().is_some() && entry.snapshot.creation_time > 0);
                assert!(actual.insert(entry.name, entry.snapshot).is_none());
            }
            more
        }

        const ROWS: usize = 256;
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        assert_eq!(workspace, PathBuf::from(r"I:\yichen").canonicalize().unwrap());
        let approved = PathBuf::from(r"I:\yichen\.validation\r5-20261013\owned-drive");
        let anchor = NativeDirectory::open_trusted(&approved).unwrap();
        let approved_snapshot = anchor.snapshot().unwrap();
        assert!(approved_snapshot.directory && approved_snapshot.creation_time > 0
            && approved_snapshot.identity.id128_parts().is_some());
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let fixture = approved.join(format!("native-display-alias-{}-{stamp}", std::process::id()));
        fs::create_dir(&fixture).expect("fresh owned nonce only; retain even after assertion failure");
        assert_eq!(fixture.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
        println!("NATIVE_DISPLAY_ALIAS owned fixture retained: {}", fixture.display());
        drop(anchor);
        let ancestor = fixture.join("ancestor");
        let current = ancestor.join("current");
        fs::create_dir_all(&current).unwrap();
        let suffix = "x".repeat(104);
        let names: Vec<_> = (0..ROWS).map(|index| OsString::from(format!("file-{index:03}-{suffix}.bin"))).collect();
        let record_bytes: usize = names.iter().map(|name|
            offset_of!(FILE_ID_EXTD_DIR_INFO, FileName) + name.encode_wide().count() * 2).sum();
        assert!(record_bytes > BUFFER_WORDS * 8, "both independent scans must cross the OS buffer boundary");
        for name in &names { fs::write(current.join(name), b"").unwrap(); }
        let root = NativeDirectory::open_browse_connected_with_scheme(&ConnectedRoot {
            path: current.clone(), source: current.as_os_str().to_owned(), label: "Owned cursor alias".into(), network: false,
        }, Some(WindowsIdentityScheme::WindowsFileId128)).unwrap();
        let expected_root = root.snapshot().unwrap();
        assert!(expected_root.directory && expected_root.creation_time > 0
            && expected_root.identity.id128_parts().is_some());
        assert_eq!(expected_root.identity.volume(), approved_snapshot.identity.volume());
        let expected: BTreeMap<_, _> = names.iter().cloned().zip(root.metadata_batch(&names).unwrap()
            .into_iter().map(|snapshot| snapshot.unwrap())).collect();
        let moved = fixture.join("moved");
        let ((), counts) = crate::observe_native_reads(|| {
            let independent = root.with_browse_read(|scope| {
                let file = scope.open_display_handle()?;
                assert_eq!(snapshot_with_provider(&file, root.0.scheme, &root.0.provider)?, expected_root);
                assert!(fs::rename(&ancestor, fixture.join("blocked")).is_err(), "the actual ancestor is pinned for this command only");
                Ok(file)
            }).unwrap();
            drop(independent);
            let mut a = root.open_display_cursor().unwrap();
            let mut b = root.open_display_cursor().unwrap();
            assert!(!Arc::ptr_eq(a.layer.as_ref().unwrap(), b.layer.as_ref().unwrap()),
                "each new cursor captures fresh metadata and owns an independent offset");
            let mut rows_a = BTreeMap::new(); let mut rows_b = BTreeMap::new();
            let mut more_a = true; let mut more_b = true;
            for _ in 0..ROWS.div_ceil(37) {
                if more_a { more_a = keep(&mut rows_a, a.next_page(64).unwrap(), 64); }
                if more_b { more_b = keep(&mut rows_b, b.next_page(37).unwrap(), 37); }
                if !more_a && !more_b { break; }
            }
            assert!(!more_a && !more_b);
            assert_eq!(rows_a, expected);
            assert_eq!(rows_b, expected);
            let mut stale = root.open_display_cursor().unwrap();
            assert!(stale.next_page(64).unwrap().1);
            let cached = (stale.offset, stale.captured_rows);
            assert!(cached.0 < cached.1);
            fs::rename(&ancestor, &moved).unwrap();
            assert_eq!(stale.next_page(64).err(), Some(NativeError::VersionConflict));
            assert_eq!(root.snapshot(), Err(NativeError::VersionConflict));
            assert_eq!((stale.offset, stale.captured_rows), cached);
            assert!(stale.layer.is_none());
            fs::create_dir_all(&current).unwrap();
            fs::write(current.join("replacement.bin"), b"").unwrap();
            assert_eq!(stale.next_page(64).err(), Some(NativeError::VersionConflict));
            assert_eq!(a.next_page(64).err(), Some(NativeError::VersionConflict));
            assert_eq!((stale.offset, stale.captured_rows), cached);
            let moved_current = moved.join("current");
            let moved_root = NativeDirectory::open_browse_connected_with_scheme(&ConnectedRoot {
                path: moved_current.clone(), source: moved_current.as_os_str().to_owned(), label: "Owned moved alias".into(), network: false,
            }, Some(WindowsIdentityScheme::WindowsFileId128)).unwrap();
            let moved_snapshot = moved_root.snapshot().unwrap();
            assert_eq!((moved_snapshot.identity, moved_snapshot.creation_time),
                (expected_root.identity, expected_root.creation_time));
            let mut fresh = moved_root.open_display_cursor().unwrap();
            let mut moved_rows = BTreeMap::new();
            let mut more_fresh = true;
            for _ in 0..ROWS.div_ceil(64) {
                more_fresh = keep(&mut moved_rows, fresh.next_page(64).unwrap(), 64);
                if !more_fresh { break; }
            }
            assert!(!more_fresh);
            assert_eq!(moved_rows, expected);
            let mut changed = moved_root.open_display_cursor().unwrap();
            assert!(changed.next_page(64).unwrap().1);
            let before_change = moved_root.snapshot().unwrap();
            let cached_change = (changed.offset, changed.captured_rows);
            fs::write(moved_current.join("version-change.bin"), b"").unwrap();
            let after_change = moved_root.snapshot().unwrap();
            assert_eq!((after_change.identity, after_change.creation_time),
                (before_change.identity, before_change.creation_time));
            assert_ne!(after_change, before_change);
            assert_eq!(changed.next_page(64).err(), Some(NativeError::VersionConflict));
            assert_eq!((changed.offset, changed.captured_rows), cached_change);
            assert!(changed.layer.is_none());
        });
        assert_eq!(counts.data_read_requests, 0);
        assert_eq!(counts.enumerated_directories, vec![expected_root.identity]);
    }
}
