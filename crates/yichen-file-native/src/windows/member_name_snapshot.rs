use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const ROW_LIMIT: usize = 65_536;
const START_LIMIT: usize = 4096;
const PAGE_LIMIT: usize = 256;
const BYTE_LIMIT: usize = 8 * 1024 * 1024;
// Each of the eight slots also bounds one native buffer, a parsed record and
// a short browse pin (transient allowance 1 MiB, not held between requests).
const SNAPSHOT_LIMIT: usize = 8;
const CAPTURE_BUDGET: Duration = Duration::from_millis(150);
const IDLE: Duration = Duration::from_secs(30);
static SNAPSHOTS: AtomicUsize = AtomicUsize::new(0);

struct Reservation;
impl Reservation {
    fn acquire() -> Result<Self, NativeError> {
        SNAPSHOTS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used|
            (used < SNAPSHOT_LIMIT).then_some(used + 1)).map_err(|_| NativeError::LimitExceeded)?;
        Ok(Self)
    }
}
impl Drop for Reservation {
    fn drop(&mut self) { SNAPSHOTS.fetch_sub(1, Ordering::AcqRel); }
}

/// One current-layer tail in original FileIdBoth order. Owns neither a file
/// nor a directory capability, and never retains child metadata or permission.
pub struct NativeMemberNameSnapshot {
    parent: ObjectSnapshot,
    start: usize,
    names: Vec<OsString>,
    expires: Instant,
    _reservation: Reservation,
}

fn supported(directory: &NativeDirectory) -> bool {
    directory.0.scheme == WindowsIdentityScheme::WindowsFileId128
        && directory.0.provider == WindowsSourceProvider::LocalKernelVolume
}

fn bound_bytes(names: usize, capacity: usize, replacement: usize) -> Result<(), NativeError> {
    if names + (capacity + replacement) * size_of::<OsString>() <= BYTE_LIMIT {
        Ok(())
    } else { Err(NativeError::LimitExceeded) }
}

impl NativeDirectory {
    pub fn capture_member_names(&self, start: usize) -> Result<NativeMemberNameSnapshot, NativeError> {
        if !supported(self) { return Err(NativeError::UnsupportedIdentityProfile); }
        if start > START_LIMIT { return Err(NativeError::LimitExceeded); }
        let reservation = Reservation::acquire()?;
        let deadline = Instant::now() + CAPTURE_BUDGET;
        let check_budget = || if Instant::now() < deadline { Ok(()) } else { Err(NativeError::LimitExceeded) };
        let mut names = Vec::<OsString>::new();
        let mut seen = 0;
        let mut name_bytes = 0;
        let mut capture = |record: DirectoryListingRecord| {
            check_budget()?;
            if seen == ROW_LIMIT { return Err(NativeError::LimitExceeded); }
            seen += 1;
            if seen <= start { return Ok(true); }
            let name = record.name;
            if name.encode_wide().count() > 255 { return Err(NativeError::LimitExceeded); }
            name_bytes += name.capacity();
            if names.len() == names.capacity() {
                let next = (names.capacity() * 2).clamp(32, ROW_LIMIT);
                bound_bytes(name_bytes, names.capacity(), next)?;
                names.try_reserve_exact(next - names.len()).map_err(|_| NativeError::LimitExceeded)?;
            }
            bound_bytes(name_bytes, names.capacity(), 0)?;
            names.push(name);
            Ok(true)
        };
        let parent = if self.is_browse_read_only() {
            self.with_browse_read(|scope| scope.visit_directory_records(check_budget, &mut capture))?
        } else { self.visit_strict_directory_records(check_budget, &mut capture)? };
        check_budget()?;
        if seen < start || parent.creation_time <= 0 { return Err(NativeError::VersionConflict); }
        Ok(NativeMemberNameSnapshot { parent, start, names, expires: Instant::now() + IDLE,
            _reservation: reservation })
    }
}

impl NativeMemberNameSnapshot {
    pub fn is_idle(&self, now: Instant) -> bool { now >= self.expires }

    pub fn page(&mut self, directory: &NativeDirectory, offset: usize, limit: usize)
        -> Result<Option<(Vec<OsString>, bool)>, NativeError> {
        if limit == 0 || limit > PAGE_LIMIT { return Err(NativeError::LimitExceeded); }
        if !supported(directory) { return Err(NativeError::AccessDenied); }
        if self.is_idle(Instant::now()) { return Ok(None); }
        let read = |snapshot: &dyn Fn() -> Result<ObjectSnapshot, NativeError>| {
            if snapshot()? != self.parent { return Err(NativeError::VersionConflict); }
            let page = names_at(&self.names, self.start, offset, limit);
            if snapshot()? != self.parent { return Err(NativeError::VersionConflict); }
            Ok(page)
        };
        let page = if directory.is_browse_read_only() {
            directory.with_browse_read(|scope| read(&|| scope.snapshot()))?
        } else { read(&|| directory.snapshot())? };
        if page.is_some() { self.expires = Instant::now() + IDLE; }
        Ok(page)
    }
}

fn names_at(names: &[OsString], start: usize, offset: usize, limit: usize) -> Option<(Vec<OsString>, bool)> {
    let begin = offset.checked_sub(start)?;
    if begin > names.len() { return None; }
    let end = (begin + limit).min(names.len());
    Some((names[begin..end].to_vec(), end < names.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_name_offsets_are_repeatable_and_allocation_peak_is_charged() {
        let names = [OsString::from("a"), OsString::from("b"), OsString::from("c")];
        let first = names_at(&names, 64, 64, 2).unwrap();
        assert_eq!(first, (names[..2].to_vec(), true));
        assert_eq!(names_at(&names, 64, 66, 2).unwrap(), (names[2..].to_vec(), false));
        assert_eq!(names_at(&names, 64, 64, 2).unwrap(), first);
        assert!(names_at(&names, 64, 63, 2).is_none());
        assert!(names_at(&names, 64, 68, 2).is_none());
        assert_eq!(bound_bytes(BYTE_LIMIT - 32 * size_of::<OsString>(), 32, 0), Ok(()));
        assert_eq!(bound_bytes(BYTE_LIMIT - 32 * size_of::<OsString>(), 32, 64), Err(NativeError::LimitExceeded));
    }

    #[cfg(feature = "read-diagnostics")]
    #[test]
    #[ignore = "fresh nonce below the exact approved I: fixture; native metadata and one synthetic ancestor rename"]
    fn owned_member_name_snapshots_do_not_pin_ancestors_or_cache_file_metadata() {
        use std::{fs, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let approved = workspace.join(".validation/r5-20261013/owned-drive").canonicalize().unwrap();
        assert!(NativeDirectory::open_trusted(&approved).unwrap().snapshot().unwrap().identity.id128_parts().is_some());
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let fixture = approved.join(format!("member-names-{}-{stamp}", std::process::id()));
        fs::create_dir(&fixture).unwrap();
        assert_eq!(fixture.canonicalize().unwrap().parent(), Some(approved.as_path()));
        let leaf = fixture.join("ancestor/current");
        fs::create_dir(fixture.join("ancestor")).unwrap();
        fs::create_dir(&leaf).unwrap();
        for index in 0..512 {
            fs::OpenOptions::new().write(true).create_new(true).open(leaf.join(format!("owned-{index:04}.bin"))).unwrap();
        }
        let source = ConnectedRoot { path: leaf.clone(), source: leaf.as_os_str().to_owned(), label: "Member names".into(), network: false };
        let viewed = NativeDirectory::open_browse_connected_with_scheme(&source, Some(WindowsIdentityScheme::WindowsFileId128)).unwrap();
        let (mut strict_names, mut viewed_names, baseline) = {
            let strict = NativeDirectory::open_trusted(&leaf).unwrap();
            let (strict_names, measured) = crate::observe_native_reads(|| strict.capture_member_names(64).unwrap());
            assert_eq!(measured.observed_directory_records, 512);
            let viewed_names = viewed.capture_member_names(64).unwrap();
            let baseline = strict.list_page(64, 64).unwrap();
            (strict_names, viewed_names, baseline)
        };
        let (_, measured) = crate::observe_native_reads(|| {
            let strict = NativeDirectory::open_trusted(&leaf).unwrap();
            assert_eq!(strict_names.page(&strict, 64, 64).unwrap().unwrap(), baseline);
            assert_eq!(viewed_names.page(&viewed, 64, 64).unwrap().unwrap(), baseline);
            viewed_names.page(&viewed, 128, 64).unwrap().unwrap();
            assert_eq!(viewed_names.page(&viewed, 64, 64).unwrap().unwrap(), baseline, "same offset can retry after a later page");
            let alias = &baseline.0[0];
            let parent_before = strict.snapshot().unwrap();
            assert_eq!(strict.metadata(alias).unwrap().length, 0);
            fs::write(leaf.join(alias), b"changed only the child").unwrap();
            assert_eq!(strict.snapshot().unwrap(), parent_before, "fixture changes file version, not directory membership");
            assert_eq!(strict_names.page(&strict, 64, 64).unwrap().unwrap(), baseline);
            assert_eq!(strict.metadata(alias).unwrap().length, 22);
        });
        assert_eq!(measured.observed_directory_records, 0, "continuations do not rescan a prefix");

        strict_names.expires = Instant::now();
        {
            let strict = NativeDirectory::open_trusted(&leaf).unwrap();
            assert!(strict_names.page(&strict, 64, 64).unwrap().is_none());
            assert_eq!(strict.list_page(64, 64).unwrap(), baseline, "expired memory leaves the original offset path available");
            let additional: Vec<_> = (2..SNAPSHOT_LIMIT).map(|_| strict.capture_member_names(64).unwrap()).collect();
            assert_eq!(strict.capture_member_names(64).err(), Some(NativeError::LimitExceeded));
            assert_eq!(strict.list_page(64, 64).unwrap(), baseline, "snapshot quota does not reject business List");
            drop(additional);
        }
        let before = NativeDirectory::open_trusted(&fixture.join("ancestor")).unwrap().snapshot().unwrap();
        let parent = NativeDirectory::open_trusted(&fixture).unwrap();
        let moved = parent.rename_child_directory(OsStr::new("ancestor"), before, "moved").unwrap();
        assert_eq!(moved.identity, before.identity);
        assert!(!fixture.join("ancestor").exists());
        assert!(viewed_names.page(&viewed, 64, 64).is_err(), "old route cannot follow the moved directory");
        fs::create_dir(fixture.join("ancestor")).unwrap();
        fs::create_dir(&leaf).unwrap();
        let replacement = NativeDirectory::open_trusted(&leaf).unwrap();
        assert_eq!(viewed_names.page(&replacement, 64, 64).err(), Some(NativeError::VersionConflict));
        println!("MEMBER_NAMES_MOBILITY synthetic fixture retained: {}", fixture.display());
    }
}
